use crate::media::{audio::{self, AudioSink}, demux, frame, internal::MediaError, units, video::{self, VideoSession}, subtitles};

pub struct Session {
    demuxer: demux::Demuxer,
    audio: Option<(audio::Decoder, audio::AudioSinkKind)>,
    video: Option<VideoSession>,
    subtitles: Option<subtitles::Decoder>,
}

impl Session {
    pub fn demuxer(&self) -> &demux::Demuxer {
        &self.demuxer
    }
    pub fn audio(&self) -> Option<&(audio::Decoder, audio::AudioSinkKind)> {
        self.audio.as_ref()
    }
    pub fn video(&self) -> Option<&VideoSession> {
        self.video.as_ref()
    }
    pub fn subtitles(&self) -> Option<&subtitles::Decoder> {
        self.subtitles.as_ref()
    }
    pub fn audio_mut(&mut self) -> Option<&mut (audio::Decoder, audio::AudioSinkKind)> {
        self.audio.as_mut()
    }
    pub fn video_mut(&mut self) -> Option<&mut VideoSession> {
        self.video.as_mut()
    }
    pub fn subtitles_mut(&mut self) -> Option<&mut subtitles::Decoder> {
        self.subtitles.as_mut()
    }
}

unsafe impl Send for Session {}

impl Session {
    pub fn create(path: &std::path::Path) -> Result<Self, MediaError> {
        Ok(Self {
            demuxer: demux::Demuxer::open(path)?,
            audio: None,
            video: None,
            subtitles: None,
        })
    }

    fn flush(&mut self) {
        if let Some((d, s)) = self.audio.as_mut() {
            d.flush();
            s.clear();
        }
        if let Some(v) = self.video.as_mut() {
            v.flush();
        }
        if let Some(d) = self.subtitles.as_mut() {
            d.flush();
        }
    }

    pub fn seek(&mut self, time: units::Seconds) -> Result<(), MediaError> {
        self.demuxer.seek(time)?;
        self.flush();
        Ok(())
    }

    pub fn seek_byte_pos(&mut self, pos: i64) -> Result<(), MediaError> {
        self.demuxer.seek_byte_pos(pos)?;
        self.flush();
        Ok(())
    }

    pub fn seek_audio(&mut self, time: units::Seconds) -> Result<(), MediaError> {
        let (d, _c) = self.audio.as_ref().unwrap();
        self.demuxer.seek_stream(time, d.stream_info())?;
        self.flush();
        Ok(())
    }

    pub fn seek_video(&mut self, time: units::Seconds) -> Result<(), MediaError> {
        let v = self.video.as_ref().unwrap();
        self.demuxer.seek_stream(time, v.stream_info())?;
        self.flush();
        Ok(())
    }

    pub fn open_audio_player(&mut self, index: Option<usize>) -> Result<(), MediaError> {
        let decoder = audio::Decoder::create(&self.demuxer, index)?;
        let sink = audio::Player::create(&decoder)?;
        self.audio = Some((decoder, sink.into()));
        Ok(())
    }

    pub fn open_video_player(
        &mut self, index: Option<usize>, accel: bool
    ) -> Result<(), MediaError> {
        let decoder = video::Decoder::create(&self.demuxer, index, accel)?;
        let sink = video::Player::create(&decoder)?;
        self.video = Some(VideoSession::Player(decoder, sink));
        Ok(())
    }

    pub fn open_audio_sampler(
        &mut self, index: Option<usize>, sample_per_second: usize
    ) -> Result<(), MediaError> {
        let decoder = audio::Decoder::create(&self.demuxer, index)?;
        let sink = audio::Sampler::create(&decoder, sample_per_second)?;
        self.audio = Some((decoder, sink.into()));
        Ok(())
    }

    pub fn open_video_sampler(&mut self, index: Option<usize>) -> Result<(), MediaError> {
        let sampler = video::Sampler::create(&self.demuxer, index)?;
        self.video = Some(VideoSession::Sampler(sampler));
        Ok(())
    }

    pub fn open_subtitles_decoder(&mut self, index: Option<usize>) -> Result<(), MediaError> {
        let decoder = subtitles::Decoder::create(&self.demuxer, index)?;
        self.subtitles = Some(decoder);
        Ok(())
    }

    /// returns `Ok(false)` on EOF
    pub fn try_feed(&mut self) -> Result<bool, MediaError> {
        let Some((i, packet)) = self.demuxer.next_packet() else {
            if let Some(VideoSession::Sampler(s)) = self.video_mut() {
                s.flush_eof();
            }
            return Ok(false);
        };
        if let Some((d, _)) = self.audio_mut()
            && d.stream_info().index() == i
        {
            d.feed(&packet)?;
        }
        match self.video_mut() {
            Some(VideoSession::Player(d, _)) if d.stream_info().index() == i => {
                d.feed(&packet)?;
            }
            Some(VideoSession::Sampler(s)) if s.stream_info().index() == i => {
                s.feed_packet(&packet);
            }
            _ => {}
        }
        if let Some(d) = self.subtitles_mut()
            && d.stream_info().index() == i
        {
            d.feed(&packet)?;
        }
        Ok(true)
    }

    pub fn try_process(&mut self)
        -> Result<(i32, Option<frame::Audio>, Option<frame::Video>), MediaError>
    {
        self.try_process_skipping_before(units::Seconds(f64::NEG_INFINITY))
    }

    pub fn try_process_skipping_before(&mut self, when: units::Seconds)
        -> Result<(i32, Option<frame::Audio>, Option<frame::Video>), MediaError>
    {
        let mut count = 0;
        let mut last_audio: Option<frame::Audio> = None;
        let mut last_video: Option<frame::Video> = None;

        loop {
            if let Some((d, c)) = self.audio_mut()
                && let Some(f) = d.try_receive()?
            {
                if f.meta.time >= when {
                    c.process(f)?;
                    count += 1;
                    continue;
                }
                last_audio = Some(f);
            }
            if let Some(VideoSession::Player(d, c)) = self.video_mut()
                && let Some(f) = d.try_receive()?
            {
                if f.meta.time >= when {
                    c.process(f)?;
                    count += 1;
                    continue;
                }
                last_video = Some(f);
            }
            break;
        }
        Ok((count, last_audio, last_video))
    }
}
