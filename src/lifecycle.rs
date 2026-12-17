//! Long-running process helpers: shutdown signals and idle memory trimming.

use crate::engine::Activity;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinHandle;

pub const IDLE_TRIM_INTERVAL: Duration = Duration::from_secs(2);

/// Resolves on Ctrl-C (all platforms) or SIGTERM (Unix).
pub async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    {
        let term = async {
            match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
                Ok(mut s) => {
                    s.recv().await;
                }
                Err(_) => std::future::pending::<()>().await,
            }
        };
        tokio::select! {
            _ = ctrl_c => {}
            _ = term => {}
        }
    }
    #[cfg(not(unix))]
    ctrl_c.await;
}

/// Asks mimalloc to return unused pages to the OS.
pub fn trim_memory() {
    // SAFETY: `mi_collect` only walks and releases mimalloc's own free
    // pages; it takes no pointers and is safe to call from any thread.
    unsafe { libmimalloc_sys::mi_collect(true) }
}

/// Every 2 s, trims memory once after work happened and nothing is in flight.
pub fn spawn_idle_trimmer(activity: Arc<Activity>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(IDLE_TRIM_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            if activity.take_idle_after_work() {
                trim_memory();
            }
        }
    })
}
