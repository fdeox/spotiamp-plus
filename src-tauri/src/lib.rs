use std::sync::Arc;

use librespot::playback::player::{PlayerEvent, PlayerEventChannel};
use serde::{Deserialize, Serialize};
use spotify::{SessionError, SpotifyPlayer};
use tauri::{AppHandle, Emitter, Listener, Manager, WebviewWindow};
use tauri_plugin_dialog::DialogExt;
use thiserror::Error;

use crate::oauth::OAuthError;
use crate::spotify::{SpotifySession, pending_auth_url};
mod app_window;
mod discord;
mod eq;
mod eq_window;
mod eqf;
mod file_drop;
mod library_window;
mod art_window;
#[cfg(target_os = "windows")]
mod app_audio;
mod cover;
mod m3u;
mod modern_window;
mod wasabi_text;
mod winamp_ml;
mod winamp_pe;
#[cfg(target_os = "windows")]
mod mf;
mod osd;
#[cfg(target_os = "windows")]
mod milkdrop;
mod mascot;
mod stats_window;
mod taskbar;
mod global_keys;
mod decoding;
mod diagnostics;
mod whatsnew_window;
mod museum;
mod history;
mod hls;
mod capture;
mod lastfm;
mod lists;
mod local_library;
mod local_player;
mod loopback;
mod lrclib;
mod lyrics_window;
mod oauth;
mod player_window;
mod playlist_window;
mod radio;
mod radio_guide;
mod settings;
mod portable;
mod smtc;
mod smtc_publish;
mod soloist;
mod visualizer_window;
mod sink;
pub mod spotify;
mod visualizer;
mod webapi;
mod wsz;
mod wsz_gen;

#[derive(Debug, Error)]
#[allow(clippy::enum_variant_names)]
enum StartError {
    #[error("Failed to create {window_name} window ({e:?}")]
    WindowCreationFailed {
        window_name: String,
        e: tauri::Error,
    },

    #[error("Failed to login ({e:?}")]
    LoginFailed { e: SessionError },
}

#[derive(Clone, Serialize)]
enum SpotiampPlayerEvent {
    Stopped { uri: String },
    Paused { uri: String, position_ms: u32 },
    EndOfTrack { uri: String },
    PositionCorrection { uri: String, position_ms: u32 },
    PositionChanged { uri: String, position_ms: u32 },
    Seeked { uri: String, position_ms: u32 },
    Playing { uri: String, position_ms: u32 },
    /// The song couldn't be loaded (librespot waits for us to move on, the
    /// way Spotify's own apps do; unforwarded, the window kept saying
    /// "playing" over silence).
    Unavailable { uri: String },
}

impl SpotiampPlayerEvent {
    fn from_player_event(player_event: PlayerEvent) -> Option<Self> {
        match player_event {
            PlayerEvent::Playing {
                track_id,
                position_ms,
                ..
            } => Some(Self::Playing {
                uri: track_id.to_uri().expect("a valid uri"),
                position_ms,
            }),
            PlayerEvent::Stopped { track_id, .. } => Some(Self::Stopped {
                uri: track_id.to_uri().expect("a valid uri"),
            }),
            PlayerEvent::Paused {
                track_id,
                position_ms,
                ..
            } => Some(Self::Paused {
                uri: track_id.to_uri().expect("a valid uri"),
                position_ms,
            }),
            PlayerEvent::EndOfTrack { track_id, .. } => Some(Self::EndOfTrack {
                uri: track_id.to_uri().expect("a valid uri"),
            }),
            PlayerEvent::PositionCorrection {
                track_id,
                position_ms,
                ..
            } => Some(Self::PositionCorrection {
                uri: track_id.to_uri().expect("a valid uri"),
                position_ms,
            }),
            PlayerEvent::PositionChanged {
                track_id,
                position_ms,
                ..
            } => Some(Self::PositionChanged {
                uri: track_id.to_uri().expect("a valid uri"),
                position_ms,
            }),
            PlayerEvent::Seeked {
                track_id,
                position_ms,
                ..
            } => Some(Self::Seeked {
                uri: track_id.to_uri().expect("a valid uri"),
                position_ms,
            }),
            PlayerEvent::Unavailable { track_id, .. } => track_id
                .to_uri()
                .ok()
                .map(|uri| Self::Unavailable { uri }),
            _ => None,
        }
    }
}

#[derive(Clone, Deserialize)]
enum PlayerWindowEvent {
    CloseRequested,
    DragStarted,
    DragEnded,
}

#[tauri::command]
fn get_auth_url() -> Result<String, String> {
    pending_auth_url()
        .lock()
        .map_err(|_| "lock error".to_string())?
        .take()
        .ok_or_else(|| "no pending auth URL".to_string())
}

/// The fixed set of external links the UI may open. The frontend names a
/// target and the URL is resolved *here*, so no caller can hand the shell an
/// arbitrary URL, a local path or a `file:`/`javascript:` scheme.
#[tauri::command]
fn open_external(target: String) -> Result<(), String> {
    let url = match target.as_str() {
        "github" => "https://github.com/fdeox/spotiamp-plus",
        "discord" => "https://discord.gg/8Rq5Xycny4",
        "license" => "https://github.com/fdeox/spotiamp-plus/blob/main/LICENSE",
        "releases" => "https://github.com/fdeox/spotiamp-plus/releases/latest",
        "museum" => "https://skins.webamp.org/",
        "soloist-key" => soloist::KEY_PAGE,
        other => return Err(format!("unknown link target: {other}")),
    };
    open_in_browser(url);
    Ok(())
}

#[cfg(target_os = "windows")]
pub(crate) fn open_in_browser(url: &str) {
    unsafe {
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows::core::PCWSTR;
        let file: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
        let op: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();
        let _ = ShellExecuteW(
            None,
            PCWSTR(op.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn open_in_browser(_url: &str) {}

/// Send logs to a file in the config directory.
///
/// Release builds are `windows_subsystem = "windows"`, so there is no console
/// and stderr goes nowhere — which meant a crash left no evidence at all. The
/// level stays at info (RUST_LOG still overrides), so the debug lines around
/// credentials never fire and no tokens can reach the file.
pub fn init_logging() {
    let mut builder = env_logger::Builder::new();
    builder.filter_level(log::LevelFilter::Info);
    // symphonia warns for every damaged MP3 frame it skips ("invalid mpeg audio
    // header"), dozens per file; the file still plays, and the flood buries
    // real problems.
    builder.filter_module("symphonia", log::LevelFilter::Error);
    builder.parse_default_env();

    if let Some(dir) = settings::get_config_dir() {
        let path = dir.join("spotiamp.log");
        // Don't grow forever: once past ~2 MB, keep one previous file and start
        // fresh, so the log can never eat the disk.
        if std::fs::metadata(&path)
            .map(|m| m.len() > 2 * 1024 * 1024)
            .unwrap_or(false)
        {
            let _ = std::fs::rename(&path, dir.join("spotiamp.log.old"));
        }
        if let Ok(file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            builder.target(env_logger::Target::Pipe(Box::new(file)));
        }
    }
    let logger = builder.build();
    let max_level = logger.filter();
    if log::set_boxed_logger(Box::new(WatchedLogger(logger))).is_ok() {
        log::set_max_level(max_level);
    }
    log::info!(
        "Spotiamp+ {} starting",
        option_env!("CARGO_PKG_VERSION").unwrap_or("?")
    );
}

/// The logger, listening for one librespot line on the way: Spotify turning
/// a song's key down ("error audio key 0 1"), which librespot only logs.
struct WatchedLogger(env_logger::Logger);

impl log::Log for WatchedLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        self.0.enabled(metadata)
    }
    fn log(&self, record: &log::Record) {
        if record.level() == log::Level::Error && record.target().starts_with("librespot_core::audio_key") {
            let line = record.args().to_string();
            if let Some(codes) = line.strip_prefix("error audio key") {
                use std::sync::atomic::Ordering;
                // ("error audio key 0 2": the second byte is why, in hex)
                let code = codes.split_whitespace().nth(1).and_then(|c| u32::from_str_radix(c, 16).ok()).unwrap_or(0);
                LAST_KEY_CODE.store(code, Ordering::SeqCst);
                LAST_KEY_REFUSED_MS.store(now_ms(), Ordering::SeqCst);
                KEYS_REFUSED_RUN.fetch_add(1, Ordering::SeqCst);
                match code {
                    1 => KEYS_REFUSED_CODE1.fetch_add(1, Ordering::SeqCst),
                    2 => KEYS_REFUSED_CODE2.fetch_add(1, Ordering::SeqCst),
                    _ => 0,
                };
            }
        }
        self.0.log(record);
    }
    fn flush(&self) {
        self.0.flush();
    }
}

/// Record a frontend error (window.onerror / unhandled rejection) in the log —
/// a JS failure otherwise leaves the webview showing a broken page with no
/// trace of what happened.
#[tauri::command]
fn log_frontend_error(window: String, message: String) {
    log::error!("[frontend:{window}] {message}");
}

/// The running version, read from the Tauri config — so the About box never
/// drifts from the version the installer actually shipped.
#[tauri::command]
fn app_version(app: AppHandle) -> String {
    app.package_info().version.to_string()
}

/// Whether this run is controller ("free") mode — the frontend adapts its
/// transport, ticker and menus to mirror the official Spotify app.
#[tauri::command]
fn is_controller_mode() -> bool {
    settings::Settings::current().controller_mode
}

/// The user got Premium (or wants to retry the sign-in): forget controller
/// mode so the next launch goes through the normal OAuth + librespot path.
#[tauri::command]
fn leave_controller_mode() {
    settings::Settings::current_mut().controller_mode = false;
}

/// Free Mode, chosen while Spotify kept refusing the songs: the frontend
/// restarts the app right after.
#[tauri::command]
fn enter_controller_mode() {
    settings::Settings::current_mut().controller_mode = true;
    log::info!("Switching to Free Mode");
}

/// Log out of Spotify: the saved login goes, and at the next sign-in so do
/// the login window's Spotify cookies, so any account can sign in. The
/// frontend restarts the app right after.
#[tauri::command]
fn log_out() {
    if let Some(dir) = settings::get_config_dir() {
        let _ = std::fs::remove_file(dir.join("credentials.json"));
    }
    settings::Settings::current_mut().signed_out = true;
    log::info!("Logged out of Spotify");
}

/// Controller ("free") mode: no librespot session at all — the player window
/// mirrors and drives the official Spotify app via the system media session.
fn start_controller_mode(app_handle: &AppHandle) -> Result<(), StartError> {
    // The visualizer's only audio source in this mode is the system output,
    // captured via loopback — start it up front so it's ready when opened.
    loopback::start_loopback();
    // Follow the default output for local files too (the Spotify app follows
    // it by itself): the player window reopens the file on the new device.
    {
        let app = app_handle.clone();
        tauri::async_runtime::spawn(async move {
            let default_output = || {
                use cpal::traits::{DeviceTrait, HostTrait};
                cpal::default_host().default_output_device().and_then(|d| d.name().ok())
            };
            let mut last = tokio::task::spawn_blocking(default_output).await.ok().flatten();
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                let now = tokio::task::spawn_blocking(default_output).await.ok().flatten();
                if now.is_some() && now != last {
                    last = now;
                    let _ = app.emit("audioDeviceChanged", ());
                }
            }
        });
    }
    // Local files play through their own engine, Spotify or not, so a free
    // account can still play its own MP3s and FLACs. Without this every
    // local_* command failed and the file silently never played. Its
    // spectrum shows while it plays; the rest of the time the visualizer
    // records the app Free Mode follows, or the whole output (loopback.rs).
    let own_viz = Arc::new(std::sync::Mutex::new(visualizer::Visualizer::new()));
    let local = local_player::LocalPlayer::new(eq::shared(), own_viz.clone());
    loopback::set_own_player(own_viz, local.playing_flag());
    app_handle.manage(std::sync::Mutex::new(local));
    player_window::build_window(app_handle).map_err(|e| StartError::WindowCreationFailed {
        window_name: "Player".to_string(),
        e,
    })?;
    Ok(())
}

async fn start_app(app_handle: &AppHandle) -> Result<(), StartError> {
    // A free account chose controller mode on an earlier run: skip login
    // entirely (no OAuth browser tab on every launch) and start the mirror.
    if settings::Settings::current().controller_mode {
        return start_controller_mode(app_handle);
    }

    // The last run died during a librespot connect (the flag never got
    // cleared) — almost always a non-Premium account that slipped past the
    // profile check, which librespot answers by killing the process with no
    // dialog. Offer the way out instead of repeating the silent crash.
    let connect_deaths = if settings::Settings::current().pending_connect {
        let mut settings = settings::Settings::current_mut();
        settings.pending_connect = false;
        settings.connect_deaths = settings.connect_deaths.saturating_add(1);
        settings.connect_deaths
    } else {
        0
    };
    // Once can be anything: closed, restarted by an update, or the PC shut
    // down within seconds of connecting (the warning came up now and then
    // for no reason). Twice in a row is the account gate.
    if connect_deaths == 1 {
        log::warn!("The last run ended while connecting to Spotify; trying again");
    }
    if connect_deaths >= 2 {
        let use_free_mode = app_handle
            .dialog()
            .message(
                "Spotiamp+ closed unexpectedly while connecting to Spotify last time.\n\n\
                 This usually means the account doesn't have Premium, which Spotify \
                 requires for direct streaming.\n\n\
                 Start in Free Mode instead? Keep the official Spotify app playing and \
                 Spotiamp+ becomes its Winamp face. Choose \"Try again\" if you believe \
                 this account has Premium.",
            )
            .title("Spotiamp+ - Startup problem")
            .kind(tauri_plugin_dialog::MessageDialogKind::Warning)
            .buttons(tauri_plugin_dialog::MessageDialogButtons::OkCancelCustom(
                "Free Mode".to_string(),
                "Try again".to_string(),
            ))
            .blocking_show();
        if use_free_mode {
            settings::Settings::current_mut().controller_mode = true;
            return start_controller_mode(app_handle);
        }
        // fall through into the normal sign-in attempt
    }

    let session = SpotifySession::default();
    // Offline at launch (the PC just woke, the wifi is still connecting):
    // give the connection a little while before giving up.
    let mut tries = 0;
    let login = loop {
        match session.login(app_handle).await {
            Err(e) if e.is_unreachable() && tries < 5 => {
                tries += 1;
                log::warn!("Spotify isn't reachable yet ({e}); trying again in 5 s");
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            }
            other => break other,
        }
    };
    match login {
        Ok(()) => {}
        Err(SessionError::NotPremium { .. }) => {
            // A free account can't stream (librespot would exit the process on
            // connect), but it CAN mirror the official app. Explain, remember
            // the choice, and carry on in controller mode instead of dying.
            let _ = app_handle
                .dialog()
                .message(
                    "This Spotify account doesn't have Premium, which Spotify requires for \
                     apps like Spotiamp+ to stream audio directly.\n\n\
                     Spotiamp+ will start in Free Mode instead: keep the official Spotify \
                     app playing, and Spotiamp+ becomes its Winamp face — track info, \
                     seek bar and transport buttons all control it.\n\n\
                     If you get Premium later, use \"Premium sign-in\" in the right-click \
                     menu to switch to full mode.",
                )
                .title("Spotiamp+ - Free Mode")
                .kind(tauri_plugin_dialog::MessageDialogKind::Info)
                .blocking_show();
            settings::Settings::current_mut().controller_mode = true;
            return start_controller_mode(app_handle);
        }
        Err(e) => return Err(StartError::LoginFailed { e }),
    }

    let player_window =
        player_window::build_window(app_handle).map_err(|e| StartError::WindowCreationFailed {
            window_name: "Player".to_string(),
            e,
        })?;
    // The media session hangs off the player window's handle, so it can only be
    // registered once that window exists.
    #[cfg(target_os = "windows")]
    smtc_publish::init(app_handle);
    #[cfg(target_os = "windows")]
    global_keys::apply(app_handle, settings::Settings::current().player.global_hotkeys);

    let player = Arc::new(tokio::sync::Mutex::new(SpotifyPlayer::new(session)));
    app_handle.manage(player.clone());

    // Local-file player (0.7.0), sharing the Spotify path's EQ + visualizer so a
    // local track gets the same DSP and spectrum. Managed as a Mutex because its
    // command sender isn't Sync. Additive — it plays only when the UI tells it
    // to, so the librespot path is untouched.
    {
        let guard = player.lock().await;
        let local = local_player::LocalPlayer::new(guard.eq_shared(), guard.visualizer_shared());
        app_handle.manage(std::sync::Mutex::new(local));
    }

    // Forward playback events from the current player to the UI.
    let channel = player.lock().await.get_player_event_channel();
    spawn_event_forwarder(player_window.clone(), channel);

    // Watch the Spotify connection: it gets force-closed every so often
    // (os error 10054) and a librespot session can't be revived, so when it
    // drops we rebuild session + player and re-forward events — playback
    // recovers on the next play without needing an app restart.
    // Also reconnect when songs keep failing to load (see note_unavailable):
    // a session Spotify has stopped answering stays "valid" for ~40 s of
    // silence before the server finally closes it.
    {
        let player = player.clone();
        let app_handle = app_handle.clone();
        tauri::async_runtime::spawn(async move {
            let mut last_forced: Option<std::time::Instant> = None;
            let mut ticks = 0u32;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                ticks += 1;
                let stuck = FORCE_RECONNECT.swap(false, std::sync::atomic::Ordering::SeqCst)
                    && last_forced.is_none_or(|t| t.elapsed() > std::time::Duration::from_secs(60));
                // the dropped-session check stays every 10 s, as before
                let dropped = ticks.is_multiple_of(5) && player.lock().await.is_session_invalid();
                if !stuck && !dropped {
                    continue;
                }
                if stuck {
                    last_forced = Some(std::time::Instant::now());
                    log::warn!("Songs keep failing to load (Spotify not answering), reconnecting…");
                } else {
                    log::warn!("Spotify session dropped, reconnecting…");
                }
                // the window notes whether a song was playing, to carry on
                // with it once the connection is back
                let _ = app_handle.emit("spotifyDropped", ());
                let result = player.lock().await.reconnect(&app_handle).await;
                match result {
                    Ok(channel) => {
                        log::info!("Reconnected to Spotify.");
                        spawn_event_forwarder(player_window.clone(), channel);
                        let _ = app_handle.emit("spotifyReconnected", ());
                    }
                    Err(e) => log::warn!("Reconnect failed (will retry in 10s): {e:?}"),
                }
            }
        });
    }

    // Follow the system's default output: when it changes (headphones
    // unplugged or plugged back in, a Bluetooth device dropping out and
    // coming back), librespot kept writing to the old device and playback
    // went silent (issue #9). Rebuild the player there and let the window
    // pick the song up again where it was.
    {
        let player = player.clone();
        let app_handle = app_handle.clone();
        tauri::async_runtime::spawn(async move {
            let default_output = || {
                use cpal::traits::{DeviceTrait, HostTrait};
                cpal::default_host().default_output_device().and_then(|d| d.name().ok())
            };
            let mut last = tokio::task::spawn_blocking(default_output).await.ok().flatten();
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                let now = tokio::task::spawn_blocking(default_output).await.ok().flatten();
                // no output at all for the moment: wait for one to appear
                if now.is_none() || now == last {
                    continue;
                }
                log::info!("Default audio output changed ({last:?} -> {now:?}); reopening playback there");
                last = now.clone();
                let Some(window) = app_handle.get_webview_window("player") else {
                    continue;
                };
                {
                    let mut p = player.lock().await;
                    retire_event_forwarders();
                    let chosen = settings::Settings::current().player.audio_device.clone();
                    let channel = match chosen {
                        Some(_) => p.set_audio_device(chosen),
                        // "system default": the very device just seen
                        None => p.follow_default_output(now),
                    };
                    spawn_event_forwarder(window, channel);
                }
                let _ = app_handle.emit("audioDeviceChanged", ());
            }
        });
    }

    Ok(())
}

/// Quit the app. Closing it right after a connect isn't the crash the next
/// start looks out for, so that mark comes off first.
pub(crate) fn quit() -> ! {
    // windows moved in the last moment: their spots aren't saved yet
    app_window::save_positions(true);
    settings::Settings::current_mut().pending_connect = false;
    soloist::shutdown();
    std::process::exit(0);
}

/// Set when songs fail to load twice in a row within a short time; the
/// connection watcher then reconnects without waiting for Spotify to drop us.
static FORCE_RECONNECT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// When the player was last rebuilt on the same session (quality, normalize,
/// the output device), and whether the one retry that allows is used up.
static PLAYER_REBUILT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static REBUILD_RETRIED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// A player was rebuilt on the same session. librespot gives every player a
/// tokio runtime of its own, and the session's HTTP client opens connections
/// on whichever runtime asks: the old player's die with it but stay in the
/// shared pool, so the song picked up again on the new player could draw a
/// dead one ("DispatchGone"), fail to load and be skipped. Its first failure
/// now loads it again instead (the dead connection is gone by then).
pub(crate) fn note_player_rebuilt() {
    use std::sync::atomic::Ordering;
    PLAYER_REBUILT_MS.store(now_ms(), Ordering::SeqCst);
    REBUILD_RETRIED.store(false, Ordering::SeqCst);
}
/// When the last song failed to load (ms since the Unix epoch, 0 = never).
static LAST_UNAVAILABLE_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// When Spotify last turned a song's key down (ms since the Unix epoch).
static LAST_KEY_REFUSED_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Why it did, as Spotify said (undocumented; librespot #1844 gathered what
/// people saw): 2 comes after many keys asked for quickly and passes within
/// about a minute when asked again after waits; 1 comes for every song of
/// some accounts and doesn't pass. 0: not known.
static LAST_KEY_CODE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
pub(crate) static KEYS_REFUSED_CODE1: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
pub(crate) static KEYS_REFUSED_CODE2: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// Songs refused in a row (a song that plays starts it over).
static REFUSED_STREAK: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// Whether a Spotify song has played this run: refused from the very first
/// one is the account (Spotify gives newer accounts' keys to its own apps
/// only), refused after songs played is the rate limit.
static PLAYED_THIS_RUN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// For diagnostic info: song keys Spotify refused this run, and how often a
/// Spotify song started playing. Refused from the first song on, after a
/// break, is an account Spotify blocks; refused after songs played, its rate
/// limit.
pub(crate) static KEYS_REFUSED_RUN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
pub(crate) static SONGS_STARTED_RUN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// When the last refused song came; a minute later a refusal starts over.
static LAST_REFUSED_SONG_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// A song couldn't be loaded. Right after a launch Spotify sometimes stops
/// answering the requests for songs' keys ("Audio key response timeout"), and
/// librespot then skips song after song in silence. Two failures within 20 s
/// ask the watcher for a fresh session. (Two genuinely unavailable songs in a
/// row cost a needless reconnect of a second or two, at most once a minute.)
fn note_unavailable() {
    use std::sync::atomic::Ordering;
    let now = now_ms();
    let previous = LAST_UNAVAILABLE_MS.swap(now, Ordering::SeqCst);
    if previous != 0 && now.saturating_sub(previous) < 20_000 {
        LAST_UNAVAILABLE_MS.store(0, Ordering::SeqCst);
        FORCE_RECONNECT.store(true, Ordering::SeqCst);
    }
}

/// Which event forwarder is the live one. A player being replaced (device
/// switch, normalize, reconnect) still sends a last "Stopped" as it's torn
/// down; that must not reach the window, or it marks the new player stopped
/// (and a track playing through the switch came back paused).
static FORWARDER_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Silence every forwarder running now. Call just before replacing the
/// player; the new one's forwarder is spawned afterwards.
pub(crate) fn retire_event_forwarders() {
    FORWARDER_GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

/// Pump playback events from a player's channel out to the player window.
/// Ends on its own when the channel closes (e.g. when a stale player is
/// replaced during a reconnect), and goes quiet as soon as a newer forwarder
/// takes over.
pub(crate) fn spawn_event_forwarder(player_window: WebviewWindow, mut channel: PlayerEventChannel) {
    use std::sync::atomic::Ordering;
    let generation = FORWARDER_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    tauri::async_runtime::spawn(async move {
        while let Some(player_event) = channel.recv().await {
            if FORWARDER_GENERATION.load(Ordering::SeqCst) != generation {
                break;
            }
            // Spotify refused the song's key ("error audio key 0 1"). It does
            // to some accounts in every librespot app (librespot #1649), and
            // it behaves like a rate limit: it comes when keys are asked for
            // quickly and stops after a wait. Skipping on (every skip asks
            // for another key) or signing in again only kept it going; the
            // window waits and asks for the same song again (songRefused).
            if let PlayerEvent::Unavailable { track_id, .. } = &player_event
                && now_ms().saturating_sub(LAST_KEY_REFUSED_MS.load(Ordering::SeqCst)) < 15_000
            {
                if now_ms().saturating_sub(LAST_REFUSED_SONG_MS.swap(now_ms(), Ordering::SeqCst)) > 60_000 {
                    REFUSED_STREAK.store(0, Ordering::SeqCst);
                }
                let streak = REFUSED_STREAK.fetch_add(1, Ordering::SeqCst) + 1;
                log::warn!("Spotify refused this song's key ({streak} in a row); waiting before asking again");
                let uri = track_id.to_uri().unwrap_or_default();
                let played = PLAYED_THIS_RUN.load(Ordering::SeqCst);
                let code = LAST_KEY_CODE.load(Ordering::SeqCst);
                let _ = player_window.emit("songRefused", serde_json::json!({ "uri": uri, "streak": streak, "played": played, "code": code }));
                continue;
            }
            if matches!(player_event, PlayerEvent::Playing { .. }) {
                REFUSED_STREAK.store(0, Ordering::SeqCst);
                PLAYED_THIS_RUN.store(true, Ordering::SeqCst);
                SONGS_STARTED_RUN.fetch_add(1, Ordering::SeqCst);
            }
            if let PlayerEvent::Unavailable { track_id, .. } = &player_event
                && now_ms().saturating_sub(PLAYER_REBUILT_MS.load(Ordering::SeqCst)) < 20_000
                && !REBUILD_RETRIED.swap(true, Ordering::SeqCst)
            {
                log::warn!("A song didn't load right after the player was rebuilt; loading it again");
                let _ = player_window.emit("reloadAfterRebuild", track_id.to_uri().unwrap_or_default());
                continue;
            }
            if matches!(player_event, PlayerEvent::Unavailable { .. }) {
                note_unavailable();
            }
            if let Some(player_event) = SpotiampPlayerEvent::from_player_event(player_event) {
                let _ = player_window.emit("player", player_event);
            }
        }
    });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // Must be registered first: if a second copy is launched, focus the
        // existing player window instead of starting a duplicate instance.
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            if let Some(window) = app.get_webview_window("player") {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        // modern skins' pictures in the Skin Museum, read out of their files
        .register_asynchronous_uri_scheme_protocol("museumshot", museum::shot_protocol)
        .invoke_handler(tauri::generate_handler![
            get_auth_url,
            open_external,
            app_version,
            log_frontend_error,
            is_controller_mode,
            leave_controller_mode,
            enter_controller_mode,
            log_out,
            loopback::start_loopback,
            soloist::soloist_status,
            soloist::soloist_install,
            soloist::soloist_set_key,
            soloist::soloist_pair,
            soloist::soloist_cancel_pair,
            soloist::soloist_set_mode,
            soloist::show_soloist_setup,
            soloist::close_soloist_setup,
            loopback::loopback_spectrum,
            loopback::loopback_waveform,
            smtc_publish::smtc_set_track,
            smtc_publish::smtc_set_playing,
            smtc_publish::smtc_set_stopped,
            smtc::smtc_now_playing,
            smtc::smtc_cover,
            smtc::smtc_apps,
            smtc::smtc_follow_app,
            cover::local_cover,
            smtc::smtc_play,
            smtc::smtc_pause,
            smtc::smtc_next,
            smtc::smtc_previous,
            smtc::smtc_seek,
            player_window::get_track_metadata,
            player_window::song_facts,
            player_window::get_tracks_metadata,
            player_window::load_track,
            player_window::get_track_ids,
            player_window::get_user_playlists,
            player_window::search,
            player_window::get_liked_songs,
            player_window::get_radio,
            player_window::get_lyrics,
            lrclib::get_lyrics_lrclib,
            player_window::play,
            player_window::pause,
            player_window::stop,
            player_window::get_player_settings,
            player_window::set_normalization,
            player_window::set_audio_quality,
            taskbar::set_taskbar_extras,
            global_keys::set_global_hotkeys,
            taskbar::taskbar_update,
            diagnostics::copy_diagnostics,
            diagnostics::copy_text,
            portable::portable_status,
            portable::set_portable,
            whatsnew_window::show_whats_new,
            whatsnew_window::close_whats_new,
            whatsnew_window::check_whats_new,
            whatsnew_window::whats_new_keys_only,
            museum::museum_skins,
            museum::museum_apply,
            museum::museum_favorites,
            museum::museum_set_favorite,
            museum::show_museum,
            museum::close_museum,
            history::history_add,
            history::history_extend,
            history::history_recent,
            history::history_top,
            history::history_song_plays,
            history::history_clear,
            history::history_stats,
            lists::get_pinned_playlists,
            lists::set_playlist_pinned,
            player_window::get_skin,
            player_window::set_skin,
            wsz::pick_and_load_skin,
            wsz::get_custom_skin,
            wsz::apply_skin_region,
            wsz::list_bundled_skins,
            wsz::load_bundled_skin,
            player_window::set_eq,
            player_window::set_balance,
            player_window::set_volume,
            player_window::list_audio_devices,
            player_window::set_audio_device,
            lists::get_saved_lists,
            lists::save_list,
            lists::delete_list,
            lists::add_to_list,
            lists::get_loved,
            lists::set_loved,
            player_window::set_double_size,
            player_window::set_player_zoom,
            player_window::set_resume_point,
            player_window::set_windowshade,
            player_window::set_always_on_top,
            player_window::take_latest_spectrum,
            player_window::take_latest_waveform,
            player_window::seek,
            player_window::set_playlist_window_visible,
            playlist_window::get_playlist_settings,
            playlist_window::set_free_uris,
            playlist_window::set_free_queue,
            webapi::free_queue,
            webapi::free_queue_sign_in,
            webapi::free_queue_sign_out,
            modern_window::modern_skin,
            museum::museum_apply_modern,
            modern_window::modern_skin_file,
            modern_window::wasabi_text_paint,
            modern_window::wasabi_text_font,
            modern_window::wasabi_text_face,
            modern_window::winamp_pe_paint,
            modern_window::winamp_line_paint,
            modern_window::winamp_ml_paint,
            modern_window::winamp_ml_measure,
            modern_window::pick_modern_skin,
            modern_window::wear_modern_skin,
            modern_window::leave_modern_skin,
            modern_window::modern_ready,
            modern_window::modern_set_region,
            modern_window::modern_window_rects,
            modern_window::modern_app_windows,
            modern_window::modern_move_app_windows,
            modern_window::modern_main_rect,
            modern_window::modern_set_slots,
            modern_window::modern_embedded,
            modern_window::modern_set_look,
            modern_window::modern_look,
            modern_window::modern_screens,
            modern_window::modern_player_spot,
            playlist_window::set_uris,
            playlist_window::set_playlist_inner_size,
            app_window::set_window_inner_size,
            app_window::dock_drag_to,
            app_window::get_window_inner_size,
            app_window::windows_to_reopen,
            app_window::set_ui_scale,
            app_window::get_ui_scale,
            local_player::local_load,
            local_player::local_set_volume,
            local_player::local_set_balance,
            local_player::local_play,
            local_player::local_pause,
            local_player::local_stop,
            local_player::local_seek,
            local_player::local_position,
            local_player::local_duration,
            local_player::local_is_playing,
            local_player::local_take_events,
            local_player::local_pick_files,
            local_player::local_pick_folder,
            local_player::local_reveal,
            local_player::local_metadata,
            local_library::local_library,
            radio_guide::radio_search,
            radio_guide::radio_popular,
            radio_guide::radio_stations,
            radio_guide::radio_remember,
            radio_guide::radio_forget,
            radio_guide::radio_unplayable,
            radio_guide::radio_home_country,
            lastfm::lastfm_status,
            lastfm::lastfm_connect,
            lastfm::lastfm_disconnect,
            lastfm::lastfm_set_scrobbling,
            lastfm::lastfm_set_love,
            lastfm::lastfm_now_playing,
            lastfm::lastfm_scrobble,
            local_library::local_library_add_folder,
            local_library::local_library_remove_folder,
            library_window::set_library_window_visible,
            visualizer_window::set_visualizer_window_visible,
            eq_window::set_eq_window_visible,
            eq_window::get_eq,
            eq_window::eq_track,
            eq_window::eq_set_auto,
            eq_window::eq_auto_save,
            eq_window::eq_auto_delete,
            eqf::import_eqf,
            eqf::export_eqf,
            lyrics_window::set_lyrics_window_visible,
            art_window::set_art_window_visible,
            stats_window::set_stats_window_visible,
            m3u::m3u_open,
            m3u::m3u_save,
            osd::osd_show,
            osd::osd_current,
            osd::osd_hide,
            osd::set_osd,
            mascot::mascot_show,
            mascot::mascot_settings,
            mascot::mascot_set,
            mascot::mascot_drag,
            mascot::mascot_bubble,
            mascot::mascot_room,
            mascot::mascot_hosts,
            mascot::mascot_visit,
            milkdrop::milkdrop_available,
            milkdrop::milkdrop_start,
            milkdrop::milkdrop_resize,
            milkdrop::milkdrop_stop,
            milkdrop::milkdrop_step,
            milkdrop::milkdrop_status,
            milkdrop::milkdrop_snapshot,
            milkdrop::milkdrop_cursor,
            milkdrop::milkdrop_lock,
            milkdrop::milkdrop_bar,
            milkdrop::milkdrop_list,
            milkdrop::milkdrop_play,
            milkdrop::milkdrop_only,
            milkdrop::milkdrop_timing,
            milkdrop::milkdrop_hide,
            milkdrop::milkdrop_open_folder,
            milkdrop::milkdrop_overlay,
            capture::capture_window_png,
            discord::set_discord_activity,
            discord::clear_discord_activity,
        ])
        .setup(|app| {
            // Soloist's background player, if Soloist mode was left on
            soloist::init(app.handle());
            let app_handle = app.handle().clone();
            app_handle.listen("playerWindow", move |event| {
                match serde_json::from_str::<PlayerWindowEvent>(event.payload()) {
                    Ok(e) => match e {
                        PlayerWindowEvent::CloseRequested => quit(),
                        PlayerWindowEvent::DragStarted | PlayerWindowEvent::DragEnded => {}
                    },
                    Err(e) => log::debug!(
                        "Could not deserialize playlistWindow event: '{:?}' ({e:?}) - ignoring",
                        event.payload()
                    ),
                }
            });
            tauri::async_runtime::spawn(async move {
                if let Err(e) = start_app(&app_handle).await {
                    let is_cancelled = matches!(
                        &e,
                        StartError::LoginFailed {
                            e: SessionError::TokenExchangeFailure {
                                e: OAuthError::Cancelled
                            }
                        }
                    );
                    let offline = matches!(&e, StartError::LoginFailed { e } if e.is_unreachable());
                    if is_cancelled {
                        log::info!("Login cancelled by user");
                    } else if offline {
                        log::error!("Failed to start ({e:?})");
                        let _ = app_handle
                            .dialog()
                            .message(
                                "Spotiamp+ couldn't reach Spotify. Check your internet connection, \
                                 then open Spotiamp+ again. You're still signed in.",
                            )
                            .title("Spotiamp+ - No connection")
                            .kind(tauri_plugin_dialog::MessageDialogKind::Warning)
                            .blocking_show();
                    } else {
                        log::error!("Failed to start ({e:?})");
                        let _ = app_handle
                            .dialog()
                            .message(format!("{e}"))
                            .title("Spotiamp+ - Startup Error")
                            .kind(tauri_plugin_dialog::MessageDialogKind::Error)
                            .blocking_show();
                    }
                    std::process::exit(1);
                }
            });

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building the application")
        .run(|_app_handle, event| {
            if let tauri::RunEvent::ExitRequested { api, .. } = event {
                api.prevent_exit();
            }
        });
}
