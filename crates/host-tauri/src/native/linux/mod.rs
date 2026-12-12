//! Linux (`WebKitGTK` 4.1, GTK 3): a web data folder per account, child webviews that Tauri
//! lays out (`child_views`), and Atrium's own JavaScript dialogs (`dialogs`). Resumes from
//! suspend come from logind (`resume`). Keyboard shortcuts (`shortcuts`), the browser for links
//! (`browsers`) and the appearance (`theme`) have a module each.
//!
//! Layout: Tauri builds every child webview into a `gtk::Fixed` of its own that fills the window
//! and asks for no room, so the window can shrink below its children; wry places the webview at
//! its bounds there. A webview anywhere else could not be placed, which is logged once.
//!
//! Visibility: a window's `show` (tao: `gtk_widget_show_all`) would also show every hidden
//! view, above the sidebar (a `gtk::Fixed` draws its children in the order they were added) and
//! so above the settings dialog. So the child views do not take part in a `show_all`
//! (`no_show_all`) and [`set_visible`] shows and hides them itself, since wry shows with
//! `show_all` too.

use std::convert::Infallible;
use std::sync::Once;
use std::time::Duration;

use domain::ports::PortResult;
use domain::{Bounds, DockBadge};
use gtk::prelude::*;
use tauri::webview::NewWindowFeatures;
use tauri::{
    AppHandle, LogicalSize, Manager, Runtime, Webview, WebviewBuilder, WebviewWindowBuilder, Window,
};
use webkit2gtk::{WebProcessTerminationReason, WebViewExt};

use super::child_views::add_child_at;
use super::with_platform_webview;
use crate::labels::view_account;
use crate::{Feed, Input, Logger, port_err};

mod browsers;
mod dialogs;
mod resume;
mod shortcuts;
mod theme;

pub(crate) use crate::window_shortcuts::Shortcuts;
pub(crate) use browsers::{installed_browsers, open_url_with};
pub(crate) use dialogs::{attach_dialogs, install_dialogs};
pub(crate) use resume::observe_resume;
pub(crate) use shortcuts::install_shortcuts;
pub(crate) use theme::clean_launch_environment;

/// How long a D-Bus method call may take; a desktop without the service answers at once, a
/// hanging one must not keep the caller waiting.
const BUS_TIMEOUT: Duration = Duration::from_secs(1);

/// A session bus connection whose method calls time out: a stuck bus must not freeze the caller.
fn session_connection() -> zbus::Result<zbus::blocking::Connection> {
    zbus::blocking::connection::Builder::session()?
        .method_timeout(BUS_TIMEOUT)
        .build()
}

/// Freedesktop sound theme name of an instant message.
pub(crate) const NOTIFICATION_SOUND: &str = "message-new-instant";

/// Sets the program name of `GLib` to `identifier` before GTK starts. GTK takes the window's
/// Wayland app id and the instance of its X11 `WM_CLASS` from it, which the desktop matches to
/// the entry `<identifier>.desktop` or to an entry with `StartupWMClass=<identifier>`.
pub(crate) fn set_app_id(identifier: &str) {
    gtk::glib::set_prgname(Some(identifier));
}

/// Tells the running KDE programs (Plasma's app menu, `KWin`) that icons were added or removed:
/// they read the icon folders once and do not see a size folder created later. Elsewhere nobody
/// listens; GTK notices new icons by itself.
pub(crate) fn announce_new_icons() -> std::io::Result<()> {
    emit_icon_changed().map_err(std::io::Error::other)
}

fn emit_icon_changed() -> zbus::Result<()> {
    let connection = session_connection()?;
    connection.emit_signal(
        None::<zbus::names::BusName<'_>>,
        "/KIconLoader",
        "org.kde.KIconLoader",
        "iconChanged",
        // The icon group; every group reloads.
        &0_i32,
    )
}

/// The platform part of the user agent presets, as `WebKitGTK` reports it: X11 and the
/// processor architecture.
pub(crate) fn user_agent_platform() -> String {
    format!("X11; Linux {}", std::env::consts::ARCH)
}

/// New accounts follow their service's user agent preset: the engine is `WebKitGTK`.
pub(crate) const NEW_ACCOUNT_USER_AGENT: Option<&str> = None;

/// The engine tells when a webview captures (see `observe_capture`).
pub(crate) const PAGE_CAPTURE_DETECTION: bool = false;

/// The app icon in colour: panels are light or dark and do not tint tray icons.
pub(crate) const TRAY_ICON: &[u8] = include_bytes!("../../../assets/tray-icon-color.png");
pub(crate) const TRAY_ICON_IS_TEMPLATE: bool = false;
/// An `AppIndicator` keeps the first menu it is given; only its items can change.
pub(crate) const TRAY_MENU_REPLACEABLE: bool = false;
/// No app menu: a GTK menu bar would push the views down. Settings and Quit are in the tray.
pub(crate) const USES_APP_MENU: bool = false;
/// A popup (a related view of its opener) runs its opener's user scripts, not its own.
pub(crate) const POPUPS_RUN_OPENER_SCRIPTS: bool = true;

/// Adds `builder` as a child webview of `window` at `bounds`, left out of the window's
/// `show_all` (see the module documentation).
pub(crate) fn add_child<R: Runtime>(
    window: &Window<R>,
    builder: WebviewBuilder<R>,
    bounds: Bounds,
) -> tauri::Result<Webview<R>> {
    let webview = add_child_at(window, builder, bounds)?;
    let (app, label) = (window.app_handle().clone(), webview.label().to_string());
    webview.with_webview(move |platform| {
        let widget = platform.inner().upcast::<gtk::Widget>();
        widget.set_no_show_all(true);
        if let Some(parent) = unplaceable_in(&widget) {
            report_unplaceable(&app, &label, &parent);
        }
    })?;
    Ok(webview)
}

/// What `widget` is in, unless it is the `gtk::Fixed` where wry places it at its bounds.
fn unplaceable_in(widget: &gtk::Widget) -> Option<String> {
    match widget.parent() {
        Some(parent) if parent.is::<gtk::Fixed>() => None,
        Some(parent) => Some(parent.type_().name().to_string()),
        None => Some("no container".to_string()),
    }
}

/// Logs, once per run, that the child webview `label` is in `parent` and cannot be placed.
fn report_unplaceable<R: Runtime>(app: &AppHandle<R>, label: &str, parent: &str) {
    static REPORTED: Once = Once::new();
    REPORTED.call_once(|| {
        Logger::new(app).log(&format!(
            "[{label}] child webview is in {parent}, not in a gtk::Fixed: it cannot be placed"
        ));
    });
}

/// Whether a terminated web process is worth a reload: not when Atrium ended it itself.
fn reload_after(reason: WebProcessTerminationReason) -> bool {
    !matches!(reason, WebProcessTerminationReason::TerminatedByApi)
}

/// Nothing to register for the whole app: [`observe_web_process_termination`] watches each
/// service view.
pub(crate) fn register_crash_hook<R: Runtime>(
    builder: tauri::Builder<R>,
    _feed: &Feed,
) -> tauri::Builder<R> {
    builder
}

/// Has the core reload the service view `webview` when its web process crashes or is killed
/// for its memory (`WebKitGTK` leaves the view blank otherwise). A process Atrium ended itself
/// is left alone.
pub(crate) fn observe_web_process_termination<R: Runtime>(
    webview: &Webview<R>,
    feed: &Feed,
    logger: &Logger,
) {
    let label = webview.label().to_string();
    let (feed, signal_logger) = (feed.clone(), logger.clone());
    with_platform_webview(
        webview,
        logger,
        "cannot watch the web process",
        |platform| {
            platform
                .inner()
                .connect_web_process_terminated(move |_, reason| {
                    let Some(account) = view_account(&label).filter(|_| reload_after(reason))
                    else {
                        return;
                    };
                    signal_logger.log(&format!("[{account}] web process ended: {reason:?}"));
                    feed(Input::WebProcessTerminated { account });
                });
            Ok::<(), Infallible>(())
        },
    );
}

/// Adds a service view to `window` (called on the main thread).
pub(crate) fn build_service_view<R: Runtime>(
    window: &Window<R>,
    builder: WebviewBuilder<R>,
    _store_id: [u8; 16],
    bounds: Bounds,
) -> PortResult<Webview<R>> {
    add_child(window, builder, bounds).map_err(port_err)
}

/// Stacking of a new service view matters on macOS only (see there).
#[expect(
    clippy::unnecessary_wraps,
    reason = "same signature as on macOS, where placing the view can fail"
)]
pub(crate) fn stack_new_view<R: Runtime>(_webview: &Webview<R>, _visible: bool) -> PortResult {
    Ok(())
}

/// Shows or hides the child webview `webview` on the widget itself: it is `no_show_all`, which
/// Tauri's `show` (wry: `gtk_widget_show_all`) leaves alone.
pub(crate) fn set_visible<R: Runtime>(webview: &Webview<R>, visible: bool) -> PortResult {
    webview
        .with_webview(move |platform| show_or_hide(&platform.inner(), visible))
        .map_err(port_err)
}

/// Shows or hides `widget`. GTK keeps the size a hidden widget had, so a shown one is laid out
/// anew: it takes the bounds it was given while hidden (as wry does when it shows a webview).
fn show_or_hide(widget: &impl IsA<gtk::Widget>, visible: bool) {
    widget.set_visible(visible);
    if visible {
        widget.queue_resize();
    }
}

/// Reloads `webview` bypassing the cache: every resource is revalidated with the server.
pub(crate) fn force_reload<R: Runtime>(webview: &Webview<R>, _logger: &Logger) -> PortResult {
    webview
        .with_webview(|platform| platform.inner().reload_bypass_cache())
        .map_err(port_err)
}

/// Mutes or unmutes the audio of `webview`'s pages, keeping media capture as it is.
pub(crate) fn set_audio_muted<R: Runtime>(webview: &Webview<R>, muted: bool, logger: &Logger) {
    with_platform_webview(webview, logger, "cannot mute audio", move |platform| {
        platform_ffi::set_audio_muted(&platform.inner(), muted);
        Ok::<(), Infallible>(())
    });
}

/// Calls `on_change` each time `webview`'s page starts or stops capturing the microphone or
/// camera (see `platform_ffi::observe_capture`).
pub(crate) fn observe_capture<R: Runtime>(
    webview: &Webview<R>,
    on_change: super::OnCapture,
    logger: &Logger,
) {
    with_platform_webview(webview, logger, "cannot observe capture", move |platform| {
        platform_ffi::observe_capture(&platform.inner(), on_change);
        Ok::<(), Infallible>(())
    });
}

/// Calls `decide` once with the size the page asked for `window` (`window.open` features), or
/// `None` if it asked for none, as soon as `WebKitGTK` tells it: when the window is ready to
/// show, before its page loads. wry's new-window request carries no size on Linux. On the main
/// thread (as inside wry's new-window callback) the handler is in place before this returns.
///
/// `WebKitGTK` sets a new window's geometry to the window's own size unless the page asked for
/// one, so `window` must be sized to something a page is unlikely to ask for: see
/// [`UNDECIDED_WINDOW_SIZE`].
pub(crate) fn on_requested_size<R: Runtime>(
    window: &tauri::WebviewWindow<R>,
    decide: impl FnOnce(Option<LogicalSize<f64>>) + Send + 'static,
) -> tauri::Result<()> {
    window.with_webview(move |platform| {
        let decide = std::cell::Cell::new(Some(decide));
        platform.inner().connect_ready_to_show(move |view| {
            if let Some(decide) = decide.take() {
                decide(requested_size(view));
            }
        });
    })
}

/// Size of a window whose requested size is not known yet: `WebKit`'s smallest window, so only
/// a page asking for at most that size is taken for one that asked for none.
pub(crate) const UNDECIDED_WINDOW_SIZE: (f64, f64) = (100.0, 100.0);

/// The window size `view`'s page asked for: its geometry, unless that is just the size of the
/// window it is in.
fn requested_size(view: &webkit2gtk::WebView) -> Option<LogicalSize<f64>> {
    use webkit2gtk::WindowPropertiesExt;

    let geometry = view.window_properties()?.geometry();
    let requested = (geometry.width(), geometry.height());
    let own = view
        .toplevel()
        .and_then(|toplevel| toplevel.downcast::<gtk::Window>().ok())
        .map(|window| window.size());
    (own != Some(requested))
        .then(|| LogicalSize::new(f64::from(requested.0), f64::from(requested.1)))
}

/// Nothing to prepare: `WebKitGTK`'s `javascript-can-open-windows-automatically` is off by
/// default and wry leaves it, so pages open windows only from a user gesture.
pub(crate) fn prepare_popup<'a, R: Runtime, M: Manager<R>>(
    builder: WebviewWindowBuilder<'a, R, M>,
    _features: &NewWindowFeatures,
) -> WebviewWindowBuilder<'a, R, M> {
    builder
}

/// Shows the unread count on the launcher icon (Unity launcher API), or clears it; a dot
/// badge shows nothing.
pub(crate) fn set_badge<R: Runtime>(window: &Window<R>, badge: DockBadge) -> tauri::Result<()> {
    match badge {
        DockBadge::Count(count) if count > 0 => window.set_badge_count(Some(i64::from(count))),
        DockBadge::Dot | DockBadge::None | DockBadge::Count(_) => window.set_badge_count(None),
    }
}

/// Shows a modal warning with an OK button on the main thread (`gtk::MessageDialog`).
pub(crate) fn show_warning<R: Runtime>(
    app: &AppHandle<R>,
    title: &str,
    text: &str,
) -> tauri::Result<()> {
    let (title, text) = (title.to_string(), text.to_string());
    app.run_on_main_thread(move || {
        let dialog = gtk::MessageDialog::new(
            None::<&gtk::Window>,
            gtk::DialogFlags::MODAL,
            gtk::MessageType::Warning,
            gtk::ButtonsType::Ok,
            &title,
        );
        dialog.set_title("Atrium");
        dialog.set_secondary_text(Some(&text));
        dialog.run();
        dialog.close();
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_process_atrium_did_not_end_is_reloaded() {
        assert!(reload_after(WebProcessTerminationReason::Crashed));
        assert!(reload_after(
            WebProcessTerminationReason::ExceededMemoryLimit
        ));
        assert!(!reload_after(WebProcessTerminationReason::TerminatedByApi));
    }
}
