//! Wires the self-install plugin into the app: what Atrium's menu entry says and the host log.
//! Atrium opens no links or files, so it declares none.

use tauri::App;
use tauri_plugin_self_install::{Builder, LogSink};

use crate::updates::BUNDLE_IDENTIFIER;

const COMMENT: &str = "All your messengers in one calm place";
const CATEGORIES: [&str; 3] = ["Network", "InstantMessaging", "Chat"];

/// Registers the installer. It writes nothing until the user asks for it in the settings.
pub(crate) fn register(app: &App, log: LogSink) -> tauri::Result<()> {
    let plugin = Builder::new()
        .name(menu_name(&app.config().identifier))
        .comment(COMMENT)
        .categories(CATEGORIES)
        .icon(include_bytes!("../icons/32x32.png"))
        .icon(include_bytes!("../icons/64x64.png"))
        .icon(include_bytes!("../icons/128x128.png"))
        .icon(include_bytes!("../icons/128x128@2x.png"))
        .log(log)
        .build();
    app.handle().plugin(plugin)
}

/// The name in the menu, which on Windows is also the file name of the shortcut: a build with
/// another identifier must not replace the shortcut of the regular Atrium.
fn menu_name(identifier: &str) -> String {
    if identifier == BUNDLE_IDENTIFIER {
        "Atrium".into()
    } else {
        format!("Atrium ({identifier})")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_regular_atrium_uses_the_plain_name() {
        assert_eq!(menu_name("org.fuchss.atrium"), "Atrium");
        assert_eq!(
            menu_name("org.fuchss.atrium.dev"),
            "Atrium (org.fuchss.atrium.dev)"
        );
    }

    /// An `AppImage` manager installs the entry inside the `AppImage`, the settings the
    /// library's: both must describe Atrium alike.
    #[test]
    fn the_entry_in_the_appimage_says_the_same() {
        let bundled = include_str!("../linux/atrium.desktop");
        for line in [
            format!("Name={}", menu_name(BUNDLE_IDENTIFIER)),
            format!("Comment={COMMENT}"),
            format!("StartupWMClass={BUNDLE_IDENTIFIER}"),
            format!("Categories={};", CATEGORIES.join(";")),
        ] {
            assert!(bundled.lines().any(|found| found == line), "{line}");
        }
    }
}
