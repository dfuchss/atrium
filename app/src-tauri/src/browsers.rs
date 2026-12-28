//! Tauri command that lists the installed browsers for links (Settings).

use protocol::BrowserChoice;

#[tauri::command]
pub(crate) fn list_browsers() -> Option<Vec<BrowserChoice>> {
    host_tauri::installed_browsers()
}
