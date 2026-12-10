//! Whether a webview's page plays sound (media elements or Web Audio), e.g. a call ringing:
//! `WKWebView` has no public API for it, only the private `_isPlayingAudio`
//! (`WKWebViewPrivate.h`, Safari's tab audio indicator), which `WebKit` announces with
//! key-value observing notifications. Observed like `capture`: the observer lives as long as
//! the web view (an associated object) and is never removed, which holds because `WKWebView`
//! notifies the key automatically (see the test).

use std::ffi::c_void;
use std::ptr;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, ffi, msg_send, sel};
use objc2_foundation::{
    NSKeyValueObservingOptions, NSObjectNSKeyValueObserverRegistration, NSString,
};
use objc2_web_kit::WKWebView;
use tauri::webview::PlatformWebview;

/// The observed key, the name of the private property.
const PLAYING_AUDIO_KEY: &str = "_isPlayingAudio";

/// Key of the observer's association with its web view; only its address matters.
static OBSERVER_KEY: u8 = 0;

/// The private getter this module calls.
fn playing_audio_selector() -> Sel {
    sel!(_isPlayingAudio)
}

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements, and the class does not implement
    // `dealloc`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "AtriumPlayingAudioObserver"]
    #[ivars = Box<dyn Fn(bool)>]
    struct PlayingAudioObserver;

    impl PlayingAudioObserver {
        // SAFETY: the signature of `-[NSObject observeValueForKeyPath:ofObject:change:context:]`.
        #[unsafe(method(observeValueForKeyPath:ofObject:change:context:))]
        fn observe_value(
            &self,
            _key_path: Option<&NSString>,
            object: Option<&AnyObject>,
            _change: Option<&AnyObject>,
            _context: *mut c_void,
        ) {
            if let Some(view) = object.and_then(AnyObject::downcast_ref::<WKWebView>) {
                (self.ivars())(playing_audio(view));
            }
        }
    }
);

impl PlayingAudioObserver {
    fn new(mtm: MainThreadMarker, on_change: Box<dyn Fn(bool)>) -> Retained<Self> {
        let this = mtm.alloc::<Self>().set_ivars(on_change);
        // SAFETY: `init` of `NSObject` on an allocated, ivar-initialized instance.
        unsafe { msg_send![super(this), init] }
    }
}

/// True while the page plays sound.
fn playing_audio(view: &WKWebView) -> bool {
    // SAFETY: the web view implements `_isPlayingAudio` (checked before observing), a read-only
    // property without arguments returning a BOOL; called on the main thread, where the
    // observer and `observe_playing_audio` run.
    let playing: Bool = unsafe { msg_send![view, _isPlayingAudio] };
    playing.as_bool()
}

/// Calls `on_change` on the main thread with whether `webview`'s page plays sound, on each
/// change, repeats possible, for as long as the web view lives. Call it once per web view,
/// through `Webview::with_webview`, which runs on the main thread. An error, and nothing
/// observed, off the main thread or if this `WebKit` lacks the private property.
pub fn observe_playing_audio(
    webview: &PlatformWebview,
    on_change: impl Fn(bool) + 'static,
) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    let inner: *const WKWebView = webview.inner().cast();
    // SAFETY: `inner()` is the `WKWebView` Tauri built for this webview, alive while `webview`
    // is borrowed.
    let view = unsafe { &*inner };
    if !view.respondsToSelector(playing_audio_selector()) {
        return Err(format!("WebKit lacks -[WKWebView {PLAYING_AUDIO_KEY}]"));
    }
    let observer = PlayingAudioObserver::new(mtm, Box::new(on_change));
    // SAFETY: `observer` implements `observeValueForKeyPath:ofObject:change:context:` and lives
    // as long as the web view (associated below); the key path is a valid string and the
    // context may be null.
    unsafe {
        view.addObserver_forKeyPath_options_context(
            &observer,
            &NSString::from_str(PLAYING_AUDIO_KEY),
            NSKeyValueObservingOptions::empty(),
            ptr::null_mut(),
        );
    }
    // SAFETY: the web view is alive (see above); the association retains the observer, so it
    // lives as long as the web view, and the static key is unique to this module.
    unsafe {
        ffi::objc_setAssociatedObject(
            ptr::from_ref(view).cast_mut().cast(),
            ptr::from_ref(&OBSERVER_KEY).cast(),
            Retained::as_ptr(&observer).cast_mut().cast(),
            ffi::OBJC_ASSOCIATION_RETAIN,
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::ffi::CStr;

    use objc2::ClassType;

    use super::*;

    /// `WebKit` still has the private getter, returning a BOOL.
    #[test]
    fn webkit_has_the_playing_audio_property() {
        let method = WKWebView::class()
            .instance_method(playing_audio_selector())
            .expect("-[WKWebView _isPlayingAudio]");
        let encoding = method.return_type();
        let encoding: &CStr = &encoding;
        assert!(matches!(encoding.to_bytes(), b"B" | b"c"), "{encoding:?}");
    }

    /// The relaxed unregistration this module relies on holds only for a key `WebKit`
    /// notifies automatically.
    #[test]
    fn webkit_notifies_the_playing_audio_key_automatically() {
        // SAFETY: a class method taking any key string, returning a BOOL.
        let automatic: bool = unsafe {
            msg_send![
                WKWebView::class(),
                automaticallyNotifiesObserversForKey: &*NSString::from_str(PLAYING_AUDIO_KEY)
            ]
        };
        assert!(automatic);
    }
}
