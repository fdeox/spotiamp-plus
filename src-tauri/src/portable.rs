//! Portable mode: with a file named `portable` next to spotiamp.exe, everything
//! Spotiamp+ keeps (settings, history, the Spotify sign-in, skins, Last.fm, and
//! what the windows' pages store) goes into a `data` folder beside it instead
//! of the user's AppData, so the whole folder can travel on a USB stick or sit
//! in a folder of its own. The portable zip comes with the file; the menu
//! turns it on or off for an installed copy, carrying the settings across.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The file that switches it on (`portable.txt` counts too).
pub const MARKER: &str = "portable";

pub fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(Path::to_path_buf)
}

/// The `data` folder next to the app when portable, else None. Decided once
/// a run, so one run never writes to both places.
pub fn data_dir() -> Option<PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = exe_dir()?;
        (dir.join(MARKER).is_file() || dir.join("portable.txt").is_file()).then(|| dir.join("data"))
    })
    .clone()
}

/// A window's builder with its web storage (WebView2's user data: the pages'
/// own little settings, the sign-in page's cookies) in `data\webview` when
/// portable. Every window gets the same folder, as WebView2 wants.
pub fn webview<'a, R: tauri::Runtime, M: tauri::Manager<R>>(
    builder: tauri::WebviewWindowBuilder<'a, R, M>,
) -> tauri::WebviewWindowBuilder<'a, R, M> {
    match data_dir() {
        Some(dir) => builder.data_directory(dir.join("webview")),
        None => builder,
    }
}

/// Where an installed copy keeps its settings (settings.rs, without portable).
fn installed_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("org.darkbits", "", "spotiamp").map(|pd| pd.config_dir().to_path_buf())
}

/// Copies a folder's files over another's, leaving the web storage behind
/// (WebView2 holds it open while the app runs; the pages remake what they need)
/// and the song cache (up to a GB; it fills again as songs play).
fn copy_tree(from: &Path, to: &Path) -> std::io::Result<u64> {
    copy_dir(from, to, true)
}

fn copy_dir(from: &Path, to: &Path, top: bool) -> std::io::Result<u64> {
    let mut files = 0;
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            let name = entry.file_name();
            let skip = top && (name == "webview" || name.to_str().is_some_and(crate::spotify::is_song_cache_folder));
            if !skip {
                files += copy_dir(&entry.path(), &target, false)?;
            }
        } else if std::fs::copy(entry.path(), &target).is_ok() {
            files += 1;
        }
    }
    Ok(files)
}

fn folder_writable(dir: &Path) -> bool {
    let probe = dir.join(".spotiamp-write-test");
    let ok = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

#[tauri::command]
pub fn portable_status() -> serde_json::Value {
    let dir = exe_dir();
    serde_json::json!({
        "portable": data_dir().is_some(),
        "canSwitch": dir.as_deref().is_some_and(folder_writable),
    })
}

/// On: the settings are copied into `data` next to the app and the switch file
/// is written. Off: they're copied back to AppData and the file goes (the
/// `data` folder stays, nothing is deleted). The page restarts the app after.
#[tauri::command]
pub fn set_portable(on: bool) -> Result<(), String> {
    let dir = exe_dir().ok_or("Spotiamp+ couldn't find its own folder")?;
    let installed = installed_dir().ok_or("no settings folder in AppData")?;
    let data = dir.join("data");
    if on {
        if installed.is_dir() {
            let n = copy_tree(&installed, &data).map_err(|e| format!("couldn't copy the settings: {e}"))?;
            log::info!("portable mode on: {n} files copied next to the app");
        }
        std::fs::write(
            dir.join(MARKER),
            "While this file is here, Spotiamp+ keeps its settings in the \"data\" folder next to it.\r\n\
             Delete it, or turn portable mode off in the right-click menu, to keep them in AppData again.\r\n",
        )
        .map_err(|e| format!("couldn't write the portable file: {e}"))?;
    } else {
        if data.is_dir() {
            let n = copy_tree(&data, &installed).map_err(|e| format!("couldn't copy the settings back: {e}"))?;
            log::info!("portable mode off: {n} files copied back to AppData");
        }
        for name in [MARKER, "portable.txt"] {
            let _ = std::fs::remove_file(dir.join(name));
        }
    }
    Ok(())
}
