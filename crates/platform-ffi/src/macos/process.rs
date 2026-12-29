//! The web process of a webview and its memory. `WKWebView` has no public API for the process,
//! only the private `-[WKWebView _webProcessIdentifier]` (`WKWebViewPrivate.h`).

use std::mem::MaybeUninit;

use objc2::runtime::{NSObjectProtocol, Sel};
use objc2::{msg_send, sel};
use objc2_web_kit::WKWebView;
use tauri::webview::PlatformWebview;

/// The private method this module calls.
fn process_selector() -> Sel {
    sel!(_webProcessIdentifier)
}

/// The id of the process that runs the page of `webview`; None without one, or if this `WebKit`
/// lacks the private method. Call it through `Webview::with_webview`, which runs on the main
/// thread.
pub fn web_process_id(webview: &PlatformWebview) -> Option<u32> {
    let inner: *const WKWebView = webview.inner().cast();
    // SAFETY: `inner()` is the `WKWebView` Tauri built for this webview, alive while `webview`
    // is borrowed.
    let view = unsafe { &*inner };
    if !view.respondsToSelector(process_selector()) {
        return None;
    }
    // SAFETY: the web view implements `_webProcessIdentifier` (checked above), a read-only
    // property that takes no arguments and returns a `pid_t`; `with_webview` calls this on the
    // main thread `WKWebView` requires.
    let process: libc::pid_t = unsafe { msg_send![view, _webProcessIdentifier] };
    u32::try_from(process).ok().filter(|&process| process != 0)
}

/// The memory footprint of `process` in bytes, as Activity Monitor shows it; None if the
/// process is gone or belongs to another user.
pub fn memory_footprint(process: u32) -> Option<u64> {
    let process = libc::pid_t::try_from(process).ok()?;
    let mut usage = MaybeUninit::<libc::rusage_info_v4>::zeroed();
    // SAFETY: the buffer is a valid `rusage_info_v4`, the struct `RUSAGE_INFO_V4` asks for, for
    // the duration of the call.
    let status =
        unsafe { libc::proc_pid_rusage(process, libc::RUSAGE_INFO_V4, usage.as_mut_ptr().cast()) };
    // SAFETY: zeroed above, and every field is an integer or an array of them, so the struct is
    // initialised whether or not the call filled it.
    let usage = unsafe { usage.assume_init() };
    (status == 0).then_some(usage.ri_phys_footprint)
}

#[cfg(test)]
mod tests {
    use std::ffi::CStr;

    use objc2::ClassType;

    use super::*;

    /// `WebKit` still has the private method, returning a `pid_t` (`i`).
    #[test]
    fn webkit_has_the_private_process_method() {
        let method = WKWebView::class()
            .instance_method(process_selector())
            .expect("_webProcessIdentifier");
        assert_eq!(&*method.return_type(), c"i" as &CStr);
    }

    #[test]
    fn a_running_process_has_a_footprint() {
        assert!(memory_footprint(std::process::id()).is_some_and(|bytes| bytes > 0));
    }
}
