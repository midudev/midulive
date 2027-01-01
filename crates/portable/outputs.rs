//! One bounded delivery path per destination, independent of the platform encoder.
use crate::{
    config::Destination,
    engine::{
        flv::{self, MediaPacket, StreamInfo},
        output::{BroadcastOptions, Broadcaster, Headers, OutputWorkers},
        recorder::{Recorder, Recording},
        video_encoder::KeyframeRequester,
    },
};
use anyhow::{Result, ensure};

pub struct Outputs {
    tails: Vec<(u32, crate::engine::audio::AudioSinkFn)>,
    workers: OutputWorkers,
    pub live: Option<Broadcaster>,
    pub file: Option<(Recorder, Recording)>,
    headers: Headers,
    request: KeyframeRequester,
    info: StreamInfo,
    #[cfg(target_os = "linux")]
    governor: Option<super::governor::Governor>,
}

impl Outputs {
    pub fn new(
        info: StreamInfo,
        request: KeyframeRequester,
        #[cfg(target_os = "linux")] adaptive: bool,
    ) -> Self {
        let mut headers = Headers::default();
        headers.update(&flv::metadata_packet(&info));
        headers.update(&flv::audio_sequence_header());
        Self {
            tails: Vec::new(),
            workers: OutputWorkers::default(),
            live: None,
            file: None,
            headers,
            request,
            info,
            #[cfg(target_os = "linux")]
            governor: adaptive.then(|| super::governor::Governor::new(info.video_kbps, 1)),
        }
    }
    /// The next encoder bitrate, when the queues of the destinations ask for
    /// a change or a past reduction no longer applies.
    #[cfg(target_os = "linux")]
    pub fn adapt(&mut self, current: u32, now: std::time::Instant) -> Option<u32> {
        match (&mut self.governor, &self.live) {
            (Some(governor), Some(live)) => governor.step(&live.queue_samples(), current, now),
            _ => (current != self.info.video_kbps).then_some(self.info.video_kbps),
        }
    }
    pub fn push(&mut self, packet: MediaPacket) {
        if !packet.header && packet.kind == flv::PacketKind::Audio {
            self.tails.retain(|(end, send)| {
                if (packet.ts_ms.wrapping_sub(*end) as i32) >= 0 {
                    return false;
                }
                send(packet.clone());
                true
            });
        }
        self.headers.update(&packet);
        if let Some((recorder, _)) = &self.file {
            recorder.push(&packet);
        }
        if let Some(live) = &self.live {
            live.push(&packet);
        }
    }
    pub fn record(&mut self, dir: &str) -> Result<()> {
        ensure!(self.file.is_none(), "Already recording");
        self.file = Some(Recorder::start(
            dir,
            self.info,
            self.headers.clone(),
            self.request.clone(),
            &self.workers,
        )?);
        (self.request)(Some(0), crate::engine::video_encoder::KeyframeNeed::Now);
        Ok(())
    }
    pub fn publish(&mut self, destinations: &[Destination]) -> Result<()> {
        ensure!(
            !destinations.is_empty() && destinations.iter().all(Destination::is_configured),
            "Missing server or key"
        );
        ensure!(self.live.is_none(), "Already streaming");
        ensure!(destinations.len() <= 3, "Too many destinations");
        for destination in destinations {
            crate::endpoint::validate(&destination.server, &destination.key)?;
        }
        let options = BroadcastOptions {
            hevc: false,
            auto_reconnect: true,
            max_reconnect_attempts: None,
            video_tracks: 1,
        };
        self.live = Some(Broadcaster::start(
            self.workers.clone(),
            destinations,
            options,
            self.headers.clone(),
            self.request.clone(),
        ));
        Ok(())
    }
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    pub fn detach_file(&mut self, now_ms: u32) -> Option<Recording> {
        let (recorder, file) = self.file.take()?;
        if let Some(tail) = recorder.finish_audio(now_ms, self.info.fps) {
            self.tails.push(tail);
        }
        Some(file)
    }
    pub fn finish(&mut self) -> Option<Recording> {
        self.tails.clear();
        self.stop_stream();
        let recording = self.close_file();
        self.workers.wait();
        recording
    }
    pub fn stop_stream(&mut self) {
        if let Some(live) = self.live.take() {
            live.stop();
        }
    }
    pub fn close_file(&mut self) -> Option<Recording> {
        self.file.take().map(|(recorder, recording)| {
            drop(recorder);
            recording
        })
    }
}
impl Drop for Outputs {
    fn drop(&mut self) {
        self.finish();
    }
}
