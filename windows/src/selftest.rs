//! Reproducible real-time 1080p60 test. No capture, device permissions,
//! stream keys or network connections. Keep the report next to the MP4.
use crate::{
    gpu::Gpu,
    mf::Format,
    session::{BLOCK, Session},
};
use anyhow::{Context, Result, ensure};
use std::{io::Write, time::Duration};

pub fn run(software: bool) -> Result<()> {
    let folder = dirs::video_dir()
        .or_else(dirs::home_dir)
        .context("Videos folder")?
        .join("Midulive")
        .join("Diagnostics");
    let format = Format {
        width: 1920,
        height: 1080,
        fps: 60,
        kbps: 6000,
    };
    let gpu = Gpu::new(format, None, false)?;
    let mut scene = None;
    let mut camera = None;
    let mut pixels = vec![0u8; 320 * 180 * 4];
    gpu.upload(&mut camera, (1, 1), &[196, 220, 70, 255])?;
    let mut session = Session::new(&gpu, software)?;
    let fallback_reason = session.fallback_reason().map(str::to_owned);
    session.outputs.record(folder.to_str().context("Output path")?)?;
    let encoder = if session.accelerated() {
        "hardware"
    } else {
        "software (pipelined)"
    };
    const SECONDS: u64 = 10;
    let mut next = 0;
    let mut longest_gap = 0;
    let mut recovered = 0;
    let mut late = Vec::with_capacity(600);
    let mut work = Vec::with_capacity(600);
    let scheduled = session.clock.scheduled();
    loop {
        let now = session.started.elapsed().as_nanos();
        if now >= Duration::from_secs(SECONDS).as_nanos() {
            break;
        }
        let due = (now * 60 / 1_000_000_000) as u64;
        let tick = crate::session::scheduled_tick(due, next, format.fps);
        if tick >= next && session.video_ready()? {
            let deadline = u128::from(next) * 1_000_000_000 / 60;
            for (i, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let x = i % 320;
                let y = i / 320;
                let bar = (x + 320 - (tick as usize * 3) % 320) % 320 < 9;
                let rgb = if bar {
                    [84, 232, 248, 255]
                } else {
                    [(x / 2 + 92) as u8, (y / 2 + 28) as u8, 88, 255]
                };
                pixel.copy_from_slice(&rgb);
            }
            gpu.upload(&mut scene, (320, 180), &pixels)?;
            gpu.compose(scene.as_ref(), camera.as_ref(), (tick / 150) as usize % 4)?;
            if session.video(&gpu, tick)? {
                recovered += u64::from(due > tick);
                late.push(((now - deadline) / 1000) as u64);
                work.push(((session.started.elapsed().as_nanos() - now) / 1000) as u64);
                longest_gap = longest_gap.max(tick - next);
                next = tick + 1;
            }
        }
        let audio_due = (now * 48_000 / 1_000_000_000) as u64;
        while session.audio_samples + BLOCK as u64 <= audio_due {
            session.audio(&[0; BLOCK * 2])?;
        }
        let wait = crate::session::wait_time(
            session.started.elapsed(),
            next,
            format.fps,
            session.audio_samples,
            next <= tick,
        );
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
    }
    let frames = session.frames;
    let elapsed = session.started.elapsed().as_secs_f64();
    let (file, encoded) = session.finish_counted()?;
    let file = file.context("Missing self-test recording")?;
    longest_gap = longest_gap.max(600 - next);
    let mut report = std::fs::File::create_new(file.path.with_extension("txt"))?;
    writeln!(report, "Midulive {} Windows BETA", env!("CARGO_PKG_VERSION"))?;
    writeln!(
        report,
        "Synthetic layers only. No desktop, camera, microphone or network."
    )?;
    writeln!(report, "1920x1080 60 fps, H.264 6000 kbps, AAC 48 kHz stereo")?;
    writeln!(report, "Adapter: {}", gpu.adapter)?;
    writeln!(
        report,
        "D3D11: {}  H.264: {encoder}",
        if gpu.warp { "WARP" } else { "GPU" }
    )?;
    if let Some(reason) = fallback_reason {
        writeln!(report, "CPU encoder reason: {reason}")?;
    }
    writeln!(
        report,
        "Submitted: {frames}/600 in {elapsed:.3}s ({:.2} fps)",
        frames as f64 / elapsed
    )?;
    writeln!(
        report,
        "Skipped: {}  Longest consecutive skip: {longest_gap}",
        600u64.saturating_sub(frames)
    )?;
    writeln!(report, "Encoded: {encoded}/600")?;
    writeln!(report, "Overdue frames recovered: {recovered}")?;
    writeln!(report, "Recording packets dropped: {}", file.dropped_packets())?;
    ensure!(frames > 0, "No frames submitted");
    writeln!(report, "MMCSS capture: {scheduled}")?;
    for (name, mut series) in [("Schedule delay", late), ("Frame work", work)] {
        series.sort_unstable();
        let percentile = |p| series[(series.len() - 1) * p / 100];
        writeln!(
            report,
            "{name} us: p50 {} p95 {} p99 {} max {}",
            percentile(50usize),
            percentile(95),
            percentile(99),
            series.last().unwrap()
        )?;
    }
    Ok(())
}
