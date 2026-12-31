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
use std::time::{Duration, Instant};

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

/// No counted combat damage for this long hides the app into the tray.
pub const COMBAT_IDLE_HIDE: Duration = Duration::from_secs(60);
const IDLE_POLL: Duration = Duration::from_secs(2);

/// Tracks whether the app's windows are showing, to time combat silence.
#[derive(Default)]
pub struct CombatIdle {
    /// When a meter window was last seen going from hidden to shown.
    shown_since: Option<Instant>,
}

impl CombatIdle {
    /// One poll. "shown" is whether the overlay, meter or history is on
    /// screen. Hide once no counted damage has landed for
    /// COMBAT_IDLE_HIDE, counted from the later of that damage and when
    /// the windows were last shown, so showing them again while still idle
    /// gives another full minute instead of hiding at once. Only while AION 2
    /// runs and capture works, so the Npcap notice is not hidden away.
    pub fn poll(
        &mut self,
        now: Instant,
        shown: bool,
        game_running: bool,
        capture_ok: bool,
        since_combat: Option<Duration>,
    ) -> bool {
        if !shown {
            self.shown_since = None;
            return false;
        }
        let shown_since = *self.shown_since.get_or_insert(now);
        if !game_running || !capture_ok {
            return false;
        }
        let shown_for = now.saturating_duration_since(shown_since);
        since_combat.map_or(shown_for, |idle| idle.min(shown_for)) >= COMBAT_IDLE_HIDE
    }
}

/// Compare what the app expects of the overlay (shown, or waiting in the
/// tray) with Tauri's visible and minimized state and the real Windows
/// state. Logs only when a mismatch starts and when it ends.
fn check_overlay_visibility(app: &AppHandle, mismatch: &mut bool) {
    let waiting = app.state::<TrayWatch>().waiting();
    let Some(window) = app.get_webview_window("overlay") else {
        // Not built yet: nothing to compare.
        if *mismatch {
            *mismatch = false;
            tracing::warn!(target: "overlay", "overlay visibility mismatch ended: overlay window is gone");
        }
        return;
    };
    let tauri_visible = window.is_visible();
    let tauri_minimized = window.is_minimized();
    let tauri = match (tauri_visible.as_ref().copied(), tauri_minimized.as_ref().copied()) {
        (_, Ok(true)) => "minimized",
        (Ok(true), _) => "visible",
        (Ok(false), _) => "hidden",
        (Err(_), _) => "error",
    };
    let (windows, iconic) = windows_overlay_state(&window);
    let tauri_shown = tauri_visible.as_ref().copied().unwrap_or(false)
        && !tauri_minimized.as_ref().copied().unwrap_or(false);
    let windows_shown = windows == "visible";
    let expected_shown = !waiting;
    let now_mismatch = tauri_shown != expected_shown || windows_shown != expected_shown;
    if now_mismatch == *mismatch {
        return;
    }
    *mismatch = now_mismatch;
    let expected = if waiting { "tray" } else { "shown" };
    if now_mismatch {
        tracing::warn!(
            target: "overlay",
            "overlay visibility mismatch expected={expected} tauri={tauri} windows={windows} minimized={iconic}"
        );
    } else {
        tracing::warn!(
            target: "overlay",
            "overlay visibility mismatch ended expected={expected} tauri={tauri} windows={windows} minimized={iconic}"
        );
    }
}

/// The overlay's real Windows state: visible (shown and not minimized),
/// minimized, or hidden. Also whether it is minimized.
#[cfg(windows)]
fn windows_overlay_state(window: &tauri::WebviewWindow) -> (&'static str, bool) {
    #[link(name = "user32")]
    extern "system" {
        fn IsWindowVisible(hwnd: isize) -> i32;
        fn IsIconic(hwnd: isize) -> i32;
    }
    match window.hwnd() {
        Ok(hwnd) => {
            let hwnd = hwnd.0 as isize;
            let (visible, iconic) = unsafe { (IsWindowVisible(hwnd) != 0, IsIconic(hwnd) != 0) };
            let state = if iconic {
                "minimized"
            } else if visible {
                "visible"
            } else {
                "hidden"
            };
            (state, iconic)
        }
        Err(_) => ("error", false),
    }
}

#[cfg(not(windows))]
fn windows_overlay_state(window: &tauri::WebviewWindow) -> (&'static str, bool) {
    let iconic = window.is_minimized().unwrap_or(false);
    let visible = window.is_visible().unwrap_or(false);
    (if iconic { "minimized" } else if visible { "visible" } else { "hidden" }, iconic)
}

/// Poll every two seconds and ask main (on its thread) to hide into the tray
/// after COMBAT_IDLE_HIDE without combat.
pub fn start_combat_idle_watch(app: AppHandle, state: Arc<AppState>) {
    thread::Builder::new()
        .name("aion2dps-combat-idle".into())
        .spawn(move || {
            let mut idle = CombatIdle::default();
            let mut mismatch = false;
            let start_ms = aion2dps::demo::now_ms();
            loop {
                thread::sleep(IDLE_POLL);
                let now = Instant::now();
                // Before any counted damage, count from app start, so an
                // overlay shown at launch with no combat yet hides after a minute.
                let since_ms = aion2dps::demo::now_ms() - state.last_combat_ms().unwrap_or(start_ms);
                let since_combat = Some(Duration::from_millis(since_ms.max(0) as u64));
                let shown = !app.state::<TrayWatch>().waiting()
                    && ["overlay", "meter", "history"].iter().any(|label| {
                        app.get_webview_window(label).is_some_and(|w| {
                            w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(false)
                        })
                    });
                let capture_ok = state.with_capture(|c| c.running && c.error.is_none() && !c.npcap_admin_only);
                if idle.poll(now, shown, game_process::aion2_running_cached(), capture_ok, since_combat) {
                    let _ = app.emit("combat-idle-hide", ());
                }
                check_overlay_visibility(&app, &mut mismatch);
            }
        })
        .expect("combat idle thread");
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
    fn combat_idle_hides_after_a_minute_without_combat_while_shown() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut idle = CombatIdle::default();
        // Shown at launch, no combat yet: hides one minute after launch.
        assert!(!idle.poll(t0, true, true, true, Some(s(0))));
        assert!(!idle.poll(t0 + s(59), true, true, true, Some(s(59))));
        assert!(idle.poll(t0 + s(60), true, true, true, Some(s(60))));
        // Recent combat keeps it shown.
        assert!(!idle.poll(t0 + s(70), true, true, true, Some(s(5))));
    }

    #[test]
    fn combat_idle_waits_a_full_minute_after_being_shown_again() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut idle = CombatIdle::default();
        assert!(!idle.poll(t0, true, true, true, Some(s(300))));
        assert!(idle.poll(t0 + s(60), true, true, true, Some(s(360))));
        // Hidden in the tray: nothing to do.
        assert!(!idle.poll(t0 + s(62), false, true, true, Some(s(362))));
        // Shown again by the user while still idle: stays for a minute.
        assert!(!idle.poll(t0 + s(90), true, true, true, Some(s(390))));
        assert!(!idle.poll(t0 + s(149), true, true, true, Some(s(449))));
        assert!(idle.poll(t0 + s(150), true, true, true, Some(s(450))));
    }

    #[test]
    fn combat_idle_leaves_it_alone_without_the_game_or_capture() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut idle = CombatIdle::default();
        assert!(!idle.poll(t0, true, false, true, Some(s(600))));
        assert!(!idle.poll(t0 + s(120), true, false, true, Some(s(720))));
        assert!(!idle.poll(t0 + s(122), true, true, false, Some(s(722))));
        assert!(idle.poll(t0 + s(124), true, true, true, Some(s(724))));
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
