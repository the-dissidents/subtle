#![allow(clippy::cast_ptr_alignment)]

use std::{collections::VecDeque, slice};

use ffmpeg::codec;
use ffmpeg::codec::subtitle;
use ffmpeg::error::EAGAIN;
use ffmpeg_sys_next::{AVSubtitleRect, avsubtitle_free};
use getset::{CopyGetters, Getters};
use log::warn;

use crate::media::{demux, internal::{MediaError, check}, units};

/// Owned paletted bitmap rectangle from a decoded subtitle frame (`VobSub` / `PGS` / etc.).
#[derive(Clone, Debug)]
pub struct BitmapRect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub linesize: usize,
    pub indices: Vec<u8>,
    pub palette_argb: [u32; 256],
}

#[derive(Clone, Debug, serde::Serialize, ts_rs::TS)]
#[serde(rename = "BackendSubtitleRect", rename_all = "camelCase", tag = "type")]
#[ts(export)]
pub enum SubtitleRect {
    // Note: SRT decodes into ASS in ffmpeg
    Ass { content: String },
    Text { content: String },
    Bitmap {
        #[serde(skip)]
        #[ts(skip)]
        bitmap: Box<BitmapRect>,
    },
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
    current: subtitle::Subtitle,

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

        let codec_name = stream.parameters().id().name();
        let codecxt = check!(codec::Context::from_parameters(stream.parameters()))?;
        let mut builder = codecxt.decoder();
        if demux::is_bitmap_subtitle_codec_name(codec_name) {
            builder.set_packet_time_base(stream_info.timebase());
        }
        let decoder = check!(builder.subtitle())?;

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

        Ok(Decoder {
            inner: decoder,
            current: subtitle::Subtitle::new(),
            stream_info,
            entries: VecDeque::new(),
            header,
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
        self.stream_info.byte_pos_can_update = true;
        self.stream_info.byte_pos = -1;
        self.entries.clear();
        self.clear_current();
    }

    fn bitmap_rect_from(bitmap: &subtitle::Bitmap<'_>) -> Option<BitmapRect> {
        let ptr: *const AVSubtitleRect = unsafe { bitmap.as_ptr() };
        if ptr.is_null() {
            return None;
        }
        let r = unsafe { &*ptr };
        if r.w <= 0 || r.h <= 0 || r.linesize[0] <= 0 || r.data[0].is_null() {
            return None;
        }
        let linesize = usize::try_from(r.linesize[0]).unwrap_or(0);
        let height = usize::try_from(r.h).unwrap_or(0);
        if linesize == 0 || height == 0 {
            return None;
        }
        let total_plane_bytes = linesize.saturating_mul(height);
        let indices = unsafe { slice::from_raw_parts(r.data[0], total_plane_bytes) };
        let mut palette_argb = [0u32; 256];
        if !r.data[1].is_null() {
            let n_col = usize::try_from(r.nb_colors.max(0))
                .unwrap_or(0)
                .clamp(1, 256);
            let pal_slice =
                unsafe { slice::from_raw_parts(r.data[1].cast::<u32>(), n_col) };
            palette_argb[..n_col].copy_from_slice(pal_slice);
        }
        Some(BitmapRect {
            x: r.x,
            y: r.y,
            w: r.w.cast_unsigned(),
            h: r.h.cast_unsigned(),
            linesize,
            indices: indices.to_vec(),
            palette_argb,
        })
    }

    /// Decodes one subtitle packet into an entry without queueing it.
    pub fn decode_packet(
        &mut self,
        packet: &demux::Packet,
    ) -> Result<Option<SubtitleEntry>, MediaError> {
        self.clear_current();
        let got = self.inner.decode(packet, &mut self.current)
            .or_else(|e| match e {
                ffmpeg::Error::Other { errno: EAGAIN } => {
                    warn!("subtitles::Decoder: EAGAIN (unexpected)");
                    Ok(false)
                },
                ffmpeg::Error::InvalidData => {
                    warn!("subtitles::Decoder: invalid subtitle packet, flushing");
                    self.inner.flush();
                    Ok(false)
                },
                e => Err(e),
            });
        let got = check!(got)?;
        if !got {
            return Ok(None);
        }

        let (pts, base) =
            self.current.pts()
                .filter(|&p| p > 0 || packet.pts().unwrap_or(0) <= 0)
                .map(|p| (p, units::DEFAULT_TIMEBASE))
                .or_else(|| packet.pts().map(|p| (p, self.stream_info.timebase())))
                .or_else(|| packet.dts().map(|d| (d, self.stream_info.timebase())))
                .unwrap_or((0, units::DEFAULT_TIMEBASE));

        let units::Seconds(pts_seconds) =
            units::Timestamp(pts).to_seconds(base);
        let pkt_dur_sec = if packet.duration() > 0 {
            units::Timestamp(packet.duration())
                .to_seconds(self.stream_info.timebase())
                .0
                .max(0.0)
        } else {
            0.0
        };

        let start_ms = self.current.start();
        let end_ms = self.current.end();
        let has_explicit_end = end_ms > start_ms && end_ms < u32::MAX / 2;
        let start_sec = pts_seconds + f64::from(start_ms) / 1000.0;
        let end_sec = if has_explicit_end {
            pts_seconds + f64::from(end_ms) / 1000.0
        } else if pkt_dur_sec > 0.0 {
            start_sec + pkt_dur_sec
        } else {
            start_sec
        };

        let rects = self.current.rects().filter_map(|rect| match rect {
            subtitle::Rect::Ass(a) =>
                Some(SubtitleRect::Ass { content: a.get().to_owned() }),
            subtitle::Rect::Text(t) =>
                Some(SubtitleRect::Text { content: t.get().to_owned() }),
            subtitle::Rect::Bitmap(b) =>
                Self::bitmap_rect_from(&b)
                    .map(|bitmap| SubtitleRect::Bitmap { bitmap: Box::new(bitmap) }),
            subtitle::Rect::None(_) => Some(SubtitleRect::Unsupported),
        }).collect();

        Ok(Some(SubtitleEntry {
            start: units::Seconds(start_sec),
            end: units::Seconds(end_sec),
            rects,
        }))
    }

    pub fn feed(&mut self, packet: &demux::Packet) -> Result<(), MediaError> {
        if self.stream_info.byte_pos_can_update {
            self.stream_info.byte_pos = packet.position();
        }

        if let Some(entry) = self.decode_packet(packet)? {
            self.entries.push_back(entry);
        }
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

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe {
            avsubtitle_free(self.current.as_mut_ptr());
        }
    }
}
