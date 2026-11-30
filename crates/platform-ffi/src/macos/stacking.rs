//! Stacking of service views for drag and drop. All service views of the main window sit at the
//! same bounds, and only the active one is visible. `AppKit` hands a drag to the topmost subview
//! at the point even when it is hidden, so a file dropped on the shown view would go to a
//! hidden one above it. The shown view is therefore brought to the front ([`bring_to_front`]) and
//! a view that is created or kept hidden is sent to the back ([`send_to_back`]). Both sort
//! (`sortSubviewsUsingFunction:context:`) instead of removing and re-adding the view, so the
//! `WKWebView` never leaves the window.

use std::ffi::c_void;
use std::ptr::{self, NonNull};

use objc2::rc::Retained;
use objc2_app_kit::NSView;
use objc2_foundation::NSComparisonResult;
use objc2_web_kit::WKWebView;
use tauri::webview::PlatformWebview;

/// The `NSView` of `webview`.
fn view_of(webview: &PlatformWebview) -> &NSView {
    let inner: *const WKWebView = webview.inner().cast();
    // SAFETY: `inner()` is the `WKWebView` Tauri built for this webview, alive while `webview`
    // is borrowed.
    unsafe { &*inner }
}

/// What the comparator needs: the view to move to one end and the order of all the others
/// before the sort, which it keeps.
struct StackOrder {
    target: *const NSView,
    to_front: bool,
    original: Vec<*const NSView>,
}

impl StackOrder {
    /// Sort key: the target is last (front) or first (back), the others keep their position.
    fn rank(&self, view: *const NSView) -> usize {
        if view == self.target {
            if self.to_front { usize::MAX } else { 0 }
        } else {
            let position = self.original.iter().position(|v| *v == view).unwrap_or(0);
            position + 1
        }
    }
}

unsafe extern "C-unwind" fn compare_stack(
    a: NonNull<NSView>,
    b: NonNull<NSView>,
    context: *mut c_void,
) -> NSComparisonResult {
    // SAFETY: `context` is the `StackOrder` that `move_view` keeps alive during the sort.
    let order = unsafe { &*context.cast::<StackOrder>() };
    match order.rank(a.as_ptr()).cmp(&order.rank(b.as_ptr())) {
        std::cmp::Ordering::Less => NSComparisonResult::Ascending,
        std::cmp::Ordering::Equal => NSComparisonResult::Same,
        std::cmp::Ordering::Greater => NSComparisonResult::Descending,
    }
}

/// Makes the view of `webview` the topmost subview of its superview, keeping the order of the
/// others, without taking it out of the window (`sortSubviewsUsingFunction:context:` only
/// reorders). `AppKit` picks the drag destination among the views at a point from the top, so
/// the shown one has to be on top of its hidden siblings. Call it through
/// `Webview::with_webview`, which runs on the main thread.
pub fn bring_to_front(webview: &PlatformWebview) {
    move_view(webview, true);
}

/// Makes the view of `webview` the bottom subview of its superview, keeping the order of the
/// others, so that a hidden view never sits above the shown one. Like [`bring_to_front`] it only
/// reorders. Call it through `Webview::with_webview`.
pub fn send_to_back(webview: &PlatformWebview) {
    move_view(webview, false);
}

fn move_view(webview: &PlatformWebview, to_front: bool) {
    let view = view_of(webview);
    // SAFETY: a plain getter on a live view, on the main thread.
    let Some(superview) = (unsafe { view.superview() }) else {
        return;
    };
    let original = superview
        .subviews()
        .iter()
        .map(|v| Retained::as_ptr(&v))
        .collect();
    let mut order = StackOrder {
        target: ptr::from_ref(view),
        to_front,
        original,
    };
    // SAFETY: `compare_stack` only reads the `StackOrder` behind the context, which outlives
    // the call; on the main thread.
    unsafe {
        superview
            .sortSubviewsUsingFunction_context(compare_stack, ptr::from_mut(&mut order).cast());
    }
}
