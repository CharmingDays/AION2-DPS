//! System tray wait mode and AION 2 process watcher.
//!
//! When "Minimize to tray when overlay is closed" is on, closing the overlay
//! hides the windows and keeps the process alive in the tray. When "Open
//! automatically when Aion 2 is detected" is on, a lightweight poll of process
//! names (no game interaction) shows the overlay again only on the transition
//! from not-running to running. When the game goes from running to
//! not-running, the overlay (and meter/history) is hidden into the tray the
//! same way, unless it is already waiting there; the process keeps running.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use aion2dps::game_process;
use aion2dps::state::AppState;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager};

const TRAY_ID: &str = "aion2dps-tray";
const POLL: Duration = Duration::from_secs(2);

/// Shared flags for tray wait mode.
#[derive(Default)]
pub struct TrayWatch {
    /// True after the user closed the overlay into the tray; cleared when shown.
    waiting: AtomicBool,
}

impl TrayWatch {
    pub fn waiting(&self) -> bool {
        self.waiting.load(Ordering::Relaxed)
    }

    pub fn set_waiting(&self, on: bool) {
        self.waiting.store(on, Ordering::Relaxed);
    }
}

/// Why the app last decided to quit, for the "exited" line logged on tauri::RunEvent::Exit.
static EXIT_REASON: std::sync::Mutex<Option<&'static str>> = std::sync::Mutex::new(None);

/// Remember why the app is about to quit. Call right before an exit.
pub fn set_exit_reason(reason: &'static str) {
    *EXIT_REASON.lock().unwrap_or_else(|e| e.into_inner()) = Some(reason);
}

/// The reason set by a caller before quitting, if any.
pub fn exit_reason() -> Option<&'static str> {
    *EXIT_REASON.lock().unwrap_or_else(|e| e.into_inner())
}

/// Hide the overlay (and meter/history if open) and keep a tray icon with Quit.
/// Logs why the overlay went into the tray.
pub fn hide_to_tray(app: &AppHandle, reason: &str) -> tauri::Result<()> {
    let tray = app.state::<TrayWatch>();
    tray.set_waiting(true);
    ensure_tray(app)?;
    for label in ["overlay", "meter", "history"] {
        if let Some(window) = app.get_webview_window(label) {
            let _ = window.hide();
        }
    }
    tracing::info!(target: "overlay", "hid into the tray: {reason}");
    Ok(())
}

// The overlay is shown again by main's `reveal_overlay` (tray menu, click,
// game start, boss).

/// Show without taking focus from the game (also restores a minimized window).
#[cfg(windows)]
pub fn show_no_activate(window: &tauri::WebviewWindow) -> bool {
    #[link(name = "user32")]
    extern "system" {
        fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
    }
    const SW_SHOWNOACTIVATE: i32 = 4;
    match window.hwnd() {
        Ok(hwnd) => {
            // Restores a minimized window too, and leaves focus on the game.
            unsafe { ShowWindow(hwnd.0 as isize, SW_SHOWNOACTIVATE) };
            true
        }
        Err(_) => false,
    }
}

#[cfg(not(windows))]
pub fn show_no_activate(_window: &tauri::WebviewWindow) -> bool {
    false
}

fn ensure_tray(app: &AppHandle) -> tauri::Result<()> {
    if app.tray_by_id(TRAY_ID).is_some() {
        return Ok(());
    }
    let show = MenuItem::with_id(app, "show", "Show overlay", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show, &quit])?;

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip("AION2 DPS")
        .on_menu_event(|app, event| match event.id.as_ref() {
            "show" => {
                // build_overlay is wired from main via a custom event.
                let _ = app.emit("tray-show", ());
            }
            "quit" => {
                set_exit_reason("Quit chosen on the tray icon");
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let _ = tray.app_handle().emit("tray-show", ());
            }
        });

    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}

/// What the game watcher does on one poll.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchAction {
    None,
    /// Game started while waiting in the tray: show the overlay.
    Open,
    /// Game exited while the overlay was shown: hide into the tray.
    Hide,
}

/// Open only on not-running → running while waiting and auto-open is on;
/// hide only on running → not-running while not already waiting in the tray.
fn watch_action(was_running: bool, running: bool, waiting: bool, open_when_aion2: bool) -> WatchAction {
    if open_when_aion2 && waiting && !was_running && running {
        WatchAction::Open
    } else if was_running && !running && !waiting {
        WatchAction::Hide
    } else {
        WatchAction::None
    }
}

/// Poll process names. Opens the overlay only on not-running → running while
/// waiting; hides it into the tray on running → not-running.
pub fn start_watcher(app: AppHandle, state: Arc<AppState>) {
    thread::Builder::new()
        .name("aion2dps-game-watch".into())
        .spawn(move || {
            let mut was_running = game_process::aion2_running();
            loop {
                thread::sleep(POLL);
                let running = game_process::aion2_running();
                let waiting = app.state::<TrayWatch>().waiting();
                match watch_action(was_running, running, waiting, state.open_when_aion2()) {
                    WatchAction::Open => {
                        let _ = app.emit("tray-show", ());
                    }
                    // Window and tray work happens on the main thread in main's listener.
                    WatchAction::Hide => {
                        let _ = app.emit("game-exit-hide", ());
                    }
                    WatchAction::None => {}
                }
                was_running = running;
            }
        })
        .expect("game watch thread");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_only_on_game_start_while_waiting() {
        assert_eq!(watch_action(false, true, true, true), WatchAction::Open);
        assert_eq!(watch_action(false, true, true, false), WatchAction::None);
        assert_eq!(watch_action(false, true, false, true), WatchAction::None);
        assert_eq!(watch_action(true, true, true, true), WatchAction::None);
    }

    #[test]
    fn hides_only_on_game_exit_when_not_already_in_the_tray() {
        assert_eq!(watch_action(true, false, false, true), WatchAction::Hide);
        assert_eq!(watch_action(true, false, false, false), WatchAction::Hide);
        assert_eq!(watch_action(true, false, true, true), WatchAction::None);
        // Game never running, or still running: nothing.
        assert_eq!(watch_action(false, false, false, true), WatchAction::None);
        assert_eq!(watch_action(true, true, false, true), WatchAction::None);
    }
}
