//! Keep the permission and PipeWire connection scoped to one capture session.
use anyhow::{Context, Result, bail};
use ashpd::desktop::{
    PersistMode, Session,
    screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType},
};
use futures_lite::Stream;
use gst::{glib, prelude::*};
use std::{
    os::fd::{AsRawFd, OwnedFd},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    task::{Context as TaskContext, Waker},
    time::Duration,
};

pub struct Grant {
    session: Session<Screencast>,
    fd: OwnedFd,
    node: u32,
    serial: Option<u64>,
}

impl Grant {
    /// With `restore` the portal may reopen the same surface without asking,
    /// if the person allowed it, and returns the next single-use token.
    pub fn request(stop: &AtomicBool, restore: Option<Option<&str>>) -> Result<(Self, Option<String>)> {
        glib::MainContext::new().block_on(async {
            let proxy = Screencast::new().await.context("Desktop portal unavailable")?;
            let session = proxy.create_session(Default::default()).await?;
            let result = futures_lite::future::or(select(&proxy, &session, restore), async {
                while !stop.load(Ordering::Acquire) {
                    glib::timeout_future(Duration::from_millis(100)).await;
                }
                bail!("Screen selection cancelled")
            })
            .await;
            match result {
                Ok(Surface {
                    fd,
                    node,
                    serial,
                    token,
                }) => Ok((
                    Self {
                        session,
                        fd,
                        node,
                        serial,
                    },
                    token,
                )),
                Err(error) => {
                    close(&session).await;
                    Err(error)
                }
            }
        })
    }

    /// `fps` may change while the screen is being captured.
    pub fn configure(&self, source: &gst::Element, fps: Arc<AtomicU32>) -> Result<()> {
        source.set_property("fd", self.fd.as_raw_fd());
        if let Some(serial) = self.serial {
            source.set_property("target-object", serial.to_string());
        } else {
            // Older portal versions only provide a node ID on the restricted fd.
            source.set_property("path", self.node.to_string());
        }
        // Some portal backends alternate an initial zero PTS with absolute
        // CLOCK_MONOTONIC timestamps. Scheduling against both in GstBaseSrc
        // can stall the entire pipeline for the host's uptime. PipeWire already
        // paces capture. The downstream imagefreeze element timestamps the
        // latest converted frame against the shared audio clock.
        source.set_property(
            "stream-properties",
            gst::Structure::builder("props")
                .field("stream.is-live", "false")
                .build(),
        );
        // Bound conversion *before* touching any pixels. videorate in
        // GStreamer 1.22 can abort on a single 0/1 frame without duration.
        let next = AtomicU64::new(0);
        let on_time = move |now: u64| {
            let fps = u128::from(fps.load(Ordering::Relaxed).max(1));
            if now < next.load(Ordering::Relaxed) {
                return false;
            }
            let slot = u128::from(now) * fps / 1_000_000_000;
            next.store(
                ((slot + 1) * 1_000_000_000).div_ceil(fps) as u64,
                Ordering::Relaxed,
            );
            true
        };
        source
            .static_pad("src")
            .context("Missing PipeWire pad")?
            .add_probe(gst::PadProbeType::BUFFER, move |pad, _| {
                let Some(time) = pad.parent_element().and_then(|el| el.current_running_time()) else {
                    return gst::PadProbeReturn::Drop;
                };
                if on_time(time.nseconds()) {
                    gst::PadProbeReturn::Ok
                } else {
                    gst::PadProbeReturn::Drop
                }
            })
            .context("Failed to configure PipeWire timing")?;
        Ok(())
    }

    // Both the portal and the producer may revoke a capture. A paced
    // still image must never keep the microphone or a broadcast active
    // after permission has ended. The media loop also drives this stream.
    pub fn watch(&self, pipeline: &gst::Pipeline) -> Result<impl FnMut() -> bool + '_> {
        let pad = pipeline
            .by_name("screen")
            .and_then(|el| el.static_pad("src"))
            .context("Missing PipeWire pad")?;
        let mut closed = Box::pin(glib::MainContext::new().block_on(self.session.receive_closed())?);
        Ok(move || {
            pad.pad_flags().contains(gst::PadFlags::EOS)
                || closed
                    .as_mut()
                    .poll_next(&mut TaskContext::from_waker(Waker::noop()))
                    .is_ready()
        })
    }
}

struct Surface {
    fd: OwnedFd,
    node: u32,
    serial: Option<u64>,
    token: Option<String>,
}

async fn select(
    proxy: &Screencast,
    session: &Session<Screencast>,
    restore: Option<Option<&str>>,
) -> Result<Surface> {
    let cursor = proxy.available_cursor_modes().await.unwrap_or_default();
    let options = SelectSourcesOptions::default()
        .set_sources(SourceType::MONITOR | SourceType::WINDOW)
        .set_multiple(false)
        .set_persist_mode(if restore.is_some() {
            PersistMode::ExplicitlyRevoked
        } else {
            PersistMode::DoNot
        })
        .set_restore_token(restore.flatten())
        .set_cursor_mode(
            cursor
                .contains(CursorMode::EMBEDDED)
                .then_some(CursorMode::EMBEDDED),
        );
    proxy.select_sources(session, options).await?.response()?;
    let result = proxy.start(session, None, Default::default()).await?.response()?;
    let stream = result.streams().first().context("No screen selected")?;
    let fd = proxy.open_pipe_wire_remote(session, Default::default()).await?;
    Ok(Surface {
        fd,
        node: stream.pipe_wire_node_id(),
        serial: stream.pipewire_serial(),
        token: result.restore_token().map(str::to_owned),
    })
}

async fn close(session: &Session<Screencast>) {
    futures_lite::future::or(
        async {
            let _ = session.close().await;
        },
        glib::timeout_future(Duration::from_secs(2)),
    )
    .await;
}

impl Drop for Grant {
    fn drop(&mut self) {
        glib::MainContext::new().block_on(close(&self.session));
    }
}
