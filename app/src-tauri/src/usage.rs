//! What the accounts use of the computer (Settings, Resource usage): a sample per minute for
//! the history and the memory warning, and the Tauri command that takes one for the UI.

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use domain::Input;
use host_tauri::{Feed, UsageMonitor};
use protocol::{AccountUsage, AccountView, AppSettings, UiCommand};
use tauri::{App, AppHandle, Manager, State, Wry};
use tauri_plugin_dialog::{DialogExt as _, MessageDialogButtons, MessageDialogKind};
use uuid::Uuid;

use crate::snapshot_cache::SnapshotCache;

const SAMPLE_INTERVAL: Duration = Duration::from_mins(1);
const GIBIBYTE: u64 = 1 << 30;
/// "Reload" is the default button, and the warning may take the focus while the user types: a
/// Space or Enter meant for a page must not reload it.
const TYPING_GRACE: Duration = Duration::from_secs(1);

/// An account above the limit, and what to tell the user.
struct Warning {
    account: Uuid,
    text: String,
}

/// Provides the monitor to [`get_resource_usage`] and samples in the background, except on
/// Linux, where `WebKitGTK` does not tell the process of a view.
pub(crate) fn start(app: &App, cache: SnapshotCache, feed: Feed) -> std::io::Result<()> {
    let monitor = Arc::new(UsageMonitor::new(app.handle().clone()));
    app.manage(monitor.clone());
    if cfg!(target_os = "linux") {
        return Ok(());
    }
    let app = app.handle().clone();
    let (sender, warnings) = mpsc::channel();
    std::thread::Builder::new()
        .name("memory-warnings".into())
        .spawn(move || show_warnings(&app, &warnings, &feed))?;
    std::thread::Builder::new()
        .name("usage".into())
        .spawn(move || {
            loop {
                std::thread::sleep(SAMPLE_INTERVAL);
                sample_and_warn(&monitor, &cache, &sender);
            }
        })?;
    Ok(())
}

/// Takes the sample of the minute and warns about the accounts that rose above the limit.
fn sample_and_warn(monitor: &UsageMonitor<Wry>, cache: &SnapshotCache, warnings: &Sender<Warning>) {
    let snapshot = cache.get();
    // A missed sample only leaves a gap in the history.
    let above = monitor
        .sample_newly_above(warning_limit(&snapshot.settings))
        .unwrap_or_default();
    for usage in above {
        if let Some(account) = snapshot
            .accounts
            .iter()
            .find(|account| account.id == usage.account)
        {
            // Fails only after the thread showing them is gone.
            let _ = warnings.send(Warning {
                account: account.id,
                text: warning_text(account, usage.memory),
            });
        }
    }
}

/// The limit in bytes; without one, no account can exceed it.
fn warning_limit(settings: &AppSettings) -> u64 {
    settings
        .memory_warning_gb
        .filter(|&gigabytes| gigabytes > 0)
        .map_or(u64::MAX, |gigabytes| u64::from(gigabytes) * GIBIBYTE)
}

fn warning_text(account: &AccountView, memory: u64) -> String {
    let (service, label) = (&account.service_name, &account.settings.label);
    let name = if service == label {
        service.clone()
    } else {
        format!("{service} ({label})")
    };
    let tenths = memory / (GIBIBYTE / 10);
    format!(
        "{name} uses {}.{} GB of memory. Reloading the page usually frees it, but unsent text may be lost.",
        tenths / 10,
        tenths % 10
    )
}

/// Shows the `warnings` one after the other: of two dialogs opened at the same moment, Windows
/// may show only one.
fn show_warnings(app: &AppHandle, warnings: &Receiver<Warning>, feed: &Feed) {
    for Warning { account, text } in warnings {
        if wants_reload(app, &text) {
            feed(Input::Ui(UiCommand::Reload { account }));
        }
    }
}

/// Shows the warning and waits for the answer; asks again if "Reload" came too fast to be
/// meant. It has no parent window: that may be hidden, and would be blocked meanwhile.
fn wants_reload(app: &AppHandle, text: &str) -> bool {
    loop {
        let shown = Instant::now();
        let reload = app
            .dialog()
            .message(text)
            .title("High memory usage")
            .kind(MessageDialogKind::Warning)
            .buttons(MessageDialogButtons::OkCancelCustom(
                "Reload".into(),
                "Not now".into(),
            ))
            .blocking_show();
        if !reload || shown.elapsed() >= TYPING_GRACE {
            return reload;
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limit_is_in_gigabytes_or_unreachable() {
        let limit = |memory_warning_gb| {
            warning_limit(&AppSettings {
                memory_warning_gb,
                ..AppSettings::default()
            })
        };
        assert_eq!(limit(Some(2)), 2 << 30);
        assert_eq!(limit(Some(0)), u64::MAX);
        assert_eq!(limit(None), u64::MAX);
    }
}
