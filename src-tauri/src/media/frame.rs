pub use ffmpeg_next::frame::{Audio as AudioData, Video as VideoData};

use crate::media::units;

pub enum Frame {
    Audio(Audio),
    Video(Video)
}

pub struct FrameMetadata {
    #[expect(unused)]
    pub byte_pos: isize,
    pub pkt_pos: i64,
    pub time: units::Seconds,
}

pub struct Audio {
    pub meta: FrameMetadata,
    pub decoded: AudioData,
}

pub struct Video {
    pub meta: FrameMetadata,
    pub decoded: VideoData,
}

// SAFETY: A decoded frame exclusively owns its AVBuffer references and is moved between threads
// without sharing concurrent access (e.g. from a decode thread to the OCR consumer thread).
unsafe impl Send for Video {}

impl From<Audio> for Frame {
    fn from(value: Audio) -> Self {
        Frame::Audio(value)
    }
}

impl From<Video> for Frame {
    fn from(value: Video) -> Self {
        Frame::Video(value)
    }
}

impl Frame {
    #[expect(unused)]
    pub fn meta(&self) -> &FrameMetadata {
        match self {
            Frame::Audio(f) => &f.meta,
            Frame::Video(f) => &f.meta,
        }
    }
}