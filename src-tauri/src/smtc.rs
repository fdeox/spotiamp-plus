//! Controller ("free") mode bridge to the Windows media session (SMTC).
//!
//! librespot cannot serve non-Premium accounts at all — the server's
//! ProductInfo packet makes it call exit(1) the moment a session connects —
//! so this mode never opens a librespot session. Instead it reads what the
//! official Spotify app is playing and drives its transport through the same
//! system media session that the volume-overlay media keys use. No Premium
//! required, because Spotiamp+ isn't the one streaming.
//!
//! Every call is best-effort: if there is no session (Spotify closed, or a
//! non-Windows build) the commands report "nothing playing" or false rather
//! than erroring, and the UI shows an idle player.

use serde::Serialize;

#[derive(Debug, Clone, Serialize, Default)]
pub struct NowPlaying {
    /// False when no media session exists at all (e.g. Spotify isn't running).
    pub available: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub playing: bool,
}

/// The cover the Spotify app gives its session, with the song it was read
/// alongside: the app can name a new song a moment before its picture.
#[derive(Debug, Clone, Serialize, Default)]
pub struct Cover {
    pub title: String,
    pub artist: String,
    /// A data: URL of the picture, empty when there's none.
    pub data_url: String,
}

/// The app Free Mode follows right now (its media session's app id), for the
/// visualizer to record that app alone (app_audio.rs).
static FOLLOWED: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn set_followed(id: Option<String>) {
    if let Ok(mut followed) = FOLLOWED.lock() {
        *followed = id;
    }
}

/// The app Free Mode is following, if any.
pub fn followed_app() -> Option<String> {
    FOLLOWED.lock().ok().and_then(|f| f.clone())
}

/// The apps unticked under Follow apps (Settings, by app id).
fn left_alone() -> Vec<String> {
    crate::settings::Settings::current().playlist.free_ignored_apps.clone()
}

fn is_left_alone(list: &[String], id: &str) -> bool {
    list.iter().any(|i| i.eq_ignore_ascii_case(id))
}

/// A name to show for an app id. Windows names a media session's app by its
/// id: the exe for most programs ("Spotify.exe", "chrome"), sometimes with a
/// suffix ("Brave.EMH5..."), a Store app's "family!entry", or a hash (Firefox).
pub fn app_name(id: &str) -> String {
    let base = id.rsplit(['\\', '/', '!']).next().unwrap_or(id);
    let base = base.strip_suffix(".exe").or_else(|| base.strip_suffix(".EXE")).unwrap_or(base);
    let first = base.split('.').next().unwrap_or(base);
    let known = match first.to_lowercase().as_str() {
        "308046b0af4a39cb" | "firefox" => "Firefox",
        "msedge" => "Microsoft Edge",
        "chrome" => "Google Chrome",
        "spotify" => "Spotify",
        "brave" => "Brave",
        "opera" => "Opera",
        "vlc" => "VLC",
        "wacup" => "WACUP",
        "winamp" => "Winamp",
        "foobar2000" => "foobar2000",
        "microsoft" | "zunemusic" => "Media Player",
        _ => "",
    };
    if !known.is_empty() {
        return known.into();
    }
    // a Store app: the name Windows shows for it (its entry is often just
    // "App": Apple Music, WhatsApp...)
    if let Some(name) = store_name(id) {
        return name;
    }
    let first = match id.split_once('!') {
        // no name from Windows: the package's ("AppleInc.AppleMusicWin_..." -> AppleMusicWin)
        Some((family, _)) if first.eq_ignore_ascii_case("app") => {
            let package = family.rsplit_once('_').map_or(family, |(name, _)| name);
            package.rsplit('.').next().unwrap_or(package)
        }
        _ => first,
    };
    let mut chars = first.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => id.to_string(),
    }
}

#[cfg(target_os = "windows")]
fn store_name(id: &str) -> Option<String> {
    use windows::core::HSTRING;
    if !id.contains('!') {
        return None;
    }
    let info = windows::ApplicationModel::AppInfo::GetFromAppUserModelId(&HSTRING::from(id)).ok()?;
    let name = info.DisplayInfo().ok()?.DisplayName().ok()?.to_string();
    let name = name.trim();
    (!name.is_empty() && !name.starts_with("ms-resource:")).then(|| name.to_string())
}

#[cfg(not(target_os = "windows"))]
fn store_name(_id: &str) -> Option<String> {
    None
}

#[derive(Debug, Clone, Serialize)]
pub struct App {
    pub id: String,
    pub name: String,
    pub followed: bool,
    pub playing: bool,
}

/// The Follow apps menu: the apps holding a media session now, and the ones
/// unticked earlier (so they can be ticked again while they're closed).
#[tauri::command]
pub async fn smtc_apps() -> Vec<App> {
    let now = tauri::async_runtime::spawn_blocking(imp::apps).await.unwrap_or_default();
    let left_alone = left_alone();
    let mut apps: Vec<App> = Vec::new();
    for (id, playing) in now {
        if id.is_empty() || apps.iter().any(|a| a.id.eq_ignore_ascii_case(&id)) {
            continue;
        }
        apps.push(App { name: app_name(&id), followed: !is_left_alone(&left_alone, &id), playing, id });
    }
    for id in left_alone {
        if !apps.iter().any(|a| a.id.eq_ignore_ascii_case(&id)) {
            apps.push(App { name: app_name(&id), followed: false, playing: false, id });
        }
    }
    apps
}

/// Tick or untick an app under Follow apps.
#[tauri::command]
pub fn smtc_follow_app(id: String, follow: bool) {
    let mut settings = crate::settings::Settings::current_mut();
    let list = &mut settings.playlist.free_ignored_apps;
    list.retain(|i| !i.eq_ignore_ascii_case(&id));
    if !follow {
        list.push(id);
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use super::{Cover, NowPlaying};
    use base64::Engine;
    use windows::Storage::Streams::DataReader;
    use windows::Media::Control::{
        GlobalSystemMediaTransportControlsSession as MediaSession,
        GlobalSystemMediaTransportControlsSessionManager as Manager,
        GlobalSystemMediaTransportControlsSessionPlaybackStatus as PlaybackStatus,
    };

    fn id_of(session: &MediaSession) -> String {
        session.SourceAppUserModelId().map(|id| id.to_string()).unwrap_or_default()
    }

    fn is_playing(session: &MediaSession) -> bool {
        session
            .GetPlaybackInfo()
            .and_then(|info| info.PlaybackStatus())
            .map(|status| status == PlaybackStatus::Playing)
            .unwrap_or(false)
    }

    fn all_sessions(manager: &Manager) -> Vec<MediaSession> {
        manager.GetSessions().map(|list| list.into_iter().collect()).unwrap_or_default()
    }

    /// The session Free Mode follows. Spotify's comes first when several apps
    /// hold one (a browser playing a video would otherwise win "current"),
    /// then whatever Windows considers current, then any app that's playing.
    /// Apps unticked under Follow apps are passed over every time.
    fn session() -> Option<MediaSession> {
        let manager = Manager::RequestAsync().ok()?.join().ok()?;
        let left_alone = super::left_alone();
        let followed = |s: &MediaSession| !super::is_left_alone(&left_alone, &id_of(s));
        let sessions = all_sessions(&manager);
        let pick = sessions
            .iter()
            .find(|s| id_of(s).to_lowercase().contains("spotify") && followed(s))
            .cloned()
            .or_else(|| manager.GetCurrentSession().ok().filter(|s| followed(s)))
            .or_else(|| sessions.iter().find(|s| followed(s) && is_playing(s)).cloned())
            .or_else(|| sessions.iter().find(|s| followed(s)).cloned());
        super::set_followed(pick.as_ref().map(id_of));
        pick
    }

    /// Every app holding a media session now, for the Follow apps menu.
    pub fn apps() -> Vec<(String, bool)> {
        let Some(manager) = Manager::RequestAsync().ok().and_then(|op| op.join().ok()) else {
            return Vec::new();
        };
        all_sessions(&manager).iter().map(|s| (id_of(s), is_playing(s))).collect()
    }

    pub fn now_playing() -> NowPlaying {
        let Some(session) = session() else {
            return NowPlaying::default();
        };
        let mut out = NowPlaying {
            available: true,
            ..Default::default()
        };
        if let Ok(operation) = session.TryGetMediaPropertiesAsync()
            && let Ok(props) = operation.join()
        {
            out.title = props.Title().map(|s| s.to_string()).unwrap_or_default();
            out.artist = props.Artist().map(|s| s.to_string()).unwrap_or_default();
            out.album = props
                .AlbumTitle()
                .map(|s| s.to_string())
                .unwrap_or_default();
        }
        if let Ok(info) = session.GetPlaybackInfo() {
            out.playing = info
                .PlaybackStatus()
                .map(|status| status == PlaybackStatus::Playing)
                .unwrap_or(false);
        }
        if let Ok(timeline) = session.GetTimelineProperties() {
            // TimeSpan durations are in 100ns ticks.
            let to_ms = |t: windows::Foundation::TimeSpan| (t.Duration / 10_000).max(0) as u64;
            out.position_ms = timeline.Position().map(to_ms).unwrap_or(0);
            out.duration_ms = timeline.EndTime().map(to_ms).unwrap_or(0);

            // Spotify only refreshes the timeline every few seconds, so the
            // raw Position is stale most of the time — shown as-is it sticks,
            // then leaps. LastUpdatedTime says when Position was captured;
            // while playing, extrapolate to now for a smooth clock.
            if out.playing
                && let Ok(updated) = timeline.LastUpdatedTime()
            {
                // DateTime counts 100ns ticks since 1601-01-01 UTC; Unix time
                // starts 11644473600s later.
                if let Ok(since_epoch) =
                    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                {
                    let now_ticks =
                        (since_epoch.as_millis() as i64) * 10_000 + 11_644_473_600_000 * 10_000;
                    let elapsed_ms = (now_ticks - updated.UniversalTime) / 10_000;
                    if elapsed_ms > 0 {
                        out.position_ms = (out.position_ms + elapsed_ms as u64)
                            .min(out.duration_ms.max(out.position_ms));
                    }
                }
            }
        }
        out
    }

    pub fn cover() -> Cover {
        let Some(props) = session()
            .and_then(|s| s.TryGetMediaPropertiesAsync().ok())
            .and_then(|operation| operation.join().ok())
        else {
            return Cover::default();
        };
        Cover {
            title: props.Title().map(|s| s.to_string()).unwrap_or_default(),
            artist: props.Artist().map(|s| s.to_string()).unwrap_or_default(),
            data_url: picture(&props).unwrap_or_default(),
        }
    }

    fn picture(
        props: &windows::Media::Control::GlobalSystemMediaTransportControlsSessionMediaProperties,
    ) -> Option<String> {
        let stream = props.Thumbnail().ok()?.OpenReadAsync().ok()?.join().ok()?;
        let size = stream.Size().ok()?;
        // a cover is tens of KB; anything past a few MB isn't one
        if size == 0 || size > 8 << 20 {
            return None;
        }
        let reader = DataReader::CreateDataReader(&stream.GetInputStreamAt(0).ok()?).ok()?;
        let read = reader.LoadAsync(size as u32).ok()?.join().ok()?;
        let mut bytes = vec![0u8; read as usize];
        reader.ReadBytes(&mut bytes).ok()?;
        let kind = stream
            .ContentType()
            .map(|s| s.to_string())
            .ok()
            .filter(|s| s.starts_with("image/"))
            .unwrap_or_else(|| "image/jpeg".into());
        Some(format!(
            "data:{kind};base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        ))
    }

    pub fn play() -> bool {
        session()
            .and_then(|s| s.TryPlayAsync().ok()?.join().ok())
            .unwrap_or(false)
    }

    pub fn pause() -> bool {
        session()
            .and_then(|s| s.TryPauseAsync().ok()?.join().ok())
            .unwrap_or(false)
    }

    pub fn next() -> bool {
        session()
            .and_then(|s| s.TrySkipNextAsync().ok()?.join().ok())
            .unwrap_or(false)
    }

    pub fn previous() -> bool {
        session()
            .and_then(|s| s.TrySkipPreviousAsync().ok()?.join().ok())
            .unwrap_or(false)
    }

    pub fn seek(position_ms: u64) -> bool {
        session()
            .and_then(|s| {
                s.TryChangePlaybackPositionAsync((position_ms as i64) * 10_000)
                    .ok()?
                    .join()
                    .ok()
            })
            .unwrap_or(false)
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    use super::{Cover, NowPlaying};
    pub fn now_playing() -> NowPlaying {
        NowPlaying::default()
    }
    pub fn cover() -> Cover {
        Cover::default()
    }
    pub fn play() -> bool {
        false
    }
    pub fn pause() -> bool {
        false
    }
    pub fn next() -> bool {
        false
    }
    pub fn previous() -> bool {
        false
    }
    pub fn seek(_position_ms: u64) -> bool {
        false
    }
    pub fn apps() -> Vec<(String, bool)> {
        Vec::new()
    }
}

// The WinRT calls block on .get(), so every command hops onto the blocking
// pool instead of stalling an async-runtime worker.

#[tauri::command]
pub async fn smtc_now_playing() -> NowPlaying {
    tauri::async_runtime::spawn_blocking(imp::now_playing)
        .await
        .unwrap_or_default()
}

/// Free Mode's Album art window: the Spotify app's cover for its song.
#[tauri::command]
pub async fn smtc_cover() -> Cover {
    tauri::async_runtime::spawn_blocking(imp::cover)
        .await
        .unwrap_or_default()
}

#[tauri::command]
pub async fn smtc_play() -> bool {
    tauri::async_runtime::spawn_blocking(imp::play)
        .await
        .unwrap_or(false)
}

#[tauri::command]
pub async fn smtc_pause() -> bool {
    tauri::async_runtime::spawn_blocking(imp::pause)
        .await
        .unwrap_or(false)
}

#[tauri::command]
pub async fn smtc_next() -> bool {
    tauri::async_runtime::spawn_blocking(imp::next)
        .await
        .unwrap_or(false)
}

#[tauri::command]
pub async fn smtc_previous() -> bool {
    tauri::async_runtime::spawn_blocking(imp::previous)
        .await
        .unwrap_or(false)
}

#[tauri::command]
pub async fn smtc_seek(position_ms: u64) -> bool {
    tauri::async_runtime::spawn_blocking(move || imp::seek(position_ms))
        .await
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::app_name;

    #[test]
    fn apps_get_a_name_people_know() {
        assert_eq!(app_name("Spotify.exe"), "Spotify");
        assert_eq!(app_name("Brave.EMH5QZ3RFQZ2BWQ7MHYFVGRCUA"), "Brave");
        assert_eq!(app_name("308046B0AF4A39CB"), "Firefox");
        assert_eq!(app_name("potplayermini64.exe"), "Potplayermini64");
        // a Store app whose entry is just "App" (Apple Music): Windows' name
        // when it's installed, else its package's, never "App"
        let apple = app_name("AppleInc.AppleMusicWin_nzyj5cx40ttypa!App");
        assert!(apple == "Apple Music" || apple == "AppleMusicWin", "{apple}");
    }
}
