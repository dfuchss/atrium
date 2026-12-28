# Architecture

Atrium follows a hexagonal design. A pure Rust core decides; adapters execute.

| Path | What |
|---|---|
| `crates/domain` | Pure core: service catalog, reducer `Core::handle(Input) -> Vec<Effect>`, port traits, effect runner. No Tauri, no IO. |
| `crates/protocol` | Types shared by the backend and the UI (`UiCommand`, `Snapshot`). Compiles to wasm. |
| `crates/host-tauri` | Adapter: implements the ports on Tauri multi-webview (webviews, notifications, dock badge, tray, menus, links); platform-specific code in `native/`. |
| `crates/store-fs` | Adapter: atomic JSON store (`accounts.json`) and the services folder (`<config>/services`). |
| `crates/fs-util` | File operations shared by the crates: atomic writes with a fixed mode; the poison-tolerant mutex lock. |
| `tauri-self-update` (separate repository) | Self-update from GitHub Releases as a Tauri plugin (`tauri-plugin-self-update`) with a Leptos section (`tauri-self-update-leptos`): check, verify, stage next to the app, swap after quitting. `app/src-tauri/src/updates.rs` configures it. |
| `tauri-self-install` (separate repository) | Desktop integration as a Tauri plugin (`tauri-plugin-self-install`) with a Leptos section (`tauri-self-install-leptos`): the launcher entry on Linux, the Start menu shortcut on Windows, and the app id of the process. `app/src-tauri/src/self_install.rs` configures it. |
| `crates/platform-ffi` | Adapter: the engine and OS calls Tauri has no API for. Native `alert`/`confirm`/`prompt` panels for the service pages, with platform-neutral dialog types; on macOS added to the system webview's delegate at runtime, on Linux shown from WebKitGTK's `script-dialog` signal, on Windows taken from WebView2's `ScriptDialogOpening` event and shown in a window of Atrium's UI; the webviews' audio mute and, on macOS and Linux, their microphone and camera capture state; on macOS also the other WebKit calls (service view configuration, reloads from origin, display wakes), on Windows the other WebView2 and Win32 calls. The only crate built on `unsafe` code; elsewhere it is denied, except for one environment change at start-up on Linux in `host-tauri`. |
| `app/src-tauri` | Composition root: window, actor thread, Tauri commands. |
| `app/ui` | Sidebar and settings in [Leptos](https://leptos.dev/) (CSR, built with Trunk). |
| `services/*.toml` | Built-in service definitions (see [Built-in services](Services)). |

The web engine sits behind the `WebviewHost` port, so a Chromium (CEF) backend can be added later without touching the core.
