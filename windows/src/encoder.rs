//! On the CPU path, overlap H.264 with capture of the next frame. There is
//! precisely one in-flight job and no backlog of raw frames. Hardware MFTs
//! already have asynchronous input credits and stay on the D3D thread.
use crate::{
    avc::Avc,
    engine::flv::MediaPacket,
    mf::{self, Apartment, Format, Transform},
};
use anyhow::{Context, Result, ensure};
use crossbeam_channel::{Receiver, Sender, TryRecvError, bounded};
use std::thread::JoinHandle;
use windows::Win32::Media::MediaFoundation::IMFSample;

pub struct H264 {
    codec: Transform,
    avc: Avc,
}

impl H264 {
    fn new(codec: Transform) -> Result<Self> {
        let mut avc = Avc::default();
        if let Some(data) = codec.sequence_header() {
            avc.packetize(&data, 0, |_| {})?;
        }
        Ok(Self { codec, avc })
    }

    fn input(&mut self, sample: &IMFSample, timing: Timing) -> Result<()> {
        if timing.idr {
            self.codec.request_idr();
        }
        self.codec.input(sample, timing.time, timing.duration)
    }

    fn drain(&mut self, finish: bool, mut emit: impl FnMut(MediaPacket)) -> Result<()> {
        let send = |sample: &IMFSample| {
            let time = unsafe { sample.GetSampleTime()? }.max(0);
            mf::with_bytes(sample, |bytes| {
                self.avc.packetize(bytes, (time / 10_000) as u32, &mut emit)
            })
        };
        if finish {
            self.codec.finish(send)
        } else {
            self.codec.poll(send)
        }
    }
}

pub struct Timing {
    pub time: i64,
    pub duration: i64,
    pub idr: bool,
}

enum Job {
    Frame(Option<mf::SystemBuffer>, Timing),
    Finish,
}

pub enum Sample {
    Texture(IMFSample),
    Pixels(Option<mf::SystemBuffer>),
}

pub enum Codec {
    Inline(H264),
    Threaded(Worker),
}

impl Codec {
    pub fn hardware(codec: Transform) -> Result<Self> {
        Ok(Self::Inline(H264::new(codec)?))
    }

    pub fn software(format: Format) -> Result<Self> {
        Ok(Self::Threaded(Worker::new(format)?))
    }

    pub fn ready(&self) -> bool {
        match self {
            Self::Inline(encoder) => encoder.codec.ready(),
            Self::Threaded(_) => true,
        }
    }

    pub fn input(&mut self, sample: Sample, timing: Timing) -> Result<()> {
        match (self, sample) {
            (Self::Inline(encoder), Sample::Texture(sample)) => encoder.input(&sample, timing),
            (Self::Threaded(worker), Sample::Pixels(buffer)) => worker.submit(Job::Frame(buffer, timing)),
            _ => anyhow::bail!("Incorrect H.264 sample type"),
        }
    }

    pub fn drain(&mut self, wait: bool, finish: bool, mut emit: impl FnMut(MediaPacket)) -> Result<()> {
        match self {
            Self::Inline(encoder) => encoder.drain(finish, emit),
            Self::Threaded(worker) => {
                if worker.pending {
                    worker.receive(wait || finish, &mut emit)?;
                }
                if finish {
                    worker.submit(Job::Finish)?;
                    worker.receive(true, emit)?;
                }
                Ok(())
            }
        }
    }
}

pub struct Worker {
    jobs: Option<Sender<Job>>,
    results: Receiver<Result<Vec<MediaPacket>>>,
    thread: Option<JoinHandle<()>>,
    pending: bool,
}

impl Worker {
    fn new(format: Format) -> Result<Self> {
        let (jobs, input) = bounded(1);
        let (output, results) = bounded(1);
        let thread = std::thread::Builder::new()
            .name("midulive-h264".into())
            .spawn(move || {
                let run = || -> Result<()> {
                    let _apartment = Apartment::new()?;
                    let mut encoder = H264::new(Transform::h264(format, None)?)?;
                    // Report startup errors before a file or connection can be opened.
                    if output.send(Ok(Vec::new())).is_err() {
                        return Ok(());
                    }
                    let mut pixels = None;
                    for job in input {
                        let mut packets = Vec::new();
                        let finish = matches!(job, Job::Finish);
                        if let Job::Frame(frame, timing) = job {
                            if frame.is_some() {
                                pixels = frame;
                            }
                            // Never mutate timestamps on a previously submitted sample.
                            let sample = pixels.as_ref().context("Missing NV12 pixels")?.sample()?;
                            encoder.input(&sample, timing)?;
                        }
                        encoder.drain(finish, |packet| packets.push(packet))?;
                        if output.send(Ok(packets)).is_err() || finish {
                            break;
                        }
                    }
                    Ok(())
                };
                if let Err(error) = run() {
                    let _ = output.send(Err(error));
                }
            })?;
        let mut worker = Self {
            jobs: Some(jobs),
            results,
            thread: Some(thread),
            pending: true,
        };
        worker.receive(true, |_| {})?;
        Ok(worker)
    }

    fn submit(&mut self, job: Job) -> Result<()> {
        ensure!(!self.pending, "H.264 worker busy");
        self.jobs
            .as_ref()
            .context("H.264 closed")?
            .send(job)
            .map_err(|_| anyhow::anyhow!("H.264 worker stopped"))?;
        self.pending = true;
        Ok(())
    }

    fn receive(&mut self, wait: bool, emit: impl FnMut(MediaPacket)) -> Result<()> {
        let packets = if wait {
            self.results.recv().context("H.264 worker stopped")??
        } else {
            match self.results.try_recv() {
                Ok(result) => result?,
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => anyhow::bail!("H.264 worker stopped"),
            }
        };
        self.pending = false;
        packets.into_iter().for_each(emit);
        Ok(())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // At most one reply is outstanding and fits in the result channel.
        self.jobs.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
