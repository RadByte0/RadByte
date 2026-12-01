//! Prepares staged logic off the simulation thread.

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rad_core::logic_abi::HostContext;
use rad_core::logic_reload::{Candidate, LogicHost, prepare};
use tracing::{info, warn};

/// Synchronous callback phases in the host tick loop.
#[allow(dead_code)]
pub enum TickPhase {
    Step,
    Boundary,
}

/// Synchronous callback for the active tick and its trailing boundary.
#[allow(dead_code)]
pub type TickHook = Box<dyn FnMut(TickPhase, u64, Option<&HostContext>) + Send>;

pub fn watch(source: PathBuf) -> std::io::Result<TickHook> {
    let shadows = source.with_extension("shadows");
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let (retired_tx, retired_rx) = mpsc::channel::<Candidate>();
    std::thread::Builder::new()
        .name("rad-logic-watch".into())
        .spawn(move || {
            let mut last_prepared = None;
            loop {
                if let Ok(metadata) = source.metadata()
                    && let Ok(modified) = metadata.modified()
                {
                    let stamp = (modified, metadata.len());
                    if last_prepared != Some(stamp) {
                        // SAFETY: The operator explicitly selects a trusted native artifact.
                        match unsafe { prepare(&source, &shadows) } {
                            Ok(candidate) => match ready_tx.try_send(candidate) {
                                Ok(()) => last_prepared = Some(stamp),
                                Err(mpsc::TrySendError::Full(_)) => {}
                                Err(mpsc::TrySendError::Disconnected(_)) => break,
                            },
                            Err(error) => warn!(%error, "could not prepare staged game logic"),
                        }
                    }
                }
                match retired_rx.recv_timeout(Duration::from_secs(1)) {
                    Ok(retired) => drop(retired),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        })?;

    let mut active: Option<LogicHost> = None;
    Ok(Box::new(move |phase, tick, context| {
        if matches!(phase, TickPhase::Step) {
            if let Some(host) = active.as_mut() {
                // SAFETY: The runtime lends its emitter for this call. The
                // experimental module does not yet receive a world state view.
                if let Err(error) = unsafe {
                    host.tick(
                        std::ptr::null_mut(),
                        context.map_or(std::ptr::null(), std::ptr::from_ref),
                        tick,
                    )
                } {
                    warn!(tick, %error, "game logic tick failed");
                }
            }
            return;
        }
        if let Ok(candidate) = ready_rx.try_recv() {
            let started = Instant::now();
            // SAFETY: The experimental ABI exposes no world accessors yet, and
            // its lifecycle callbacks accept a null host view.
            let result = unsafe {
                match active.as_mut() {
                    Some(host) => {
                        match host.exchange_with_checkpoint(candidate, std::ptr::null(), context) {
                            Ok(retired) => {
                                let _ = retired_tx.send(retired);
                                Ok(())
                            }
                            Err((error, rejected)) => {
                                let _ = retired_tx.send(rejected);
                                Err(error)
                            }
                        }
                    }
                    None => LogicHost::start(candidate, std::ptr::null()).map(|host| {
                        active = Some(host);
                    }),
                }
            };
            match result {
                Ok(()) => info!(
                    after_tick = tick,
                    elapsed_us = started.elapsed().as_micros(),
                    "activated game logic"
                ),
                Err(error) => warn!(tick, %error, "rejected staged game logic"),
            }
        }
    }))
}
