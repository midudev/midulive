//! Keep the permission and PipeWire connection scoped to one capture session.
use anyhow::{Context, Result, bail};
use ashpd::desktop::{
    PersistMode, Session,
    screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType},
};
use gst::{glib, prelude::*};
use std::{
    os::fd::{AsRawFd, OwnedFd},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

pub struct Grant {
    session: Session<Screencast>,
    fd: OwnedFd,
    node: u32,
    serial: Option<u64>,
}

impl Grant {
    pub fn request(stop: &AtomicBool) -> Result<Self> {
        glib::MainContext::new().block_on(async {
            let proxy = Screencast::new().await.context("Desktop portal unavailable")?;
            let session = proxy.create_session(Default::default()).await?;
            let result = futures_lite::future::or(select(&proxy, &session), async {
                while !stop.load(Ordering::Acquire) {
                    glib::timeout_future(Duration::from_millis(100)).await;
                }
                bail!("Screen selection cancelled")
            })
            .await;
            match result {
                Ok((fd, node, serial)) => Ok(Self {
                    session,
                    fd,
                    node,
                    serial,
                }),
                Err(error) => {
                    close(&session).await;
                    Err(error)
                }
            }
        })
    }

    pub fn configure(&self, source: &gst::Element) {
        source.set_property("fd", self.fd.as_raw_fd());
        if let Some(serial) = self.serial {
            source.set_property("target-object", serial.to_string());
        } else {
            // Older portal versions only provide a node ID on the restricted fd.
            source.set_property("path", self.node.to_string());
        }
    }
}

async fn select(proxy: &Screencast, session: &Session<Screencast>) -> Result<(OwnedFd, u32, Option<u64>)> {
    let cursor = proxy.available_cursor_modes().await.unwrap_or_default();
    let options = SelectSourcesOptions::default()
        .set_sources(SourceType::MONITOR | SourceType::WINDOW)
        .set_multiple(false)
        .set_persist_mode(PersistMode::DoNot)
        .set_cursor_mode(
            cursor
                .contains(CursorMode::EMBEDDED)
                .then_some(CursorMode::EMBEDDED),
        );
    proxy.select_sources(session, options).await?.response()?;
    let result = proxy.start(session, None, Default::default()).await?.response()?;
    let stream = result.streams().first().context("No screen selected")?;
    let fd = proxy.open_pipe_wire_remote(session, Default::default()).await?;
    Ok((fd, stream.pipe_wire_node_id(), stream.pipewire_serial()))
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
