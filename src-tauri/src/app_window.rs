use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, Once, OnceLock},
    time::{Duration, Instant},
};

use serde::Deserialize;
use tauri::{
    AppHandle, Emitter, Listener, LogicalPosition, Manager, PhysicalPosition, WebviewWindow,
};

use crate::settings::InnerWindowSize;

/// The UI scale every window renders at (1.0 = classic size), from settings.
pub fn ui_scale() -> f64 {
    let pct = crate::settings::Settings::current()
        .player
        .ui_scale_pct
        .unwrap_or(100)
        .clamp(100, 300);
    pct as f64 / 100.0
}

/// Spotiamp+'s own windows that a modern skin's frame goes round.
const FRAMED: [&str; 8] = ["library", "lyrics", "visualizer", "art", "stats", "museum", "whatsnew", "soloist"];

pub fn build_frameless_window(
    app: &AppHandle,
    label: &str,
    title: &str,
    route: &str,
    inner_size: InnerWindowSize,
) -> Result<WebviewWindow, tauri::Error> {
    // Read settings up front: a guard kept alive across `.build()` (which waits
    // for the main thread to create the window) deadlocks against a main thread
    // that wants to save something meanwhile, like a window's new position.
    let always_on_top = crate::settings::Settings::current().player.always_on_top;
    // Sizes are stored at 1x; every window opens at the UI scale straight away,
    // and the page learns the same number before its first paint, so nothing
    // flashes at 1x first (the whole page is CSS-zoomed, see global.css).
    let scale = ui_scale();
    crate::portable::webview(tauri::WebviewWindowBuilder::new(app, label, tauri::WebviewUrl::App(route.into())))
        .title(title)
        .inner_size(
            inner_size.width as f64 * scale,
            inner_size.height as f64 * scale,
        )
        .initialization_script(format!(
            "window.__SPOTIAMP_UI_SCALE__ = {scale}; window.__SPOTIAMP_EMBEDDED__ = {};",
            crate::modern_window::embedded(label)
        ))
        .decorations(false)
        .shadow(false)
        .closable(false)
        .maximizable(false)
        // Keep windows minimizable: a frameless, NON-minimizable window that
        // Windows minimizes anyway (Show Desktop / Win+D / a taskbar toggle)
        // gets stranded at (-32000,-32000) and can't be brought back by clicking
        // the taskbar. Minimizable windows minimize to the taskbar and restore
        // normally (the owned sub-windows follow the player).
        .minimizable(true)
        .resizable(false)
        .disable_drag_drop_handler()
        .accept_first_mouse(true)
        // In a modern skin's frame (src/lib/modern-look.js), what the frame
        // doesn't cover (rounded corners) shows what's behind; the classic
        // look's pages are opaque, so nothing changes there.
        .transparent(FRAMED.contains(&label))
        // Applied here so every window — including ones opened later — comes up
        // matching the user's always-on-top choice.
        .always_on_top(always_on_top)
        .build()
        .inspect(|window| {
            #[cfg(target_os = "windows")]
            {
                watch_for_renderer_crash(window);
                ignore_text_size(window);
            }
        })
}

/// Windows' "Text size" setting (Accessibility) makes WebView2 draw a page
/// bigger on top of the screen's scale, but the windows are sized for the
/// screen's scale alone: the page was cut off on the right and at the bottom
/// (#13, at 100 % scaling with bigger text). They draw at the screen's scale
/// only, like Winamp's (Ctrl+D is how Spotiamp+ gets bigger), and take a new
/// screen's scale when moved onto one.
#[cfg(target_os = "windows")]
pub(crate) fn ignore_text_size(window: &WebviewWindow) {
    fn apply(window: &WebviewWindow, scale: f64) {
        use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller3;
        use windows::core::Interface;
        let _ = window.with_webview(move |webview| unsafe {
            if let Ok(controller) = webview.controller().cast::<ICoreWebView2Controller3>() {
                let _ = controller.SetShouldDetectMonitorScaleChanges(false);
                let _ = controller.SetRasterizationScale(scale);
            }
        });
    }
    apply(window, window.scale_factor().unwrap_or(1.0));
    let this = window.clone();
    window.on_window_event(move |event| {
        if let tauri::WindowEvent::ScaleFactorChanged { scale_factor, .. } = event {
            apply(&this, *scale_factor);
        }
    });
}

/// Forget every site's cookies, Spotify's sign-in among them. All the
/// windows share one WebView2 profile; the app's own pages keep nothing in
/// cookies (their state is in localStorage, which stays).
#[cfg(target_os = "windows")]
pub(crate) fn delete_cookies(window: &WebviewWindow) {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_2;
    use windows::core::Interface;
    let _ = window.with_webview(move |webview| unsafe {
        let Ok(core) = webview.controller().CoreWebView2() else {
            return;
        };
        if let Ok(manager) = core.cast::<ICoreWebView2_2>().and_then(|c| c.CookieManager()) {
            let _ = manager.DeleteAllCookies();
        }
    });
}

/// The big "!" error page: when a window's WebView2 renderer process dies (seen
/// after a long idle / a sleep-resume) WebView2 swaps the page for its own error
/// screen and leaves it there until the app restarts. Catch that, log why (kind,
/// reason, exit code — tells a crash from an out-of-memory kill), and reload the
/// page so the window heals itself. Playback lives in Rust and isn't touched.
#[cfg(target_os = "windows")]
pub(crate) fn watch_for_renderer_crash(window: &WebviewWindow) {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2ProcessFailedEventArgs2, COREWEBVIEW2_PROCESS_FAILED_KIND,
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE,
        COREWEBVIEW2_PROCESS_FAILED_REASON,
    };
    use webview2_com::ProcessFailedEventHandler;
    use windows::core::Interface;

    let label = window.label().to_string();
    let result = window.with_webview(move |webview| unsafe {
        let Ok(core) = webview.controller().CoreWebView2() else {
            return;
        };
        // A page that dies again straight after a reload would otherwise spin in
        // a reload loop; past the first retry in 10 s, leave it and just log.
        let mut last_reload: Option<std::time::Instant> = None;
        let handler = ProcessFailedEventHandler::create(Box::new(move |sender, args| {
            let Some(args) = args else {
                return Ok(());
            };
            let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
            let _ = args.ProcessFailedKind(&mut kind);
            let mut reason = COREWEBVIEW2_PROCESS_FAILED_REASON::default();
            let mut exit_code = 0i32;
            if let Ok(args2) = args.cast::<ICoreWebView2ProcessFailedEventArgs2>() {
                let _ = args2.Reason(&mut reason);
                let _ = args2.ExitCode(&mut exit_code);
            }
            // Only the page's own renderer is ours to restart; the GPU and other
            // helper processes are brought back by WebView2 itself.
            let ours = kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
                || kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE;
            let too_soon = last_reload
                .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(10));
            let reload = ours && !too_soon;
            log::error!(
                "[{label}] webview process failed: kind {} reason {} exit code {exit_code}{}",
                kind.0,
                reason.0,
                if reload {
                    ", reloading"
                } else if ours {
                    ", failed again right after a reload, leaving it"
                } else {
                    ""
                },
            );
            if reload {
                last_reload = Some(std::time::Instant::now());
                if let Some(core) = sender {
                    let _ = core.Reload();
                }
            }
            Ok(())
        }));
        let mut token = 0i64;
        if let Err(e) = core.add_ProcessFailed(&handler, &mut token) {
            log::warn!("could not watch the webview for crashes: {e}");
        }
    });
    if let Err(e) = result {
        log::warn!("could not reach the webview to watch for crashes: {e}");
    }
}

/// Toggle always-on-top across every open Spotiamp+ window, so a docked group
/// stays together instead of one window floating above the rest.
pub fn apply_always_on_top(app: &AppHandle, active: bool) {
    for (_, window) in app.webview_windows() {
        let _ = window.set_always_on_top(active);
    }
}

/// A note window (What's new, Soloist's setup) put beside Spotiamp+'s own
/// windows instead of over them: centred on the screen it covered the player
/// and the playlist, and went under them at the next click on one (they're
/// all the player's, so the one clicked last is on top). To the right of
/// them, else the left, else below or above; where nothing's free, centred.
/// Getters block off the main thread: for an async command or a task.
pub fn place_beside_windows(app: &AppHandle, window: &WebviewWindow) {
    let (Ok(size), Ok(Some(monitor))) = (window.outer_size(), window.current_monitor()) else {
        return;
    };
    let (w, h) = (size.width as i32, size.height as i32);
    let rect = |win: &WebviewWindow| -> Option<(i32, i32, i32, i32)> {
        if !win.is_visible().unwrap_or(false) || win.is_minimized().unwrap_or(false) {
            return None;
        }
        let (p, s) = (win.outer_position().ok()?, win.outer_size().ok()?);
        Some((p.x, p.y, p.x + s.width as i32, p.y + s.height as i32))
    };
    let mut ours: Vec<(i32, i32, i32, i32)> = Vec::new();
    for (label, win) in app.webview_windows() {
        if label == window.label() || ["osd", "mascot"].contains(&label.as_str()) {
            continue;
        }
        if let Some(r) = rect(&win) {
            ours.push(r);
        }
    }
    if ours.is_empty() {
        return;
    }
    let area = monitor.work_area();
    let (ax, ay) = (area.position.x, area.position.y);
    let (ax2, ay2) = (ax + area.size.width as i32, ay + area.size.height as i32);
    // the group: what's on this screen
    let on_screen: Vec<_> = ours.iter().filter(|r| r.0 < ax2 && r.2 > ax && r.1 < ay2 && r.3 > ay).copied().collect();
    if on_screen.is_empty() {
        return;
    }
    let left = on_screen.iter().map(|r| r.0).min().unwrap_or(ax);
    let top = on_screen.iter().map(|r| r.1).min().unwrap_or(ay);
    let right = on_screen.iter().map(|r| r.2).max().unwrap_or(ax2);
    let bottom = on_screen.iter().map(|r| r.3).max().unwrap_or(ay2);
    let gap = 8;
    let clamp_y = |y: i32| y.clamp(ay, (ay2 - h).max(ay));
    let clamp_x = |x: i32| x.clamp(ax, (ax2 - w).max(ax));
    let spots = [
        (right + gap <= ax2 - w).then(|| (right + gap, clamp_y(top))),
        (left - gap - w >= ax).then(|| (left - gap - w, clamp_y(top))),
        (bottom + gap <= ay2 - h).then(|| (clamp_x(left), bottom + gap)),
        (top - gap - h >= ay).then(|| (clamp_x(left), top - gap - h)),
    ];
    if let Some((x, y)) = spots.into_iter().flatten().next() {
        let _ = window.set_position(PhysicalPosition::new(x, y));
    }
}

/// Whether a window's title bar (where you'd grab it) is on some screen.
pub fn title_on_screen(window: &WebviewWindow) -> bool {
    let (Ok(pos), Ok(size), Ok(monitors)) = (window.outer_position(), window.outer_size(), window.available_monitors())
    else {
        return true;
    };
    let gx = pos.x + (size.width as i32).min(120) / 2;
    let gy = pos.y + 6;
    monitors.iter().any(|m| {
        let a = m.work_area();
        gx >= a.position.x
            && gx < a.position.x + a.size.width as i32
            && gy >= a.position.y
            && gy < a.position.y + a.size.height as i32
    })
}

/// A saved spot can be off every screen by now (a lower resolution, a monitor
/// unplugged or switched off): if the window's title bar isn't on any screen,
/// bring the window onto the main screen, all of it inside the work area.
/// Returns how far it moved. Window getters block off the main thread, so
/// this is for a spawned task or the main thread itself.
pub fn keep_on_screen(window: &WebviewWindow) -> Option<(i32, i32)> {
    if window.is_fullscreen().unwrap_or(false) || title_on_screen(window) {
        return None;
    }
    let (Ok(pos), Ok(size)) = (window.outer_position(), window.outer_size()) else {
        return None;
    };
    // the main screen (where the taskbar is) is the one that's surely in
    // front of the user; any screen if Windows won't say
    let monitor = window
        .primary_monitor()
        .ok()
        .flatten()
        .or_else(|| window.available_monitors().ok().and_then(|m| m.into_iter().next()))?;
    let (x, y) = fit_into(monitor.work_area(), pos, size);
    log::info!("{} was off screen at {},{}; moved to {},{}", window.label(), pos.x, pos.y, x, y);
    let _ = window.set_position(PhysicalPosition::new(x, y));
    Some((x - pos.x, y - pos.y))
}

/// Windows whose title bars are off every screen get brought back, so none
/// is ever out of reach: after a launch (a smaller resolution, a monitor gone
/// or switched off) and after a UI scale change (3x and back could leave the
/// docked stack above the top of the screen). The player and the windows
/// docked to it move as one group, keeping their shape, onto the player's
/// screen (see `home_monitor`). Other windows are
/// fitted one by one. Returns whether anything moved. MUST run on the main
/// thread (it reads the dock and the windows).
pub fn rescue_offscreen(app: &AppHandle) -> bool {
    let (group, loose): (Vec<WebviewWindow>, Vec<WebviewWindow>) = {
        let Ok(mut dock) = dock().try_lock() else {
            return false;
        };
        refresh_all_rects(&mut dock);
        let docked = connected_group(&dock, MASTER);
        let mut group = Vec::new();
        let mut loose = Vec::new();
        for (label, window) in &dock.windows {
            if !window.is_visible().unwrap_or(false) || window.is_fullscreen().unwrap_or(false) {
                continue;
            }
            if docked.contains(label) {
                group.push(window.clone());
            } else {
                loose.push(window.clone());
            }
        }
        (group, loose)
    };
    let mut moved = false;
    if group.iter().any(|w| !title_on_screen(w)) {
        let rects: Vec<(WebviewWindow, PhysicalPosition<i32>, tauri::PhysicalSize<u32>)> = group
            .iter()
            .filter_map(|w| Some((w.clone(), w.outer_position().ok()?, w.outer_size().ok()?)))
            .collect();
        let player = app.get_webview_window(MASTER);
        let monitor = player.as_ref().and_then(home_monitor);
        if let (Some(monitor), false) = (monitor, rects.is_empty()) {
            // Landing on a screen with another scale, Windows resizes every
            // window by the ratio (keeping its top-left); the gaps between
            // them must shrink or grow alike, or the stack comes apart.
            let from = player.as_ref().and_then(|p| p.scale_factor().ok()).unwrap_or(1.0);
            let ratio = monitor.scale_factor() / from;
            let scale = |d: i32| (d as f64 * ratio).round() as i32;
            let left = rects.iter().map(|(_, p, _)| p.x).min().unwrap_or(0);
            let top = rects.iter().map(|(_, p, _)| p.y).min().unwrap_or(0);
            let right = rects.iter().map(|(_, p, s)| p.x + s.width as i32).max().unwrap_or(0);
            let bottom = rects.iter().map(|(_, p, s)| p.y + s.height as i32).max().unwrap_or(0);
            let (x, y) = fit_into(
                monitor.work_area(),
                PhysicalPosition::new(left, top),
                tauri::PhysicalSize::new(scale(right - left) as u32, scale(bottom - top) as u32),
            );
            if (x, y) != (left, top) {
                for (w, p, _) in &rects {
                    let to = PhysicalPosition::new(x + scale(p.x - left), y + scale(p.y - top));
                    log::info!("{} was off screen at {},{}; moved to {},{}", w.label(), p.x, p.y, to.x, to.y);
                    let _ = w.set_position(to);
                }
                moved = true;
            }
        }
    }
    for w in &loose {
        moved |= keep_on_screen(w).is_some();
    }
    if moved {
        crate::mascot::follow_player(app);
    }
    moved
}

/// The screen the player belongs on: the one its title bar is on; else the
/// one it's straight above or below (pushed off the top or the bottom, it
/// should come back there, not jump to another screen); else the main one.
fn home_monitor(player: &WebviewWindow) -> Option<tauri::Monitor> {
    let (Ok(pos), Ok(size), Ok(monitors)) = (player.outer_position(), player.outer_size(), player.available_monitors())
    else {
        return player.primary_monitor().ok().flatten();
    };
    let gx = pos.x + (size.width as i32).min(120) / 2;
    let gy = pos.y + 6;
    monitors
        .into_iter()
        .filter(|m| {
            let a = m.work_area();
            gx >= a.position.x && gx < a.position.x + a.size.width as i32
        })
        .min_by_key(|m| {
            let a = m.work_area();
            (a.position.y - gy).max(gy - (a.position.y + a.size.height as i32 - 1)).max(0)
        })
        .or_else(|| player.primary_monitor().ok().flatten())
}

fn fit_into(a: &tauri::PhysicalRect<i32, u32>, pos: PhysicalPosition<i32>, size: tauri::PhysicalSize<u32>) -> (i32, i32) {
    let x = pos.x.clamp(a.position.x, a.position.x + (a.size.width as i32 - size.width as i32).max(0));
    let y = pos.y.clamp(a.position.y, a.position.y + (a.size.height as i32 - size.height as i32).max(0));
    (x, y)
}

pub fn apply_position(window: &WebviewWindow, position: Option<LogicalPosition<i32>>) {
    if let Some(position) = position {
        let _ = window.set_position(position);
    }
}

/// Restore a remembered position for one of the on-demand windows (library /
/// visualizer / lyrics / eq) and keep saving it as it moves. Falls back to
/// `default_pos` the first time, before the user has placed it. Size is
/// restored separately, at build time, from `Settings::window_inner_size`.
pub fn restore_and_remember(window: &WebviewWindow, label: &'static str, default_pos: LogicalPosition<i32>) {
    let saved = crate::settings::Settings::current().window_position(label);
    apply_position(window, Some(saved.unwrap_or(default_pos)));
    let _ = keep_on_screen(window);
    remember_position(window, label, move |position| {
        crate::settings::Settings::current_mut().set_window_position(label, position);
    });
}

/// Persist an on-demand window's inner size (library / visualizer / lyrics),
/// called from the frontend when the user resizes it. Size lives in the
/// frontend (the resize grip drives `REACTIVE_WINDOW_SIZE`), so it comes back
/// over the bridge rather than being read here.
#[tauri::command]
pub fn set_window_inner_size(label: String, width: u32, height: u32) {
    crate::settings::Settings::current_mut()
        .set_window_inner_size(&label, crate::settings::InnerWindowSize { width, height });
}

/// The remembered inner size for a window, or None if it's never been resized —
/// each window reads this on mount so it opens at the size it was left, instead
/// of snapping back to its hardcoded default.
#[tauri::command]
pub fn get_window_inner_size(label: String) -> Option<crate::settings::InnerWindowSize> {
    crate::settings::Settings::current().window_inner_size(&label)
}

/// Labels of the on-demand windows (library / visualizer / lyrics) that were
/// open when the app was last used. The player reads this once it's up and
/// reopens each via the normal show command — post-launch, so it never touches
/// the fragile init-time window creation.
#[tauri::command]
pub fn windows_to_reopen() -> Vec<String> {
    crate::settings::Settings::current().open_windows()
}

pub fn remember_position(
    window: &WebviewWindow,
    scale_factor_context: &'static str,
    save_position: impl Fn(LogicalPosition<i32>) + Send + Sync + 'static,
) {
    let label = window.label().to_string();
    position_saves()
        .lock()
        .expect("position saves lock")
        .savers
        .insert(label.clone(), Arc::new(save_position));
    let window = window.clone();
    window.clone().on_window_event(move |window_event| {
        if let tauri::WindowEvent::Moved(physical_position) = window_event {
            // Windows parks minimized windows at (-32000,-32000); persisting that
            // would relaunch the app off-screen ("it never appears"). Skip it.
            if physical_position.x <= -30000 || physical_position.y <= -30000 {
                return;
            }
            // A fullscreen visualizer sits at the monitor's corner; that isn't
            // where the window lives, and quitting in fullscreen would otherwise
            // reopen it there.
            if window.is_fullscreen().unwrap_or(false) {
                return;
            }
            queue_position(
                &label,
                physical_position.to_logical(
                    window.scale_factor().unwrap_or_else(|_| {
                        panic!("a scale factor for the {scale_factor_context}")
                    }),
                ),
            );
        }
    });
}

/// A window's spot is saved once it has stopped moving, not on every Moved
/// event: a drag fires dozens a second for each window of the group, and each
/// one used to write the whole settings file on the main thread, which is
/// what made dragging catch.
const SAVE_POSITION_AFTER: Duration = Duration::from_millis(600);

type SavePosition = Arc<dyn Fn(LogicalPosition<i32>) + Send + Sync>;

#[derive(Default)]
struct PositionSaves {
    /// how each window saves its spot (remember_position)
    savers: HashMap<String, SavePosition>,
    /// where each moved window is now, and when it got there
    pending: HashMap<String, (LogicalPosition<i32>, Instant)>,
}

fn position_saves() -> &'static Mutex<PositionSaves> {
    static SAVES: OnceLock<Mutex<PositionSaves>> = OnceLock::new();
    SAVES.get_or_init(Default::default)
}

fn queue_position(label: &str, position: LogicalPosition<i32>) {
    position_saves()
        .lock()
        .expect("position saves lock")
        .pending
        .insert(label.to_string(), (position, Instant::now()));
    static SAVER: Once = Once::new();
    SAVER.call_once(|| {
        let _ = std::thread::Builder::new().name("window positions".into()).spawn(|| {
            loop {
                std::thread::sleep(Duration::from_millis(200));
                save_positions(false);
            }
        });
    });
}

/// Save the spots of the windows that have settled (all of them: quitting).
pub fn save_positions(all: bool) {
    let due: Vec<(SavePosition, LogicalPosition<i32>)> = {
        let mut saves = position_saves().lock().expect("position saves lock");
        let labels: Vec<String> = saves
            .pending
            .iter()
            .filter(|(_, (_, at))| all || at.elapsed() >= SAVE_POSITION_AFTER)
            .map(|(label, _)| label.clone())
            .collect();
        labels
            .into_iter()
            .filter_map(|label| {
                let (position, _) = saves.pending.remove(&label)?;
                saves.savers.get(&label).map(|save| (save.clone(), position))
            })
            .collect()
    };
    // (outside the lock: a save takes the settings lock and writes the file)
    for (save, position) in due {
        save(position);
    }
}

// ===========================================================================
// Docking
//
// A single process-wide manager keeps every frameless window snapped into one
// movable group, classic-Winamp style. The player is the master: dragging it
// moves the whole *connected* group in lockstep. On Windows a window-procedure
// subclass on the player repositions each group member inside the player's own
// move message — before the frame is painted — so the group moves with no
// trailing.
//
// Followers snap to any other window on the frontend (see
// `window-docking.svelte.js`). The group is recomputed live from the actual
// window positions every time a drag starts or ends, so it can never go stale —
// even after a window in the *middle* of a stack is dragged out, the next player
// drag re-derives exactly which windows are still attached.
// ===========================================================================

/// The master window that drags the whole group.
const MASTER: &str = "player";

#[derive(Clone, Copy)]
struct WindowRect {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

impl WindowRect {
    fn right(&self) -> i32 {
        self.x + self.width as i32
    }

    fn bottom(&self) -> i32 {
        self.y + self.height as i32
    }
}

#[derive(Deserialize)]
enum DockingWindowEvent {
    DragStarted,
    DragEnded,
    #[allow(dead_code)]
    VisibilityChanged { visible: bool },
}

#[derive(Default)]
struct Dock {
    windows: HashMap<String, WebviewWindow>,
    rects: HashMap<String, WindowRect>,
    visible: HashMap<String, bool>,
    /// Label of the window currently being dragged, if any.
    dragging: Option<String>,
    /// While the player is dragged, each other group member's fixed offset from
    /// the player, frozen at drag start so the whole group stays rigid.
    #[allow(dead_code)]
    group_offsets: HashMap<String, (i32, i32)>,
    /// The player's scale factor when that drag began (0 = no drag yet).
    drag_scale: f64,
    /// Docked offset of a window that was hidden while docked, so it re-docks to
    /// the player when shown again.
    hidden_offset: HashMap<String, (i32, i32)>,
    #[cfg(target_os = "windows")]
    hwnds: HashMap<String, isize>,
    #[cfg(target_os = "windows")]
    owned_by_player: HashSet<String>,
    /// The window the others belong to instead of the player: a modern
    /// skin's, while one is worn (its handle).
    #[cfg(target_os = "windows")]
    owner_override: Option<isize>,
    /// Each window's `<label>Window` drag listener, so a window that's closed
    /// for good (and built again later) doesn't leave one behind each time.
    listeners: HashMap<String, tauri::EventId>,
}

fn dock() -> &'static Mutex<Dock> {
    static DOCK: OnceLock<Mutex<Dock>> = OnceLock::new();
    DOCK.get_or_init(|| Mutex::new(Dock::default()))
}

fn rect_of(window: &WebviewWindow) -> Option<WindowRect> {
    let position = window.outer_position().ok()?;
    let size = window.outer_size().ok()?;
    Some(WindowRect {
        x: position.x,
        y: position.y,
        width: size.width,
        height: size.height,
    })
}

/// Pull live positions and visibility for every registered window. MUST run on
/// the main thread — the getters block until the main thread services them.
fn refresh_all_rects(dock: &mut Dock) {
    let labels: Vec<String> = dock.windows.keys().cloned().collect();
    for label in labels {
        let Some(window) = dock.windows.get(&label).cloned() else {
            continue;
        };
        if let Some(rect) = rect_of(&window) {
            dock.rects.insert(label.clone(), rect);
        }
        if let Ok(visible) = window.is_visible() {
            dock.visible.insert(label.clone(), visible);
        }
    }
}

/// Two windows are docked when one edge is flush (within a small tolerance) and
/// they overlap on the perpendicular axis.
fn adjacent(a: &WindowRect, b: &WindowRect) -> bool {
    const TOL: i32 = 3;
    let vertical_overlap = a.y < b.bottom() && b.y < a.bottom();
    let horizontal_overlap = a.x < b.right() && b.x < a.right();
    (vertical_overlap && ((a.right() - b.x).abs() <= TOL || (b.right() - a.x).abs() <= TOL))
        || (horizontal_overlap && ((a.bottom() - b.y).abs() <= TOL || (b.bottom() - a.y).abs() <= TOL))
}

/// Labels of every visible window transitively docked to `start` (inclusive).
fn connected_group(dock: &Dock, start: &str) -> HashSet<String> {
    let mut visited = HashSet::new();
    let mut stack = vec![start.to_string()];
    while let Some(current) = stack.pop() {
        if !visited.insert(current.clone()) {
            continue;
        }
        let Some(current_rect) = dock.rects.get(&current).copied() else {
            continue;
        };
        for (label, rect) in &dock.rects {
            if visited.contains(label) {
                continue;
            }
            if !dock.visible.get(label).copied().unwrap_or(false) {
                continue;
            }
            if adjacent(&current_rect, rect) {
                stack.push(label.clone());
            }
        }
    }
    visited
}

/// Freeze the player's connected group so it can be dragged as one rigid unit.
fn on_master_drag_started(dock: &mut Dock) {
    refresh_all_rects(dock);
    let group = connected_group(dock, MASTER);
    dock.group_offsets.clear();
    if let Some(player) = dock.rects.get(MASTER).copied() {
        for label in &group {
            if label == MASTER {
                continue;
            }
            if let Some(rect) = dock.rects.get(label) {
                dock.group_offsets
                    .insert(label.clone(), (rect.x - player.x, rect.y - player.y));
            }
        }
    }
    dock.drag_scale = dock.windows.get(MASTER).and_then(|w| w.scale_factor().ok()).unwrap_or(1.0);
    dock.dragging = Some(MASTER.to_string());
}

/// Any window was dropped: forget the drag and re-sync native ownership against
/// whatever is actually docked now.
fn on_drag_ended(dock: &mut Dock) {
    dock.dragging = None;
    dock.group_offsets.clear();
    refresh_all_rects(dock);
    #[cfg(target_os = "windows")]
    update_owners(dock);
}

/// A window outside the dock (What's new, the Skin Museum) still belongs to
/// the player: no taskbar button of its own, minimized and brought forward
/// with it.
pub fn own_by_player(app: &AppHandle, window: &WebviewWindow) {
    #[cfg(target_os = "windows")]
    {
        let app = app.clone();
        let own = window.clone();
        let _ = window.run_on_main_thread(move || {
            if let (Some(owner), Ok(own)) = (owner_window(&app), own.hwnd())
                && let Ok(owner) = owner.hwnd()
            {
                set_owner(own.0 as isize, owner.0 as isize);
            }
        });
    }
}

/// The window the others belong to: the classic player, or a modern skin's
/// window while one is worn (the player is hidden then).
pub fn owner_window(app: &AppHandle) -> Option<WebviewWindow> {
    crate::modern_window::window(app).or_else(|| app.get_webview_window(MASTER))
}

/// The look changed (classic or modern): every open window, docked or not,
/// and Lala, now belongs to the window that's showing.
pub fn reown_windows(app: &AppHandle) {
    #[cfg(target_os = "windows")]
    {
        let app2 = app.clone();
        let _ = app.run_on_main_thread(move || {
            let modern = crate::modern_window::window(&app2).and_then(|w| w.hwnd().ok()).map(|h| h.0 as isize);
            if let Ok(mut dock) = dock().lock() {
                dock.owner_override = modern;
                // all of them owned again, by the new owner
                dock.owned_by_player.clear();
                refresh_all_rects(&mut dock);
                update_owners(&mut dock);
            }
            let owner = owner_window(&app2).and_then(|w| w.hwnd().ok());
            for label in ["whatsnew", "museum", "mascot", "soloist"] {
                if let (Some(owner), Some(window)) = (owner, app2.get_webview_window(label))
                    && window.is_visible().unwrap_or(false)
                    && let Ok(own) = window.hwnd()
                {
                    set_owner(own.0 as isize, owner.0 as isize);
                }
            }
        });
    }
    #[cfg(not(target_os = "windows"))]
    let _ = app;
}

/// Where a window opens the first time, beside this: the classic player, or
/// a modern skin's main window while one is worn. Its spot and size
/// (physical pixels) and its screen's scale.
pub fn anchor(app: &AppHandle) -> Option<(PhysicalPosition<i32>, tauri::PhysicalSize<u32>, f64)> {
    if let Some([x, y, w, h]) = crate::modern_window::main_rect() {
        let scale = app
            .monitor_from_point(x as f64, y as f64)
            .ok()
            .flatten()
            .map_or(1.0, |m| m.scale_factor());
        return Some((PhysicalPosition::new(x, y), tauri::PhysicalSize::new(w.max(0) as u32, h.max(0) as u32), scale));
    }
    let player = app.get_webview_window(MASTER)?;
    Some((player.outer_position().ok()?, player.outer_size().ok()?, player.scale_factor().unwrap_or(1.0)))
}

#[cfg(target_os = "windows")]
pub(crate) fn set_owner(follower_hwnd: isize, owner_hwnd: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GWLP_HWNDPARENT, SetWindowLongPtrW};
    unsafe {
        SetWindowLongPtrW(
            HWND(follower_hwnd as *mut core::ffi::c_void),
            GWLP_HWNDPARENT,
            owner_hwnd,
        );
    }
    if owner_hwnd != 0 {
        keep_off_taskbar(follower_hwnd, false);
    }
}

/// tao gives every window WS_EX_APPWINDOW, and puts it back each time it
/// shows, minimizes or restores one (or turns always on top on or off). That
/// style beats ownership: an owned window still had a taskbar thumbnail and
/// an Alt+Tab entry of its own, so Spotiamp+ came up as a dozen windows. It
/// comes off now, and again whenever tao asks for it while the window has an
/// owner; `always`: for good, a window never meant to be switched to (the
/// OSD). MUST run on the window's (the main) thread.
#[cfg(target_os = "windows")]
pub(crate) fn keep_off_taskbar(hwnd: isize, always: bool) {
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    };
    use windows::Win32::UI::Shell::{DefSubclassProc, ITaskbarList, SetWindowSubclass, TaskbarList};
    use windows::Win32::UI::WindowsAndMessaging::{
        GW_OWNER, GWL_EXSTYLE, GetWindow, GetWindowLongPtrW, STYLESTRUCT, SetWindowLongPtrW,
        WM_STYLECHANGING, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
    };
    const SUBCLASS_ID: usize = 0x5350_544b; // "SPTK"

    unsafe extern "system" fn proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        always: usize,
    ) -> LRESULT {
        unsafe {
            if msg == WM_STYLECHANGING && wparam.0 as i32 == GWL_EXSTYLE.0 {
                let owned = GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid());
                if always != 0 || owned {
                    let style = &mut *(lparam.0 as *mut STYLESTRUCT);
                    style.styleNew &= !WS_EX_APPWINDOW.0;
                    if always != 0 {
                        style.styleNew |= WS_EX_TOOLWINDOW.0;
                    }
                }
            }
            DefSubclassProc(hwnd, msg, wparam, lparam)
        }
    }

    unsafe {
        let hwnd = HWND(hwnd as *mut core::ffi::c_void);
        let _ = SetWindowSubclass(hwnd, Some(proc), SUBCLASS_ID, always as usize);
        // set again for the filter above to take the style off now
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex & !(WS_EX_APPWINDOW.0 as isize));
        // the taskbar only looks again when a window is shown
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if let Ok(list) = CoCreateInstance::<_, ITaskbarList>(&TaskbarList, None, CLSCTX_INPROC_SERVER)
            && list.HrInit().is_ok()
        {
            let _ = list.DeleteTab(hwnd);
        }
    }
}

/// Make every open window owned by the player, docked or not, like Winamp's:
/// they minimize/restore together, come forward together when the player is
/// clicked, stay above it and share its one taskbar button. (Only the docked
/// ones used to be, so a lyrics window off on its own had a taskbar button of
/// its own and stayed behind when the player was brought back.) A hidden
/// window is let go. MUST run on the main thread.
#[cfg(target_os = "windows")]
fn update_owners(dock: &mut Dock) {
    let Some(player_hwnd) = dock.owner_override.or_else(|| dock.hwnds.get(MASTER).copied()) else {
        return;
    };
    let labels: Vec<String> = dock.windows.keys().cloned().collect();
    for label in labels {
        if label == MASTER {
            continue;
        }
        let Some(&hwnd) = dock.hwnds.get(&label) else {
            continue;
        };
        let own = dock.visible.get(&label).copied().unwrap_or(false);
        let currently_owned = dock.owned_by_player.contains(&label);
        if own && !currently_owned {
            set_owner(hwnd, player_hwnd);
            dock.owned_by_player.insert(label);
        } else if !own && currently_owned {
            set_owner(hwnd, 0);
            dock.owned_by_player.remove(&label);
        }
    }
}

/// Reposition every frozen group member to follow the player to `pos`. Called
/// from the player's `Moved` event, which fires on the main thread, so the
/// follower `set_position` calls run inline. `try_lock` (never a blocking lock)
/// avoids re-entrant deadlocks: a main-thread dock handler can hold the lock and
/// synchronously nudge the player; skipping is correct since outside a drag there
/// is nothing to move.
///
/// (A raw Win32 `WM_WINDOWPOSCHANGED` subclass would move the group with zero
/// trailing, but subclassing the player's window procedure at creation time races
/// with WebView2's own subclassing and wedges the UI thread — see git history.
/// `on_window_event` is the safe, supported path.)
fn move_group_with_master(pos: PhysicalPosition<i32>) {
    for (window, position) in group_moves(pos).unwrap_or_default() {
        let _ = window.set_position(position);
    }
}

/// Where each frozen group member goes when the player, mid-drag, is at `pos`
/// (None outside a player drag, or while a dock handler holds the lock).
fn group_moves(pos: PhysicalPosition<i32>) -> Option<Vec<(WebviewWindow, PhysicalPosition<i32>)>> {
    let moves: Vec<(WebviewWindow, PhysicalPosition<i32>)> = {
        let Ok(dock) = dock().try_lock() else {
            return None;
        };
        if dock.dragging.as_deref() != Some(MASTER) {
            return None;
        }
        // Dragged onto a screen with another scale, Windows resizes every
        // window by the ratio; the gaps must follow, or the group lands in a
        // heap and comes apart when dropped.
        let ratio = dock
            .windows
            .get(MASTER)
            .and_then(|w| w.scale_factor().ok())
            .filter(|_| dock.drag_scale > 0.0)
            .map_or(1.0, |now| now / dock.drag_scale);
        let scale = |d: i32| (d as f64 * ratio).round() as i32;
        dock.group_offsets
            .iter()
            .filter_map(|(label, (dx, dy))| {
                dock.windows
                    .get(label)
                    .map(|w| (w.clone(), PhysicalPosition::new(pos.x + scale(*dx), pos.y + scale(*dy))))
            })
            .collect()
    };
    Some(moves)
}

/// The frontend's drag moves its window here instead of setting the position
/// itself. Dragging the player, it and its whole group move in one batch
/// (DeferWindowPos): all at once, in one paint, instead of the player first
/// and each of the others a step behind (which felt like it caught).
#[tauri::command]
pub fn dock_drag_to(window: WebviewWindow, x: i32, y: i32) {
    let pos = PhysicalPosition::new(x, y);
    #[cfg(target_os = "windows")]
    if window.label() == MASTER
        && let Some(moves) = group_moves(pos)
        && move_together(&window, pos, &moves)
    {
        return;
    }
    let _ = window.set_position(pos);
}

/// One DeferWindowPos batch; false (nothing moved) if Windows turns it down.
#[cfg(target_os = "windows")]
fn move_together(
    player: &WebviewWindow,
    pos: PhysicalPosition<i32>,
    moves: &[(WebviewWindow, PhysicalPosition<i32>)],
) -> bool {
    let all: Vec<_> = std::iter::once((player.clone(), pos)).chain(moves.iter().cloned()).collect();
    move_windows_together(&all)
}

/// Windows moved in one DeferWindowPos batch, all in one paint (a modern
/// skin's window taking Spotiamp+'s docked ones along, too); false (nothing
/// moved) if Windows turns it down.
#[cfg(target_os = "windows")]
pub fn move_windows_together(moves: &[(WebviewWindow, PhysicalPosition<i32>)]) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        BeginDeferWindowPos, DeferWindowPos, EndDeferWindowPos, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    };
    if moves.is_empty() {
        return true;
    }
    let all: Vec<_> = moves.iter().filter_map(|(w, p)| w.hwnd().ok().map(|h| (h, *p))).collect();
    let Ok(mut batch) = (unsafe { BeginDeferWindowPos(all.len() as i32) }) else {
        return false;
    };
    for (hwnd, p) in all {
        match unsafe { DeferWindowPos(batch, hwnd, None, p.x, p.y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) } {
            Ok(next) => batch = next,
            // the batch is gone: move them one by one
            Err(_) => return false,
        }
    }
    unsafe { EndDeferWindowPos(batch) }.is_ok()
}

/// Register a frameless window with the docking manager. Call once per window
/// after it is created. The player must be registered too — it is the master.
pub fn register_dock_window(window: &WebviewWindow) {
    let label = window.label().to_string();

    // Read the geometry BEFORE taking the lock: off the main thread these getters
    // block until the main thread services them, so holding the lock across them
    // could deadlock against the main-thread dock handlers.
    let rect = rect_of(window);
    let visible = window.is_visible().unwrap_or(true);
    {
        let mut dock = dock().lock().expect("docking state lock");
        dock.windows.insert(label.clone(), window.clone());
        if let Some(rect) = rect {
            dock.rects.insert(label.clone(), rect);
        }
        dock.visible.insert(label.clone(), visible);
    }

    // Record the native handle (needed for owner management), on the main thread.
    #[cfg(target_os = "windows")]
    {
        let window = window.clone();
        let label = label.clone();
        let _ = window.clone().run_on_main_thread(move || {
            if let Ok(hwnd) = window.hwnd() {
                dock()
                    .lock()
                    .expect("docking state lock")
                    .hwnds
                    .insert(label.clone(), hwnd.0 as isize);
            }
        });
    }

    // The player drags the whole group: whenever it moves, reposition every
    // frozen group member to follow. (Non-player windows move only themselves.)
    if label == MASTER {
        let app = window.app_handle().clone();
        let player = window.clone();
        window.clone().on_window_event(move |event| match event {
            tauri::WindowEvent::Moved(position) => {
                move_group_with_master(*position);
                crate::mascot::player_moved(&app);
            }
            tauri::WindowEvent::Resized(_) => crate::mascot::follow_player(&app),
            // crossed onto a screen with another scale mid-drag: the gaps change
            tauri::WindowEvent::ScaleFactorChanged { .. } => {
                if let Ok(position) = player.outer_position() {
                    move_group_with_master(position);
                }
            }
            _ => {}
        });
    }

    // A window Lala's visiting brings her along when it moves or resizes.
    if label != MASTER {
        let app = window.app_handle().clone();
        let host = label.clone();
        window.clone().on_window_event(move |event| {
            if matches!(event, tauri::WindowEvent::Moved(_) | tauri::WindowEvent::Resized(_)) {
                crate::mascot::host_moved(&app, &host);
                // the MilkDrop picture sits over the visualizer in a window of its own
                #[cfg(target_os = "windows")]
                if host == "visualizer" {
                    crate::milkdrop::follow();
                }
            }
        });
    }

    // React to this window's drag lifecycle (emitted by the frontend on
    // `<label>Window`). The listener runs on a worker thread where window
    // getters/setters block, so the work hops to the main thread and runs inline.
    let event_name = format!("{label}Window");
    let app_handle = window.app_handle().clone();
    let window = window.clone();
    let listener = app_handle.listen(event_name, move |event| {
        let Ok(parsed) = serde_json::from_str::<DockingWindowEvent>(event.payload()) else {
            return;
        };
        let label = window.label().to_string();
        let _ = window.clone().run_on_main_thread(move || {
            let mut dock = dock().lock().expect("docking state lock");
            match parsed {
                DockingWindowEvent::DragStarted => {
                    if label == MASTER {
                        on_master_drag_started(&mut dock);
                    } else {
                        dock.dragging = Some(label);
                    }
                }
                DockingWindowEvent::DragEnded => on_drag_ended(&mut dock),
                DockingWindowEvent::VisibilityChanged { .. } => {}
            }
        });
    });
    let old = dock().lock().expect("docking state lock").listeners.insert(label, listener);
    if let Some(old) = old {
        app_handle.unlisten(old);
    }
}

/// Close an on-demand window for good, so its page and the memory it holds
/// (each window is its own WebView) are given back, rather than just hiding
/// it. It's built again when next opened, at its saved spot and size, and
/// re-docks where it was. For windows that are quick to rebuild (stats, album
/// art, lyrics, visualizer); not the Library, which would re-fetch every
/// playlist from Spotify each time.
pub fn close_dock_window(window: &WebviewWindow) {
    let _ = window.hide();
    // First the usual hide bookkeeping (it remembers the docked offset while
    // the window still exists), then, in the next main-thread task, forget it
    // and destroy it.
    set_dock_visible(window, false);
    let window = window.clone();
    let label = window.label().to_string();
    let app = window.app_handle().clone();
    let _ = window.clone().run_on_main_thread(move || {
        let listener = {
            let mut dock = dock().lock().expect("docking state lock");
            dock.windows.remove(&label);
            dock.rects.remove(&label);
            dock.visible.remove(&label);
            #[cfg(target_os = "windows")]
            {
                dock.hwnds.remove(&label);
                dock.owned_by_player.remove(&label);
            }
            dock.listeners.remove(&label)
        };
        if let Some(listener) = listener {
            app.unlisten(listener);
        }
        let _ = window.destroy();
    });
}

/// Update a follower's docked visibility. Call after showing/hiding it. Remembers
/// a docked window's offset so it re-docks when shown again, and keeps native
/// ownership in sync. Safe to call from an async command (hops to the main
/// thread internally).
pub fn set_dock_visible(window: &WebviewWindow, visible: bool) {
    let window = window.clone();
    let label = window.label().to_string();
    let _ = window.clone().run_on_main_thread(move || {
        // Lala goes and has a look at a window that opens (and leaves one
        // that closes)
        if label != MASTER {
            let _ = window.emit(if visible { "dockWindowShown" } else { "dockWindowHidden" }, &label);
        }
        // a window shown while a modern skin is worn asks for its look again:
        // it waited hidden from the start, and a hidden page can miss the
        // look being made
        if visible && crate::settings::Settings::current().modern_skin.is_some() {
            let _ = window.emit_to(label.as_str(), "modernLook", ());
        }
        let mut dock = dock().lock().expect("docking state lock");
        if visible {
            dock.visible.insert(label.clone(), true);
            // Re-dock to the player if we remembered where it was docked.
            if let Some((dx, dy)) = dock.hidden_offset.remove(&label)
                && let Some(player) = dock.rects.get(MASTER).copied()
            {
                let _ = window.set_position(PhysicalPosition::new(player.x + dx, player.y + dy));
            }
            refresh_all_rects(&mut dock);
        } else {
            // Remember the docked offset while the window is still considered
            // docked (before refresh marks it hidden), so it can return to the
            // same spot when shown again.
            if label != MASTER {
                let group = connected_group(&dock, MASTER);
                if group.contains(&label)
                    && let (Some(player), Some(rect)) =
                        (dock.rects.get(MASTER).copied(), rect_of(&window))
                {
                    dock.hidden_offset
                        .insert(label.clone(), (rect.x - player.x, rect.y - player.y));
                }
            }
            dock.visible.insert(label.clone(), false);
            refresh_all_rects(&mut dock);
        }
        #[cfg(target_os = "windows")]
        update_owners(&mut dock);
    });
}

/// The UI scale changed by `ratio` (new / old). Every window resizes itself
/// from its top-left corner, so to keep the player's docked stack lined up each
/// attached window's top-left is moved proportionally around the player's (its
/// size scales by the same ratio). The remembered offsets of hidden docked
/// windows scale too. Windows not attached to the player stay where they are and
/// just grow in place. MUST run on the main thread.
fn rescale_docked_group(ratio: f64) {
    let scale = |d: i32| (d as f64 * ratio).round() as i32;
    let moves: Vec<(WebviewWindow, PhysicalPosition<i32>)> = {
        let mut dock = dock().lock().expect("docking state lock");
        refresh_all_rects(&mut dock);
        let Some(player) = dock.rects.get(MASTER).copied() else {
            return;
        };
        for offset in dock.hidden_offset.values_mut() {
            *offset = (scale(offset.0), scale(offset.1));
        }
        connected_group(&dock, MASTER)
            .iter()
            .filter(|label| label.as_str() != MASTER)
            .filter_map(|label| {
                let rect = dock.rects.get(label)?;
                let window = dock.windows.get(label)?.clone();
                let position = PhysicalPosition::new(
                    player.x + scale(rect.x - player.x),
                    player.y + scale(rect.y - player.y),
                );
                Some((window, position))
            })
            .collect()
    };
    for (window, position) in moves {
        let _ = window.set_position(position);
    }
}

/// Current UI scale, for a page that reloaded after the scale changed (its
/// startup script still carries the value from when the window was created).
#[tauri::command]
pub fn get_ui_scale() -> f64 {
    ui_scale()
}

/// Scale every window: 100 = classic size, 150, 200 (Winamp's double size), 300.
/// Saves it, keeps the docked stack together, then tells every page to re-zoom
/// (each resizes its own window to match).
#[tauri::command]
pub fn set_ui_scale(pct: u16, app_handle: AppHandle) {
    let old = ui_scale();
    crate::settings::Settings::current_mut().player.ui_scale_pct = Some(pct.clamp(100, 300));
    let new = ui_scale();
    if (new - old).abs() < 1e-6 {
        return;
    }
    let app = app_handle.clone();
    let _ = app_handle.run_on_main_thread(move || {
        rescale_docked_group(new / old);
        let _ = app.emit("uiScale", serde_json::json!({ "scale": new }));
    });
    // The pages resize themselves asynchronously; once they've settled, re-derive
    // the docked group and native ownership from where everything ended up.
    let app = app_handle.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        let app2 = app.clone();
        let _ = app.run_on_main_thread(move || {
            {
                let mut dock = dock().lock().expect("docking state lock");
                on_drag_ended(&mut dock);
            }
            rescue_offscreen(&app2);
            crate::mascot::refresh(&app2);
        });
    });
}
