//! Bouncing the dock icon while an account rings: `-[NSApplication requestUserAttention:]` with
//! the critical type bounces until the app is activated or the request is cancelled. tao's
//! `request_user_attention(None)` does nothing on macOS, so the request is made and cancelled
//! here, with the id it returned kept until then.

use std::sync::{Mutex, PoisonError};

use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSRequestUserAttentionType};

/// The id of the pending request (0, which `requestUserAttention:` returns while the app is
/// active, is not kept).
static REQUEST: Mutex<Option<isize>> = Mutex::new(None);

/// Cancels the pending request, if any, and with `active` makes a new critical one: the dock
/// icon bounces until the app is activated or this is called again. While the app is active
/// macOS ignores the request. Call it on the main thread; an error off it.
pub fn set_attention(active: bool) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    let app = NSApplication::sharedApplication(mtm);
    let mut request = REQUEST.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(id) = request.take() {
        app.cancelUserAttentionRequest(id);
    }
    if active {
        let id = app.requestUserAttention(NSRequestUserAttentionType::CriticalRequest);
        if id != 0 {
            *request = Some(id);
        }
    }
    Ok(())
}
