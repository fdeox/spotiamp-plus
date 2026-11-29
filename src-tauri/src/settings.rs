use std::{
    collections::hash_map::DefaultHasher,
    fs::{File, create_dir_all},
    hash::{Hash, Hasher},
    io::{BufReader, Write},
    ops::{Deref, DerefMut},
    path::{Path, PathBuf},
    sync::{OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard},
};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use tauri::LogicalPosition;

pub fn get_config_dir() -> Option<PathBuf> {
    // A folder of its own instead (the smoke test's copy): a test run then
    // never touches the user's settings, history or skin.
    // Portable mode (portable.rs): the data folder next to the app.
    let path = std::env::var_os("SPOTIAMP_CONFIG_DIR").map(PathBuf::from).or_else(crate::portable::data_dir).or_else(|| {
        ProjectDirs::from("org.darkbits", "", "spotiamp").map(|pd| pd.config_dir().to_path_buf())
    });
    if let Some(path) = path.clone()
        && let Err(e) = create_dir_all(path)
    {
        log::error!("Could not create path: {:?}", e);
    }
    path
}
fn get_settings_file_path() -> PathBuf {
    get_config_dir()
        .expect("a config directory")
        .join("settings.yaml")
}

/// The whole file written next to it, then put in its place in one step: a
/// crash or a kill mid-write leaves the old file whole, never half a new one
/// (which the next start couldn't read). If the swap is refused (something
/// holding the file open), it's written over the old way.
fn write_whole(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("yaml.tmp");
    let swapped = File::create(&tmp)
        .and_then(|mut f| f.write_all(bytes))
        .and_then(|()| std::fs::rename(&tmp, path));
    if swapped.is_ok() {
        return Ok(());
    }
    let _ = std::fs::remove_file(&tmp);
    std::fs::write(path, bytes).map_err(|e| format!("Could not write the file ({e:?})"))
}

/// A settings file that's there but can't be read (cut short, edited by
/// hand) is copied aside before the defaults are saved over it, so what was
/// in it isn't lost for good: settings.unreadable-<when>.yaml.
fn keep_aside(path: &Path) -> Option<PathBuf> {
    let when = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let aside = path.with_file_name(format!("settings.unreadable-{when}.yaml"));
    match std::fs::copy(path, &aside) {
        Ok(_) => {
            log::warn!("The settings that couldn't be read are kept in {aside:?}");
            Some(aside)
        }
        Err(e) => {
            log::warn!("Couldn't keep the unreadable settings aside ({e})");
            None
        }
    }
}

/// The settings file as it was at launch. Going back to an older version
/// dropped what newer ones save (loved songs, favourite skins…) the moment it
/// saved; what this version doesn't know is now written back as it was.
static AS_FOUND: OnceLock<serde_yaml::Value> = OnceLock::new();

/// Put every key of `found` that `ours` lacks into it, at any depth of
/// nested maps; a list is ours as a whole. (Every field this version knows is
/// always written, so a missing key is one it doesn't know. A map whose keys
/// are data, where taking one out means something, would need care here:
/// the settings have none, they keep such things in lists.)
fn keep_unknown(ours: &mut serde_yaml::Value, found: &serde_yaml::Value) {
    if let (Some(ours), Some(found)) = (ours.as_mapping_mut(), found.as_mapping()) {
        for (key, theirs) in found {
            match ours.get_mut(key) {
                Some(mine) => keep_unknown(mine, theirs),
                None => {
                    ours.insert(key.clone(), theirs.clone());
                }
            }
        }
    }
}

/// A line in the log on the first save and then at most every ten minutes,
/// with the count: the log shows the settings being kept.
fn note_saved() {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static NOTED: Mutex<(Option<Instant>, u32)> = Mutex::new((None, 0));
    let Ok(mut noted) = NOTED.lock() else { return };
    noted.1 += 1;
    if noted.0.is_none_or(|at| at.elapsed() >= Duration::from_secs(600)) {
        log::info!("Settings saved ({} times so far)", noted.1);
        noted.0 = Some(Instant::now());
    }
}

pub struct AutoSavingSettings<'a> {
    inner: RwLockWriteGuard<'a, Settings>,
    hash_before: u64,
}

impl<'a> AutoSavingSettings<'a> {
    fn new(inner: &'a RwLock<Settings>) -> Self {
        let inner = inner.write().unwrap();
        AutoSavingSettings {
            hash_before: inner.get_hash(),
            inner,
        }
    }
}

impl Deref for AutoSavingSettings<'_> {
    type Target = Settings;

    fn deref(&self) -> &Settings {
        &self.inner
    }
}

impl DerefMut for AutoSavingSettings<'_> {
    fn deref_mut(&mut self) -> &mut Settings {
        &mut self.inner
    }
}

impl Drop for AutoSavingSettings<'_> {
    fn drop(&mut self) {
        if self.hash_before != self.inner.get_hash() {
            self.inner.save()
        }
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, Hash)]
pub struct OuterWindowPosition {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Hash)]
pub struct InnerWindowSize {
    pub width: u32,
    pub height: u32,
}

impl Default for InnerWindowSize {
    fn default() -> Self {
        Self {
            width: 275,
            height: 116,
        }
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, Hash)]
pub struct WindowState {
    pub outer_position: Option<OuterWindowPosition>,
    pub inner_size: Option<InnerWindowSize>,
    /// Whether this on-demand window was open when last used, so it can be
    /// reopened on the next launch. `serde(default)` keeps older files loading.
    #[serde(default)]
    pub visible: bool,
}

impl WindowState {
    pub fn get_position(&self) -> Option<LogicalPosition<i32>> {
        self.outer_position
            .as_ref()
            .map(|pos| LogicalPosition::new(pos.x, pos.y))
    }

    pub fn set_position(&mut self, position: LogicalPosition<i32>) {
        self.outer_position = Some(OuterWindowPosition {
            x: position.x,
            y: position.y,
        });
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, Hash)]
pub struct PlaylistSettings {
    pub window_state: WindowState,
    pub uris: Vec<String>,
    /// Free Mode's own list: its local files and radio stations ("local:…"),
    /// kept apart so the Premium list stays as it was.
    #[serde(default)]
    pub free_uris: Vec<String>,
    /// Free Mode shows the Spotify app's queue while the app plays (webapi.rs).
    #[serde(default)]
    pub free_queue: bool,
    /// Apps Free Mode leaves alone (their media session app ids), unticked
    /// under Follow apps: their songs, covers and sound (smtc.rs).
    #[serde(default)]
    pub free_ignored_apps: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Hash)]
pub struct PlayerSettings {
    pub window_state: WindowState,
    pub double_size_active: bool,
    pub volume: u16,
    pub show_playlist: bool,
    /// Name of the chosen audio output device, or None for the system default.
    /// `serde(default)` keeps older settings files (without this field) loading.
    #[serde(default)]
    pub audio_device: Option<String>,
    /// Classic Winamp windowshade: the player collapses to a single title bar.
    /// `serde(default)` keeps older settings files loading (defaults to off).
    #[serde(default)]
    pub windowshade_active: bool,
    /// Keep every Spotiamp+ window above other applications.
    #[serde(default)]
    pub always_on_top: bool,
    /// Winamp's global hotkeys (Ctrl+Alt+Insert and friends, global_keys.rs).
    #[serde(default)]
    pub global_hotkeys: bool,
    /// Player scale as a percentage (100 = 1x, 150, 200 = double size, 300).
    /// `Option`/`serde(default)` so old files load; `None` means "fall back to
    /// `double_size_active`". Stored as an int because `f32` isn't `Hash` (and
    /// this struct derives `Hash` for change-detection).
    #[serde(default)]
    pub player_zoom_pct: Option<u16>,
    /// Whether the EQ window was open, so it reopens on launch (and the docked
    /// playlist keeps its position). `serde(default)` keeps old files loading.
    #[serde(default)]
    pub show_eq: bool,
    /// Where playback was at the last exit, so the next launch can cue it.
    #[serde(default)]
    pub resume: Option<ResumePoint>,
    /// Scale for every window as a percentage (100, 150, 200, 300), None = 100.
    /// A new field on purpose: `player_zoom_pct` may still hold a value from
    /// the pulled 0.7.1 player-only zoom, which shouldn't suddenly apply.
    #[serde(default)]
    pub ui_scale_pct: Option<u16>,
    /// Even out loudness between tracks (librespot's normalisation, the same
    /// as Spotify's own "Normalize volume" setting). Off by default.
    #[serde(default)]
    pub normalize: bool,
    /// Taskbar extras: song title on the taskbar button, progress across it,
    /// and prev/play/next under its thumbnail (taskbar.rs). Opt-in.
    #[serde(default)]
    pub taskbar_extras: bool,
    /// On-screen display: the song, with its cover, for a few seconds in the
    /// screen's corner when it changes (osd.rs). Opt-in.
    #[serde(default)]
    pub osd: bool,
    /// The llama sitting on the player (mascot.rs). None = never switched,
    /// which counts as on.
    #[serde(default)]
    pub mascot: Option<bool>,
    /// The llama's height in px at 1x (48, 56 or 64); None = 56.
    #[serde(default)]
    pub mascot_size: Option<u16>,
    /// Where on the player's top edge it sits: px (at 1x) from the right end,
    /// set by dragging it; None = the default spot.
    #[serde(default)]
    pub mascot_inset: Option<u16>,
    /// The equalizer: it used to start flat on every launch.
    #[serde(default)]
    pub eq: EqSettings,
    /// The volume curve `volume` was set under: 0 in files from before
    /// 0.7.6 (cubic), 2 since (square, sink::volume_amplitude). An old
    /// volume is converted on loading, so it plays as loud as before.
    #[serde(default)]
    pub volume_curve: u8,
    /// Spotify's streaming quality in kbps (96, 160 or 320); None = 320.
    /// Some Premium plans don't stream 320, and songs then fail to load.
    #[serde(default)]
    pub quality: Option<u16>,
}

impl PlayerSettings {
    /// The streaming quality in kbps: 96, 160 or 320.
    pub fn quality_kbps(&self) -> u16 {
        match self.quality {
            Some(96) => 96,
            Some(160) => 160,
            _ => 320,
        }
    }

    fn convert_old_volume(&mut self) {
        if self.volume_curve < 2 {
            self.volume = crate::sink::volume_from_cubic(self.volume);
            self.volume_curve = 2;
        }
    }
}

/// An EQ curve in whole dB (the sliders move in 1 dB steps), -12..+12.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Hash)]
pub struct EqCurve {
    pub preamp: i8,
    pub bands: [i8; 10],
}

#[derive(Debug, Clone, Serialize, Deserialize, Hash)]
pub struct EqSettings {
    pub enabled: bool,
    /// The curve set by hand: what plays when no auto-load preset applies.
    pub curve: EqCurve,
    /// AUTO (Winamp's): a song's own preset, else its artist's, loads when it
    /// starts.
    #[serde(default)]
    pub auto: bool,
    /// Auto-load presets, keyed "song:<uri or local path>" / "artist:<name>".
    /// A Vec, not a map, so the settings stay `Hash`.
    #[serde(default)]
    pub presets: Vec<(String, EqCurve)>,
}

impl Default for EqSettings {
    fn default() -> Self {
        Self { enabled: true, curve: EqCurve::default(), auto: false, presets: Vec::new() }
    }
}

/// A Spotify track and position to pick up from on the next launch.
#[derive(Debug, Clone, Serialize, Deserialize, Hash)]
pub struct ResumePoint {
    pub uri: String,
    /// 1-based playlist row, to find the right one when a track is listed twice.
    pub index: u32,
    pub position_ms: u32,
}

impl Default for PlayerSettings {
    fn default() -> Self {
        Self {
            window_state: Default::default(),
            double_size_active: Default::default(),
            volume: 80,
            show_playlist: true,
            audio_device: None,
            windowshade_active: false,
            always_on_top: false,
            global_hotkeys: false,
            player_zoom_pct: None,
            show_eq: false,
            resume: None,
            ui_scale_pct: None,
            normalize: false,
            taskbar_extras: false,
            osd: false,
            mascot: None,
            mascot_size: None,
            mascot_inset: None,
            eq: EqSettings::default(),
            volume_curve: 2,
            quality: None,
        }
    }
}

/// A user-named list of track URIs, saved inside Spotiamp+ (not on Spotify).
#[derive(Debug, Clone, Serialize, Deserialize, Hash)]
pub struct SavedList {
    pub name: String,
    pub uris: Vec<String>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, Hash)]
pub struct Settings {
    pub player: PlayerSettings,
    pub playlist: PlaylistSettings,
    /// Active skin name ("" / "classic" = the default base-2.91 set).
    #[serde(default)]
    pub skin: String,
    /// App-local named lists (Winamp-style playlists kept in the app).
    #[serde(default)]
    pub saved_lists: Vec<SavedList>,
    /// Spotify playlists pinned to the top of the Library (uris, in order).
    #[serde(default)]
    pub pinned_playlists: Vec<String>,
    /// Songs loved in Spotiamp+ (♡, the F key): Spotify track uris, oldest
    /// first. Kept in the app; Spotify's own Liked Songs can't be written to.
    #[serde(default)]
    pub loved: Vec<String>,
    /// Skins starred (★) in the Skin Museum, oldest first, kept whole so the
    /// Favorites tab shows them without asking the museum again.
    #[serde(default)]
    pub favorite_skins: Vec<crate::museum::MuseumSkin>,
    /// Controller ("free") mode: instead of streaming through librespot —
    /// which a non-Premium account can't do — Spotiamp+ mirrors and drives
    /// the official Spotify app through the Windows media session. Persisted
    /// so a free account isn't sent through OAuth again on every launch.
    #[serde(default)]
    pub controller_mode: bool,
    /// Spotify songs play through Spotify Soloist (soloist.rs) instead of
    /// librespot, for accounts Spotify refuses librespot the song keys of.
    #[serde(default)]
    pub soloist_mode: bool,
    /// Crash backstop: set just before a librespot connect and cleared a
    /// little after it survives. librespot kills the whole process (exit(1),
    /// no dialog) when it learns mid-session that an account can't stream,
    /// so if this flag is still set at the next startup, the last run died
    /// during connect — almost always a non-Premium account that slipped
    /// past the profile check — and the user gets offered Free Mode instead
    /// of an endless silent-crash loop.
    #[serde(default)]
    pub pending_connect: bool,
    /// How many runs in a row ended with `pending_connect` still set. One can
    /// be anything (closed or restarted within seconds of connecting); only
    /// two in a row mean the account gate, so only then is Free Mode offered.
    #[serde(default)]
    pub connect_deaths: u8,
    /// Logged out (the menu's Log out): the next sign-in starts from a clean slate,
    /// the login window's Spotify cookies gone, so any account can sign in.
    #[serde(default)]
    pub signed_out: bool,
    /// The modern skin worn (a file in config/modern-skins, modern_window.rs);
    /// None: the classic look, with `skin` as it was.
    #[serde(default)]
    pub modern_skin: Option<String>,
    /// Remembered geometry for the on-demand windows (library / visualizer /
    /// lyrics / eq), keyed by window label — so reopening one brings it back
    /// where and how it was left. Player and playlist keep their own fields
    /// above; this covers the rest without a struct each. A Vec, not a HashMap,
    /// because Settings derives Hash (used to detect changes for auto-save) and
    /// HashMap isn't Hash; there are only a handful of windows.
    #[serde(default)]
    pub windows: Vec<(String, WindowState)>,
    /// The version whose "What's new" was last shown, so it opens once after
    /// each update (whatsnew_window.rs).
    #[serde(default)]
    pub last_seen_version: Option<String>,
    /// The music folders of the Library's Local Media (local_library.rs).
    #[serde(default)]
    pub local_folders: Vec<String>,
    /// Radio stations that played here, newest first (radio_guide.rs).
    #[serde(default)]
    pub radio_stations: Vec<crate::radio_guide::Station>,
    /// Stations whose server turned us away (not found, bad request): left
    /// out of the guide from then on (radio_guide.rs).
    #[serde(default)]
    pub radio_unplayable: Vec<String>,
}

impl Settings {
    fn window(&self, label: &str) -> Option<&WindowState> {
        self.windows.iter().find(|(l, _)| l == label).map(|(_, w)| w)
    }
    fn window_mut(&mut self, label: &str) -> &mut WindowState {
        if let Some(i) = self.windows.iter().position(|(l, _)| l == label) {
            &mut self.windows[i].1
        } else {
            self.windows.push((label.to_string(), WindowState::default()));
            &mut self.windows.last_mut().unwrap().1
        }
    }
    /// Restore a remembered position for `label`, or None if never saved.
    pub fn window_position(&self, label: &str) -> Option<LogicalPosition<i32>> {
        self.window(label).and_then(|w| w.get_position())
    }
    /// Restore a remembered inner size for `label`, or None if never saved.
    pub fn window_inner_size(&self, label: &str) -> Option<InnerWindowSize> {
        self.window(label).and_then(|w| w.inner_size.clone())
    }
    pub fn set_window_position(&mut self, label: &str, position: LogicalPosition<i32>) {
        self.window_mut(label).set_position(position);
    }
    pub fn set_window_inner_size(&mut self, label: &str, size: InnerWindowSize) {
        self.window_mut(label).inner_size = Some(size);
    }
    /// Remember whether an on-demand window is open, so launch can reopen it.
    pub fn set_window_visible(&mut self, label: &str, visible: bool) {
        self.window_mut(label).visible = visible;
    }
    /// Labels of the on-demand windows that were open when last used.
    pub fn open_windows(&self) -> Vec<String> {
        self.windows
            .iter()
            .filter(|(_, w)| w.visible)
            .map(|(label, _)| label.clone())
            .collect()
    }
    fn _current() -> &'static RwLock<Settings> {
        static MEM: OnceLock<RwLock<Settings>> = OnceLock::new();
        MEM.get_or_init(|| RwLock::new(Settings::load()))
    }

    pub fn current_mut<'a>() -> AutoSavingSettings<'a> {
        AutoSavingSettings::new(Self::_current())
    }

    pub fn current<'a>() -> RwLockReadGuard<'a, Settings> {
        Self::_current().read().unwrap()
    }

    fn load() -> Settings {
        let settings_file_path = get_settings_file_path();
        log::info!("Loading settings from '{settings_file_path:?}'");
        let mut settings: Result<Settings, String> = File::open(settings_file_path.clone())
            .map_err(|e| format!("Could not open file ({e:?}"))
            .and_then(|f| {
                serde_yaml::from_reader(BufReader::new(f))
                    .map_err(|e| format!("Could not deserialize file ({e:?})"))
            });

        if let Err(e) = &mut settings {
            log::warn!("Could not load settings ({settings_file_path:?}): {e:}");
            if settings_file_path.exists() {
                keep_aside(&settings_file_path);
            }
        }
        //TODO: Check if the error is something else than file not found and log
        //eprintln!("Failed to load config ({err}), falling back to default settings");
        let mut settings = settings.unwrap_or_else(|e| {
            log::info!("Could not load a settings file ({e:?}, creating a new one");
            // start with an empty playlist (was a hardcoded "One More Time" demo track)
            Settings::default()
        });
        settings.player.convert_old_volume();
        // the file as it was, for what a newer version put in it
        if let Some(found) = std::fs::read_to_string(&settings_file_path)
            .ok()
            .and_then(|text| serde_yaml::from_str::<serde_yaml::Value>(&text).ok())
        {
            let _ = AS_FOUND.set(found);
        }
        settings
    }

    /// The settings as YAML, with whatever a newer version saved that this
    /// one doesn't know kept as it was.
    fn to_yaml(&self) -> Result<String, String> {
        let mut value = serde_yaml::to_value(self).map_err(|e| format!("Could not serialize ({e:?})"))?;
        if let Some(found) = AS_FOUND.get() {
            keep_unknown(&mut value, found);
        }
        serde_yaml::to_string(&value).map_err(|e| format!("Could not serialize ({e:?})"))
    }

    fn save(&self) {
        let settings_file_path = get_settings_file_path();
        if let Err(e) = self
            .to_yaml()
            .and_then(|text| write_whole(&settings_file_path, text.as_bytes()))
        {
            log::error!("Failed to save settings: {:?}", e);
        } else {
            log::debug!("Settings saved");
            note_saved();
        }
    }

    fn get_hash(&self) -> u64 {
        let hasher = &mut DefaultHasher::new();
        self.hash(hasher);
        hasher.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a newer version saved stays, at the top and nested; what this
    /// version knows is its own.
    #[test]
    fn a_newer_versions_settings_are_kept() {
        let found: serde_yaml::Value = serde_yaml::from_str(
            "skin: old\nfuture_list: [1, 2]\nplayer:\n  volume: 10\n  future_flag: true\nresume: null\n",
        )
        .unwrap();
        let settings = Settings { skin: "amber".into(), ..Default::default() };
        let mut ours = serde_yaml::to_value(&settings).unwrap();
        keep_unknown(&mut ours, &found);
        let back: Settings = serde_yaml::from_value(ours.clone()).unwrap();
        assert_eq!(back.skin, "amber");
        assert_eq!(back.player.volume, settings.player.volume);
        assert_eq!(ours["future_list"], serde_yaml::from_str::<serde_yaml::Value>("[1, 2]").unwrap());
        assert_eq!(ours["player"]["future_flag"], serde_yaml::Value::Bool(true));
    }

    /// Saved whole (and again over it), no leftovers; an unreadable file is
    /// copied aside as it was.
    #[test]
    fn saved_whole_and_unreadable_kept_aside() {
        let dir = std::env::temp_dir().join(format!("spotiamp-settings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.yaml");
        write_whole(&path, b"volume: 1").unwrap();
        write_whole(&path, b"volume: 2").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"volume: 2");
        assert!(!path.with_extension("yaml.tmp").exists());

        std::fs::write(&path, b"player: [cut sh").unwrap();
        let aside = keep_aside(&path).unwrap();
        assert!(aside.file_name().unwrap().to_string_lossy().starts_with("settings.unreadable-"));
        assert_eq!(std::fs::read(&aside).unwrap(), b"player: [cut sh");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
