//! Ringing: while an account rings, the dock icon bounces (the taskbar button flashes elsewhere)
//! and, if the setting is on, the window shakes every few seconds. Both stop when the window is
//! focused; leaving it again while the account still rings starts them again.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tauri::{PhysicalPosition, Runtime, Window};

use crate::logger::{Logger, spawn_logged};
use crate::native;

/// Time between shakes.
const PERIOD: Duration = Duration::from_millis(2200);
/// How often the ringing thread looks whether it should stop.
const TICK: Duration = Duration::from_millis(100);
/// Horizontal offsets, in physical pixels, of one shake.
const SHAKE: [i32; 8] = [14, -14, 11, -11, 7, -7, 3, 0];
const SHAKE_STEP: Duration = Duration::from_millis(30);

/// Starts and stops the ringing thread; each [`Attention::set`] ends the previous one.
#[derive(Clone, Default)]
pub(crate) struct Attention {
    generation: Arc<AtomicU64>,
}

impl Attention {
    pub(crate) fn set<R: Runtime>(
        &self,
        window: Window<R>,
        active: bool,
        shake: bool,
        logger: &Logger,
    ) {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        if !active {
            if let Err(error) = native::set_attention(&window, false) {
                logger.log(&format!("cannot stop attention request: {error}"));
            }
            return;
        }
        let current = Arc::clone(&self.generation);
        let thread_logger = logger.clone();
        spawn_logged("ringing", logger, move || {
            let running = || current.load(Ordering::SeqCst) == generation;
            let mut was_focused = true;
            while running() {
                let focused = window.is_focused().unwrap_or(false);
                if !focused {
                    if was_focused && let Err(error) = native::set_attention(&window, true) {
                        thread_logger.log(&format!("cannot request attention: {error}"));
                    }
                    if shake && can_shake(&window) {
                        shake_window(&window, &running);
                    }
                }
                was_focused = focused;
                let mut waited = Duration::ZERO;
                while waited < PERIOD && running() {
                    std::thread::sleep(TICK);
                    waited += TICK;
                }
            }
        });
    }
}

/// Only a normal, visible window is moved: never a minimized, maximized or full-screen one.
fn can_shake<R: Runtime>(window: &Window<R>) -> bool {
    window.is_visible().unwrap_or(false)
        && !window.is_minimized().unwrap_or(true)
        && !window.is_maximized().unwrap_or(true)
        && !window.is_fullscreen().unwrap_or(true)
}

/// Moves the window left and right around where it is, then puts it back.
fn shake_window<R: Runtime>(window: &Window<R>, running: &dyn Fn() -> bool) {
    let Ok(origin) = window.outer_position() else {
        return;
    };
    for dx in SHAKE {
        if !running() {
            break;
        }
        let _ = window.set_position(PhysicalPosition::new(origin.x + dx, origin.y));
        std::thread::sleep(SHAKE_STEP);
    }
    let _ = window.set_position(origin);
}
