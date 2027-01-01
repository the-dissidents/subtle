#![allow(clippy::cast_ptr_alignment)]

use std::{collections::VecDeque, slice};

use ffmpeg::codec;
use ffmpeg::codec::subtitle;
use ffmpeg::error::EAGAIN;
use ffmpeg_sys_next::{AVSubtitleRect, avsubtitle_free};
use getset::{CopyGetters, Getters};
use log::warn;

use crate::media::{demux, internal::{MediaError, check}, units};

#[derive(Clone, Debug, serde::Serialize, ts_rs::TS)]
#[serde(rename = "BackendSubtitleRect", rename_all = "camelCase", tag = "type")]
#[ts(export)]
pub enum SubtitleRect {
    // Note: SRT decodes into ASS in ffmpeg
    Ass { content: String },
    Text { content: String },
    Unsupported,
}

#[derive(Clone, Debug, serde::Serialize, ts_rs::TS)]
#[serde(rename = "BackendSubtitleEntry", rename_all = "camelCase")]
#[ts(export)]
pub struct SubtitleEntry {
    pub start: units::Seconds,
    pub end: units::Seconds,
    pub rects: Vec<SubtitleRect>,
}

#[derive(Getters, CopyGetters)]
pub struct Decoder {
    inner: codec::decoder::Subtitle,

    header: Option<String>,
    entries: VecDeque<SubtitleEntry>,

    #[getset(get = "pub")]
    stream_info: demux::StreamInfo,
}

impl Decoder {
    pub fn create(
        demuxer: &demux::Demuxer, index: Option<usize>
    ) -> Result<Decoder, MediaError> {
        let (stream_info, stream) = match index {
            Some(i) => demuxer.get_stream_from_index(i),
            None => demuxer.get_stream_from_kind(demux::StreamKind::Subtitle)
        }?;

        let codecxt = check!(codec::Context::from_parameters(stream.parameters()))?;
        let decoder = check!(codecxt.decoder().subtitle())?;

        // ffmpeg_next doesn't yet export subtitle_header
        let header = unsafe {
            let ctx = decoder.as_ptr();
            if (*ctx).subtitle_header.is_null() {
                None
            } else {
                #[allow(clippy::cast_sign_loss)]
                Some(String::from_utf8_lossy(slice::from_raw_parts(
                    (*ctx).subtitle_header,
                    (*ctx).subtitle_header_size as usize)
                ).to_string())
            }
        };

        Ok(Decoder { inner: decoder, stream_info, entries: VecDeque::new(), header })
    }

    pub fn flush(&mut self) {
        self.inner.flush();
        self.stream_info.byte_pos_can_update = true;
        self.stream_info.byte_pos = -1;
        self.entries.clear();
    }

    pub fn feed(&mut self, packet: &demux::Packet) -> Result<(), MediaError> {
        if self.stream_info.byte_pos_can_update {
            self.stream_info.byte_pos = packet.position();
        }

        let mut decoded = subtitle::Subtitle::new();
        let got = check!(self.inner.decode(packet, &mut decoded)
            .or_else(|e| match e {
                ffmpeg::Error::Other { errno: EAGAIN } => {
                    warn!("subtitles::Decoder::feed: EAGAIN (unexpected)");
                    Ok(false)
                },
                ffmpeg::Error::InvalidData => {
                    warn!("subtitles::Decoder::feed: met invalid data; flushing");
                    self.flush();
                    Ok(false)
                },
                e => Err(e),
            }))?;

        if !got { return Ok(()); }

        // subtitle decoders often don't write to start_display_time and end_display_time
        // we need to look into packet data

        let (pts, base) =
            decoded.pts().map(|pts| (pts, units::DEFAULT_TIMEBASE))
            .or(packet.pts().map(|pts| (pts, self.stream_info.timebase())))
            .unwrap_or((0, units::DEFAULT_TIMEBASE));

        let units::Seconds(pts_seconds) =
            units::Timestamp(pts).to_seconds(base);
        let units::Seconds(duration_seconds) =
            units::Timestamp(packet.duration()).to_seconds(self.stream_info.timebase());

        let (start, end) = if decoded.start() > 0 || decoded.end() > 0 { (
            units::Seconds(pts_seconds + f64::from(decoded.start()) / 1000.0),
            units::Seconds(pts_seconds + f64::from(decoded.end()) / 1000.0)
        ) } else { (
            units::Seconds(pts_seconds),
            units::Seconds(pts_seconds + duration_seconds)
        ) };

        let rects = decoded.rects().map(|rect| match rect {
            subtitle::Rect::Ass(a) =>
                SubtitleRect::Ass { content: a.get().to_owned() },
            subtitle::Rect::Text(t) =>
                SubtitleRect::Text { content: t.get().to_owned() },
            _ => SubtitleRect::Unsupported,
        }).collect();

        self.entries.push_back(SubtitleEntry { start, end, rects });
        Ok(())
    }

    pub fn header(&self) -> Option<String> {
        self.header.clone()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get_delta(&mut self) -> VecDeque<SubtitleEntry> {
        std::mem::take(&mut self.entries)
    }
}


/// Metadata for one decoded bitmap subtitle packet.
#[derive(Clone, Copy, Debug)]
pub struct BitmapSubtitleMeta {
    pub pts: Option<i64>,
    pub start_ms: u32,
    pub end_ms: u32,
}

/// Borrowed view of one paletted bitmap rectangle from a decoded subtitle frame.
pub struct BitmapRect<'a> {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub linesize: usize,
    pub indices: &'a [u8],
    pub palette_argb: [u32; 256],
}

/// Decodes bitmap subtitle packets (`VobSub` / `PGS` / `DVB` / `XSUB`) while keeping raw `FFmpeg` pointer
/// handling inside the media wrapper.
pub struct BitmapDecoder {
    inner: codec::decoder::Subtitle,
    current: subtitle::Subtitle,
}

impl BitmapDecoder {
    pub fn create(
        demuxer: &demux::Demuxer,
        index: usize,
    ) -> Result<Self, MediaError> {
        let (stream_info, stream) = demuxer.get_stream_from_index(index)?;
        let codec_ctx = check!(codec::Context::from_parameters(stream.parameters()))?;
        let mut builder = codec_ctx.decoder();
        builder.set_packet_time_base(stream_info.timebase());
        let inner = check!(builder.subtitle())?;
        Ok(Self {
            inner,
            current: subtitle::Subtitle::new(),
        })
    }

    fn clear_current(&mut self) {
        unsafe {
            avsubtitle_free(self.current.as_mut_ptr());
        }
        self.current = subtitle::Subtitle::new();
    }

    pub fn flush(&mut self) {
        self.inner.flush();
    }

    /// Decodes one subtitle packet. Returns `None` for EAGAIN, invalid data, or decode warnings.
    pub fn decode_packet(&mut self, packet: &demux::Packet) -> Option<BitmapSubtitleMeta> {
        self.clear_current();
        let got = match self.inner.decode(packet, &mut self.current) {
            Ok(g) => g,
            Err(ffmpeg::Error::Other { errno: EAGAIN }) => false,
            Err(ffmpeg::Error::InvalidData) => {
                warn!("subtitles::BitmapDecoder: invalid subtitle packet, flushing decoder");
                self.inner.flush();
                false
            }
            Err(e) => {
                warn!("subtitles::BitmapDecoder: decode warning: {e}");
                false
            }
        };
        if !got {
            return None;
        }
        Some(BitmapSubtitleMeta {
            pts: self.current.pts(),
            start_ms: self.current.start(),
            end_ms: self.current.end(),
        })
    }

    /// Returns safe views of all valid bitmap rectangles from the most recently decoded packet.
    pub fn bitmap_rects(&self) -> Vec<BitmapRect<'_>> {
        let mut out = Vec::new();
        for rect in self.current.rects() {
            let subtitle::Rect::Bitmap(bitmap) = rect else {
                continue;
            };
            let ptr: *const AVSubtitleRect = unsafe { bitmap.as_ptr() };
            if ptr.is_null() {
                continue;
            }
            let r = unsafe { &*ptr };
            if r.w <= 0
                || r.h <= 0
                || r.linesize[0] <= 0
                || r.data[0].is_null()
            {
                continue;
            }
            let linesize = usize::try_from(r.linesize[0]).unwrap_or(0);
            let height = usize::try_from(r.h).unwrap_or(0);
            if linesize == 0 || height == 0 {
                continue;
            }
            let total_plane_bytes = linesize.saturating_mul(height);
            let indices =
                unsafe { slice::from_raw_parts(r.data[0], total_plane_bytes) };
            let mut palette_argb = [0u32; 256];
            if !r.data[1].is_null() {
                let n_col = usize::try_from(r.nb_colors.max(0))
                    .unwrap_or(0)
                    .clamp(1, 256);
                let pal_slice =
                    unsafe { slice::from_raw_parts(r.data[1].cast::<u32>(), n_col) };
                palette_argb[..n_col].copy_from_slice(pal_slice);
            }
            out.push(BitmapRect {
                x: r.x,
                y: r.y,
                w: r.w.cast_unsigned(),
                h: r.h.cast_unsigned(),
                linesize,
                indices,
                palette_argb,
            });
        }
        out
    }
}

impl Drop for BitmapDecoder {
    fn drop(&mut self) {
        unsafe {
            avsubtitle_free(self.current.as_mut_ptr());
        }
    }
}
