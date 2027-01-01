use std::collections::{BTreeMap, VecDeque};

use ffmpeg::{codec, decoder, error::EAGAIN, format, software::scaling, Rescale};
use getset::{CopyGetters, Getters};
use log::{debug, warn};
use num_traits::ToPrimitive;

use crate::media::{accel, demux, disjoint_interval_set::DisjointIntervalSet, frame, internal::{MediaError, check}, units::{Seconds, Timestamp, Rational, DEFAULT_TIMEBASE}};

#[derive(Clone, Copy, Debug, Default)]
pub struct DecoderOptions {
    pub accel: bool,
    /// Optional software-decode frame-thread cap. Hardware decode keeps its own low thread cap.
    pub software_thread_count: Option<usize>,
    /// Map hardware frames zero-copy to CPU-accessible planes instead of copying via `transfer_data`.
    pub map_hardware_frames: bool,
}

#[derive(Getters, CopyGetters)]
pub struct Decoder {
    inner: codec::decoder::Video,
    accelerator: Option<accel::HardwareDecoder>,
    map_hardware_frames: bool,

    #[getset(get = "pub")]
    stream_info: demux::StreamInfo,

    #[getset(get_copy = "pub")]
    sample_aspect_ratio: Rational,

    #[getset(get_copy = "pub")]
    original_size: (u32, u32),

    #[getset(get_copy = "pub")]
    is_vfr: bool,

    /// will be inaccurate in case of VFR
    #[getset(get_copy = "pub")]
    framerate: Rational,

    #[getset(get_copy = "pub")]
    nominal_frame_duration: f64,
}

fn stream_nominal_frame_duration(stream: &ffmpeg::Stream<'_>) -> f64 {
    for r in [stream.avg_frame_rate(), stream.rate()] {
        let num = f64::from(r.numerator());
        let den = f64::from(r.denominator());
        if num > 1.0 && den > 0.0 {
            let dur = den / num;
            if (0.005..=0.125).contains(&dur) {
                return dur;
            }
        }
    }
    1.0 / 24.0
}

/// Scales display width by the sample aspect ratio.
#[must_use]
pub fn display_width(raw_width: u32, sample_aspect_ratio: Rational) -> u32 {
    if sample_aspect_ratio.0 <= 0 || sample_aspect_ratio.1 <= 0 {
        return raw_width.max(1);
    }
    i64::from(raw_width)
        .rescale(Rational(1, 1), sample_aspect_ratio)
        .try_into()
        .unwrap_or(raw_width)
        .max(1)
}

impl Decoder {
    pub fn create(
        demuxer: &demux::Demuxer, index: Option<usize>, accel: bool
    ) -> Result<Decoder, MediaError> {
        Self::create_with_options(
            demuxer,
            index,
            DecoderOptions {
                accel,
                software_thread_count: None,
                map_hardware_frames: false,
            },
        )
    }

    pub fn create_with_options(
        demuxer: &demux::Demuxer,
        index: Option<usize>,
        options: DecoderOptions,
    ) -> Result<Decoder, MediaError> {
        let (stream_info, stream) = match index {
            Some(i) => demuxer.get_stream_from_index(i),
            None => demuxer.get_stream_from_kind(demux::StreamKind::Video)
        }?;
        let index = stream_info.index();
        let nominal_frame_duration = stream_nominal_frame_duration(&stream);

        let codec = decoder::find(stream.parameters().id()).ok_or(
            MediaError::InternalError(
                format!("codec not found: {:?}", stream.parameters().id()),
        ))?;

        // create decoder
        let mut decoder_ctx = codec::Context::new_with_codec(codec).decoder();

        let accelerator_name =
            if !options.accel { "" }
            else if cfg!(windows) { "d3d11va" }
            else if cfg!(target_os = "macos") { "videotoolbox" }
            else { "" };
        let accelerator =
            if !accelerator_name.is_empty()
                && accel::HardwareDecoder::available_types()
                    .iter().any(|x| x == accelerator_name)
            {
                match accel::HardwareDecoder::create(accelerator_name, &mut decoder_ctx) {
                    Ok(x) => {
                        debug!("video::Decoder::create: using accelerator: {}", x.name());
                        Some(x)
                    },
                    Err(e) => {
                        debug!("video::Decoder::create: error creating accelerator: {e}, falling back");
                        None
                    }
                }
            } else { None };

        // Cap frame-threading to <= 3 when hardware acceleration is active: FFmpeg allocates one
        // extra GPU surface per frame-thread (`initial_pool_size += thread_count`) and serializes
        // D3D11VA/VideoToolbox submissions on a device lock, so 16 threads only bloat VRAM & seek latency.
        let thread_count = if accelerator.is_some() {
            num_cpus::get().clamp(1, 3)
        } else {
            options
                .software_thread_count
                .unwrap_or_else(|| num_cpus::get().min(16))
        };
        decoder_ctx.set_threading(codec::threading::Config {
            kind: codec::threading::Type::Frame,
            count: thread_count
        });

        debug!(
            "video::Decoder::create: codec = {:?}, using {} threads (num_cpus={}, hwaccel={})",
            decoder_ctx.codec().map(|x| x.id()),
            thread_count,
            num_cpus::get(),
            accelerator.is_some()
        );

        check!(decoder_ctx.set_parameters(stream.parameters()))?; // avcodec_parameters_to_context
        let decoder = check!(decoder_ctx.video())?;            // avcodec_open2

        let sample_aspect_ratio = match decoder.aspect_ratio() {
            Rational(0, _) => Rational(1, 1),
            x => if f64::from(x) <= 0.0 { Rational(1, 1) } else { x  }
        };

        if sample_aspect_ratio != Rational(1, 1) {
            debug!("video::Decoder::create: [{index}] note: video has an SAR of {sample_aspect_ratio}");
        }

        let avg_framerate = stream.avg_frame_rate(); // avg_frame_rate
        let framerate = stream.rate();               // r_frame_rate
        let is_vfr = framerate != avg_framerate;
        if is_vfr {
            warn!("video::Decoder::create: [{index}] note: stream is VFR, avg={avg_framerate}, rate={framerate}");
        }

        debug!(
            "video::Decoder::create: [{}] {:?}; decoder_fr={:?}",
            stream_info.index(),
            decoder.format(), decoder.frame_rate()
        );

        Ok(Decoder {
            stream_info,
            framerate,
            is_vfr,
            original_size: (decoder.width(), decoder.height()),
            sample_aspect_ratio,
            nominal_frame_duration,
            map_hardware_frames: options.map_hardware_frames,
            inner: decoder, accelerator,
        })
    }

    #[must_use]
    pub fn hardware_accelerated(&self) -> bool {
        self.accelerator.is_some()
    }

    pub fn flush(&mut self) {
        self.inner.flush();
        self.stream_info.byte_pos_can_update = true;
        self.stream_info.byte_pos = -1;
    }

    pub fn send_eof(&mut self) {
        let _ = self.inner.send_eof();
    }

    pub fn feed(&mut self, packet: &demux::Packet) -> Result<(), MediaError> {
        if self.stream_info.byte_pos_can_update {
            self.stream_info.byte_pos = packet.position();
        }
        match self.inner.send_packet(packet) {
            Ok(()) => Ok(()),
            Err(ffmpeg_next::Error::Other { errno: EAGAIN }) => {
                warn!("video::Decoder::feed: some frames haven't been read! flushing.");
                self.flush();
                // resend packet
                self.feed(packet)
            },
            Err(ffmpeg_next::Error::InvalidData) => {
                warn!("video::Decoder::feed: met invalid data; flushing");
                self.flush();
                Ok(())
            },
            send_packet_error => check!(send_packet_error),
        }
    }

    pub fn try_receive(&mut self) -> Result<Option<frame::Video>, MediaError> {
        let mut decoded = frame::VideoData::empty();
        let mut byte_pos: isize = -1;
        match self.inner.receive_frame(&mut decoded) {
            Ok(()) => {
                byte_pos = self.stream_info.byte_pos;
                self.stream_info.byte_pos_can_update = true;
            }
            Err(ffmpeg_next::Error::Other { errno: EAGAIN }) => {
                // trace!("receive: EAGAIN");
                return Ok(None);
            }
            receive_frame_error => check!(receive_frame_error)?,
        }

        let time = Timestamp(
            decoded
            .pts()
            // fall back to packet's DTS if no pts available (as in AVI)
            .unwrap_or(decoded.packet().dts)
        ).to_seconds(self.stream_info.timebase());

        if self.accelerator.is_some() && accel::HardwareDecoder::is_hw_frame(&decoded) {
            let mut sw_frame = frame::VideoData::empty();
            if self.map_hardware_frames {
                check!(accel::HardwareDecoder::map_frame(&decoded, &mut sw_frame))?;
            } else {
                check!(accel::HardwareDecoder::transfer_frame(&decoded, &mut sw_frame))?;
            }
            decoded = sw_frame;
        }

        Ok(Some(frame::Video {
            meta: frame::FrameMetadata {
                time, byte_pos,
                pkt_pos: decoded.packet().position,
            },
            decoded,
        }))
    }
}

pub enum VideoSession {
    Player(Decoder, Player),
    Sampler(Sampler),
}

impl VideoSession {
    pub fn stream_info(&self) -> &demux::StreamInfo {
        match self {
            VideoSession::Player(d, _) => d.stream_info(),
            VideoSession::Sampler(s) => s.stream_info(),
        }
    }

    pub fn flush(&mut self) {
        match self {
            VideoSession::Player(d, p) => {
                d.flush();
                p.clear();
            }
            VideoSession::Sampler(s) => s.clear(),
        }
    }

    pub fn clear(&mut self) {
        match self {
            VideoSession::Player(_, p) => p.clear(),
            VideoSession::Sampler(s) => s.clear(),
        }
    }

    pub fn is_empty(&self) -> bool {
        match self {
            VideoSession::Player(_, p) => p.is_empty(),
            VideoSession::Sampler(s) => s.is_empty(),
        }
    }
}

pub struct Player {
    original_format: format::Pixel,
    original_size: (u32, u32),
    output_size: (u32, u32),
    scaling_method: scaling::Flags,
    scaler: scaling::Context,

    frames: VecDeque<frame::Video>
}

impl Player {
    pub fn clear(&mut self) {
        self.frames.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn process(&mut self, mut frame: frame::Video) -> Result<(), MediaError> {
        if frame.decoded.format() != self.original_format {
            warn!("decoded format is actually {:?}", frame.decoded.format());
            self.original_format = frame.decoded.format();
            self.create_scaler()?;
        }

        // av_frame_alloc
        let mut processed = frame::VideoData::empty();
        // sws_scale
        check!(self.scaler.run(&frame.decoded, &mut processed))?;
        frame.decoded = processed;
        self.frames.push_back(frame);
        Ok(())
    }
}

impl Player {
    pub fn create(decoder: &Decoder) -> Result<Self, MediaError> {
        let format = if decoder.accelerator.as_ref().is_some() {
            format::Pixel::NV12
        } else if decoder.inner.format() == format::Pixel::None {
            format::Pixel::YUV420P
        } else {
            decoder.inner.format()
        };

        let (w, h) = (decoder.inner.width(), decoder.inner.height());
        let scaling_method = scaling::Flags::FAST_BILINEAR;

        Ok(Self {
            original_format: format,
            original_size: (w, h),
            output_size: (w, h),
            scaling_method,
            scaler: check!(scaling::Context::get(
                format, w, h,
                format::Pixel::RGBA,
                decoder.inner.width()
                    .rescale(Rational(1, 1), decoder.sample_aspect_ratio())
                    .try_into()
                    .unwrap(),
                h,
                scaling_method,
            ))?,
            frames: VecDeque::new()
        })
    }

    pub fn get_delta(&mut self) -> VecDeque<frame::Video> {
        std::mem::take(&mut self.frames)
    }

    pub fn set_output_size(&mut self, size: (u32, u32)) -> Result<(), MediaError> {
        if self.output_size == size {
            return Ok(());
        }

        self.output_size = size;
        self.create_scaler()?;
        debug!("set_output_size: {:?}, format {:?}", size, self.original_format);
        Ok(())
    }

    fn create_scaler(&mut self) -> Result<(), MediaError> {
        self.scaler = check!(scaling::Context::get(
            self.original_format,
            self.original_size.0,
            self.original_size.1,
            format::Pixel::RGBA,
            self.output_size.0,
            self.output_size.1,
            self.scaling_method,
        ))?;
        Ok(())
    }
}

/// Maximum B-frame reorder depth (H.264/HEVC/AV1 max DPB size is 16 frames).
/// Advancing `known_range` behind this window ensures out-of-order B-frames in
/// decode order have been indexed before a range is marked complete.
const MAX_REORDER_DELAY: usize = 16;

#[derive(Getters, CopyGetters)]
pub struct Sampler {
    #[getset(get = "pub")]
    stream_info: demux::StreamInfo,

    #[getset(get_copy = "pub")]
    sample_aspect_ratio: Rational,

    #[getset(get_copy = "pub")]
    original_size: (u32, u32),

    #[getset(get_copy = "pub")]
    is_vfr: bool,

    /// will be inaccurate in case of VFR
    #[getset(get_copy = "pub")]
    framerate: Rational,

    fallback_frame_duration_tb: i64,
    last_pkt_ts: Option<i64>,
    warned_missing_ts: bool,

    run_min_pts: Option<Timestamp>,
    run_max_pts: Option<Timestamp>,
    run_safe_pts: Option<Timestamp>,
    reorder_window: VecDeque<Timestamp>,

    frames: BTreeMap<Timestamp, isize>,
    keyframes: BTreeMap<Timestamp, isize>,
    known_range: DisjointIntervalSet<Timestamp>,
    data: Option<SamplerDeltaData>
}

#[derive(Clone, serde::Serialize, Debug, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
#[ts(rename = "VideoSamplerDeltaData")]
pub struct SamplerDeltaData {
    pub keyframes: Vec<(Seconds, isize)>,
    pub start_time: Seconds,
    pub end_time: Seconds
}

impl Sampler {
    pub fn create(demuxer: &demux::Demuxer, index: Option<usize>) -> Result<Self, MediaError> {
        let (stream_info, stream) = match index {
            Some(i) => demuxer.get_stream_from_index(i),
            None => demuxer.get_stream_from_kind(demux::StreamKind::Video),
        }?;

        let (original_size, param_sar, stream_sar) = unsafe {
            let s = &*stream.as_ptr();
            let p = &*s.codecpar;
            (
                (
                    u32::try_from(p.width.max(0)).unwrap_or(0),
                    u32::try_from(p.height.max(0)).unwrap_or(0),
                ),
                Rational(p.sample_aspect_ratio.num, p.sample_aspect_ratio.den),
                Rational(s.sample_aspect_ratio.num, s.sample_aspect_ratio.den),
            )
        };

        let sample_aspect_ratio = if param_sar.0 > 0 && param_sar.1 > 0 {
            param_sar
        } else if stream_sar.0 > 0 && stream_sar.1 > 0 {
            stream_sar
        } else {
            Rational(1, 1)
        };

        let avg_framerate = stream.avg_frame_rate();
        let framerate = stream.rate();
        let is_vfr = framerate != avg_framerate;

        if is_vfr {
            warn!(
                "video::Sampler::create: [{}] note: stream is VFR, avg={avg_framerate}, rate={framerate}",
                stream_info.index()
            );
        }

        debug!(
            "video::Sampler::create: [{}] packet-level indexer (size={:?}, fps={}, sar={})",
            stream_info.index(),
            original_size,
            framerate,
            sample_aspect_ratio
        );

        Ok(Self::from_metadata(
            stream_info,
            sample_aspect_ratio,
            original_size,
            is_vfr,
            framerate,
        ))
    }

    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn from_metadata(
        stream_info: demux::StreamInfo,
        sample_aspect_ratio: Rational,
        original_size: (u32, u32),
        is_vfr: bool,
        framerate: Rational,
    ) -> Self {
        let fallback_frame_duration_tb = {
            let fps = f64::from(framerate);
            let tb = f64::from(stream_info.timebase());
            if fps.is_finite() && fps > 0.0 && tb.is_finite() && tb > 0.0 {
                let dur = (1.0 / (fps * tb)).round();
                if dur.is_finite() && dur >= 1.0 && dur <= i64::MAX as f64 {
                    dur as i64
                } else {
                    0
                }
            } else {
                0
            }
        };

        Self {
            stream_info,
            sample_aspect_ratio,
            original_size,
            is_vfr,
            framerate,
            fallback_frame_duration_tb,
            last_pkt_ts: None,
            warned_missing_ts: false,
            run_min_pts: None,
            run_max_pts: None,
            run_safe_pts: None,
            reorder_window: VecDeque::with_capacity(MAX_REORDER_DELAY + 1),
            frames: BTreeMap::new(),
            keyframes: BTreeMap::new(),
            known_range: DisjointIntervalSet::new(),
            data: None,
        }
    }

    pub fn clear(&mut self) {
        self.data = None;
        self.last_pkt_ts = None;
        self.run_min_pts = None;
        self.run_max_pts = None;
        self.run_safe_pts = None;
        self.reorder_window.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.data.is_none()
    }

    pub fn feed_packet(&mut self, packet: &demux::Packet) {
        self.record_packet_meta(
            packet.pts(),
            packet.dts(),
            packet.duration(),
            packet.position(),
            packet.is_key(),
        );
    }

    fn record_packet_meta(
        &mut self,
        pts: Option<i64>,
        dts: Option<i64>,
        duration: i64,
        byte_pos: isize,
        is_key: bool,
    ) {
        let raw_ts = match pts.or(dts) {
            Some(ts) => ts,
            None => match self.last_pkt_ts {
                Some(prev) if duration > 0 => prev.saturating_add(duration),
                Some(prev) if self.fallback_frame_duration_tb > 0 => {
                    prev.saturating_add(self.fallback_frame_duration_tb)
                }
                _ => {
                    if !self.warned_missing_ts {
                        warn!(
                            "video::Sampler: [{}] skipping packet with missing PTS/DTS",
                            self.stream_info.index()
                        );
                        self.warned_missing_ts = true;
                    }
                    return;
                }
            },
        };
        self.last_pkt_ts = Some(raw_ts);

        let time = Timestamp(raw_ts).to_seconds(self.stream_info.timebase());
        if !time.0.is_finite() {
            return;
        }
        let Some(ts_default) = (time.0 / f64::from(DEFAULT_TIMEBASE)).to_i64() else {
            return;
        };
        let timestamp = Timestamp(ts_default);

        self.frames.insert(timestamp, byte_pos);

        let sd = self.data.get_or_insert_with(|| SamplerDeltaData {
            keyframes: Vec::new(),
            start_time: time,
            end_time: time,
        });
        if time < sd.start_time {
            sd.start_time = time;
        }
        if time > sd.end_time {
            sd.end_time = time;
        }

        if is_key {
            sd.keyframes.push((time, byte_pos));
            self.keyframes.insert(timestamp, byte_pos);
        }

        self.run_min_pts = Some(match self.run_min_pts {
            Some(min) => min.min(timestamp),
            None => timestamp,
        });
        self.run_max_pts = Some(match self.run_max_pts {
            Some(max) => max.max(timestamp),
            None => timestamp,
        });

        self.reorder_window.push_back(timestamp);
        if self.reorder_window.len() > MAX_REORDER_DELAY
            && let Some(matured) = self.reorder_window.pop_front()
        {
            let safe = match self.run_safe_pts {
                Some(prev) => prev.max(matured),
                None => matured,
            };
            self.run_safe_pts = Some(safe);
            if let Some(min_pts) = self.run_min_pts
                && safe >= min_pts
            {
                self.known_range.add(min_pts, safe);
            }
        }
    }

    /// Finalizes the remaining B-frame reorder window at EOF so the tail of the
    /// stream is marked known in `known_range`.
    pub fn flush_eof(&mut self) {
        self.reorder_window.clear();
        if let (Some(min_pts), Some(max_pts)) = (self.run_min_pts, self.run_max_pts)
            && max_pts >= min_pts
        {
            self.run_safe_pts = Some(max_pts);
            self.known_range.add(min_pts, max_pts);
        }
    }

    pub fn get_delta(&mut self) -> Option<SamplerDeltaData> {
        std::mem::take(&mut self.data)
    }

    pub fn get_keyframe_before(&self, time: Seconds) -> Option<(Seconds, isize)> {
        let timestamp = Timestamp::from_seconds(time, DEFAULT_TIMEBASE);
        if let Some((&t, &pos)) =
            self.keyframes.range(..=timestamp).next_back()
        && self.known_range.covers_range(t, timestamp)
        {
            Some((t.to_seconds(DEFAULT_TIMEBASE), pos))
        } else {
            None
        }
    }

    pub fn get_frame_before(&self, time: Seconds) -> Option<(Seconds, isize)> {
        let timestamp = Timestamp::from_seconds(time, DEFAULT_TIMEBASE);
        if let Some((&t, &pos)) =
            self.frames.range(..timestamp).next_back()
        && self.known_range.covers_range(t, timestamp)
        {
            Some((t.to_seconds(DEFAULT_TIMEBASE), pos))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_sampler() -> Sampler {
        let stream_info = demux::StreamInfo::new_for_test(0, Rational(1, 1000), Timestamp(0));
        Sampler::from_metadata(
            stream_info,
            Rational(1, 1),
            (3840, 2160),
            false,
            Rational(25, 1),
        )
    }

    #[test]
    fn bframe_reordering_waits_for_window_and_flushes_at_eof() {
        let mut s = test_sampler();
        s.record_packet_meta(Some(0), Some(0), 40, 100, true);
        s.record_packet_meta(Some(120), Some(40), 40, 200, false);

        assert_eq!(s.get_frame_before(Seconds(0.100)), None);

        s.record_packet_meta(Some(40), Some(80), 40, 300, false);
        s.record_packet_meta(Some(80), Some(120), 40, 400, false);

        let delta = s.get_delta().unwrap();
        assert_eq!(delta.start_time, Seconds(0.0));
        assert_eq!(delta.end_time, Seconds(0.12));
        assert_eq!(delta.keyframes, vec![(Seconds(0.0), 100)]);

        s.flush_eof();
        assert_eq!(s.get_frame_before(Seconds(0.100)), Some((Seconds(0.080), 400)));
        assert_eq!(s.get_keyframe_before(Seconds(0.100)), Some((Seconds(0.0), 100)));
    }

    #[test]
    fn reorder_window_advances_known_range_continuously() {
        let mut s = test_sampler();
        for i in 0..20i64 {
            s.record_packet_meta(
                Some(i * 40),
                Some(i * 40),
                40,
                isize::try_from(i).unwrap() * 10,
                i == 0,
            );
        }
        assert_eq!(s.get_frame_before(Seconds(0.060)), Some((Seconds(0.040), 10)));
        assert_eq!(s.get_keyframe_before(Seconds(0.060)), Some((Seconds(0.0), 0)));
    }

    #[test]
    fn missing_pts_falls_back_to_dts_and_duration() {
        let mut s = test_sampler();
        s.record_packet_meta(None, None, 40, 50, false);
        assert!(s.is_empty());

        s.record_packet_meta(None, Some(0), 40, 100, true);
        s.record_packet_meta(None, None, 40, 200, false);
        s.record_packet_meta(None, None, 0, 300, false);
        s.record_packet_meta(Some(120), Some(120), 40, 400, false);

        s.flush_eof();
        assert_eq!(s.get_frame_before(Seconds(0.060)), Some((Seconds(0.040), 200)));
        assert_eq!(s.get_frame_before(Seconds(0.100)), Some((Seconds(0.080), 300)));
    }
}
