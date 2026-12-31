use super::qobject;
pub use amuseic_engine::state::*;
use std::sync::{Mutex, OnceLock};

fn auth_bridge_thread_slot() -> &'static Mutex<Option<cxx_qt::CxxQtThread<qobject::AuthBridge>>> {
    static SLOT: OnceLock<Mutex<Option<cxx_qt::CxxQtThread<qobject::AuthBridge>>>> =
        OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

pub(super) fn register_auth_bridge_thread(qt_thread: cxx_qt::CxxQtThread<qobject::AuthBridge>) {
    if let Ok(mut slot) = auth_bridge_thread_slot().lock() {
        *slot = Some(qt_thread);
    }
}

pub(super) fn current_auth_bridge_thread() -> Option<cxx_qt::CxxQtThread<qobject::AuthBridge>> {
    auth_bridge_thread_slot()
        .lock()
        .ok()
        .and_then(|g| g.clone())
}

#[unsafe(no_mangle)]
pub extern "C" fn amuseic_cast_push_video_frame(
    rgba: *const u8,
    len: usize,
    width: u32,
    height: u32,
) {
    if rgba.is_null() || len == 0 {
        return;
    }
    let slice = unsafe { std::slice::from_raw_parts(rgba, len) };
    shared_cast_manager().push_video_frame(slice, width, height);
}
