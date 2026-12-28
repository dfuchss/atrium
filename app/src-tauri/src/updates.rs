//! Wires the self-update plugin into the app: its identity, state folder, host log and quit.
//! The plugin also hands over to the swap helper when the app exits.

use std::path::{Path, PathBuf};

use protocol::UI_WEBVIEW;
use tauri::App;
use tauri_plugin_self_update::{AppIdentity, Builder, GitHubRepo, LogSink};

/// The identifier of the regular Atrium, as in `tauri.conf.json`; development builds may have
/// another one.
pub(crate) const BUNDLE_IDENTIFIER: &str = "org.fuchss.atrium";

/// How the app is told apart by the updater: also needed before the app starts, by the swap
/// helper (see `main`).
pub(crate) fn identity() -> AppIdentity {
    AppIdentity::new("Atrium", "atrium").bundle_identifier(BUNDLE_IDENTIFIER)
}

/// Registers the updater (state in `data_dir`) and starts it. `dev_release_dir` replaces
/// GitHub with a local release folder and lets the debug build update itself, so the whole
/// update can be tried by hand. The library ignores it in release builds unless its feature
/// `dev-release-dir` is on.
pub(crate) fn register(
    app: &App,
    data_dir: &Path,
    log: LogSink,
    dev_release_dir: Option<PathBuf>,
) -> tauri::Result<()> {
    let plugin = Builder::new(identity(), GitHubRepo::new("dfuchss", "atrium"))
        .data_dir(data_dir.to_path_buf())
        .dev_release_dir(dev_release_dir)
        .log(log)
        .on_quit(host_tauri::graceful_quit)
        .emit_to(UI_WEBVIEW)
        .build();
    app.handle().plugin(plugin)
}
