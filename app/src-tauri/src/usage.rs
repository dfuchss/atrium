//! What the accounts use of the computer (Settings, Resource usage): a sample per minute for
//! the history, and the Tauri command that takes one for the UI.

use std::sync::Arc;
use std::time::Duration;

use host_tauri::UsageMonitor;
use protocol::AccountUsage;
use tauri::{App, Manager, State, Wry};

const SAMPLE_INTERVAL: Duration = Duration::from_mins(1);

/// Provides the monitor to [`get_resource_usage`] and samples in the background, except on
/// Linux, where `WebKitGTK` does not tell the process of a view.
pub(crate) fn start(app: &App) -> std::io::Result<()> {
    let monitor = Arc::new(UsageMonitor::new(app.handle().clone()));
    app.manage(monitor.clone());
    if cfg!(target_os = "linux") {
        return Ok(());
    }
    std::thread::Builder::new()
        .name("usage".into())
        .spawn(move || {
            loop {
                std::thread::sleep(SAMPLE_INTERVAL);
                // A missed sample only leaves a gap in the history.
                let _ = monitor.sample();
            }
        })?;
    Ok(())
}

/// Async, so it runs off the main thread, for which the monitor waits.
#[tauri::command(async)]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri commands receive their arguments by value"
)]
pub(crate) fn get_resource_usage(
    monitor: State<'_, Arc<UsageMonitor<Wry>>>,
) -> Result<Vec<AccountUsage>, String> {
    monitor.sample().map_err(|error| error.to_string())
}
