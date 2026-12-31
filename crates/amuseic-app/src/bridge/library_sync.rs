use super::state::{current_auth_bridge_thread, shared_runtime};
use amuseic_engine::EngineEvent;
pub use amuseic_engine::library_sync::*;
use cxx_qt_lib::QString;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::broadcast::error::RecvError;

pub(crate) fn start_qt_event_forwarder() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let mut rx = amuseic_engine::subscribe_events();
    shared_runtime().spawn(async move {
        loop {
            match rx.recv().await {
                Ok(EngineEvent::LibrarySyncProgress(progress)) => {
                    if let Some(qt_thread) = current_auth_bridge_thread() {
                        let _ = qt_thread.queue(move |mut qobj| {
                            qobj.as_mut().set_library_sync_active(progress.active);
                            qobj.as_mut()
                                .set_library_sync_stage(QString::from(&progress.stage));
                            qobj.as_mut().set_library_sync_progress(progress.progress);
                            qobj.as_mut()
                                .set_library_sync_completed_steps(progress.completed_steps as i32);
                            qobj.as_mut()
                                .set_library_sync_total_steps(progress.total_steps as i32);
                            qobj.as_mut()
                                .set_library_sync_last_unix(progress.last_sync_unix as i64);
                            qobj.as_mut()
                                .set_library_sync_error(QString::from(&progress.error));
                        });
                    }
                }
                Ok(EngineEvent::LibraryRefreshed { playlists }) => {
                    if let Some(qt_thread) = current_auth_bridge_thread() {
                        let playlists_json =
                            playlists.and_then(|items| serde_json::to_string(&items).ok());
                        let _ = qt_thread.queue(move |mut qobj| {
                            if let Some(json) = playlists_json {
                                qobj.as_mut().set_playlists_json(QString::from(&json));
                            }
                            let next = qobj.as_ref().library_revision.wrapping_add(1);
                            qobj.as_mut().set_library_revision(next);
                        });
                    }
                }
                Ok(_) => {}
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            }
        }
    });
}
