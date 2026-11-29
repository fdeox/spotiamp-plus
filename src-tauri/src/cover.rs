//! A local file's cover for the Album art window: the picture inside the file
//! (an MP3's ID3 picture, a FLAC picture block, an M4A's cover), else a cover
//! image in its folder (cover.jpg, folder.jpg and friends). The window used to
//! show covers for Spotify songs only, so your own files never had one.

use std::path::{Path, PathBuf};

use base64::Engine;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{MetadataOptions, StandardVisualKey, Visual};
use symphonia::core::probe::Hint;

/// Past this it's not a cover (and too much to hand the window as text).
const MAX_BYTES: usize = 16 << 20;

/// The picture inside the file, the front cover when it names one.
fn embedded(path: &Path) -> Option<(String, Vec<u8>)> {
    let file = std::fs::File::open(path).ok()?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let mut probed = symphonia::default::get_probe()
        .format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())
        .ok()?;
    let mut visuals: Vec<Visual> = Vec::new();
    // ID3v2 in front of an MP3 lands with the probe, the rest with the reader
    if let Some(rev) = probed.metadata.get().as_ref().and_then(|m| m.current()) {
        visuals.extend(rev.visuals().iter().cloned());
    }
    if let Some(rev) = probed.format.metadata().current() {
        visuals.extend(rev.visuals().iter().cloned());
    }
    let best = visuals
        .iter()
        .find(|v| v.usage == Some(StandardVisualKey::FrontCover))
        .or_else(|| visuals.first())?;
    if best.data.is_empty() || best.data.len() > MAX_BYTES {
        return None;
    }
    Some((mime(Some(&best.media_type), &best.data)?, best.data.to_vec()))
}

/// A cover picture next to the file: one named like the song, then the names
/// players and rippers use (Winamp, foobar2000, Windows Media Player).
fn in_folder(path: &Path) -> Option<(String, Vec<u8>)> {
    let dir = path.parent()?;
    let song = path.file_stem()?.to_string_lossy().to_lowercase();
    let mut best: Option<(u8, PathBuf)> = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let file = entry.path();
        let ext = file.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        if !matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "webp" | "gif" | "bmp") {
            continue;
        }
        let name = file.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
        let rank = match name.as_str() {
            n if n == song => 0,
            "cover" | "folder" | "front" => 1,
            "album" | "albumart" | "thumb" => 2,
            n if n.starts_with("albumart") && n.ends_with("large") => 3,
            n if n.starts_with("albumart") || n.contains("cover") || n.contains("front") => 4,
            _ => continue,
        };
        if best.as_ref().is_none_or(|(r, _)| rank < *r) {
            best = Some((rank, file));
        }
    }
    let (_, file) = best?;
    let bytes = std::fs::read(&file).ok()?;
    if bytes.is_empty() || bytes.len() > MAX_BYTES {
        return None;
    }
    Some((mime(None, &bytes)?, bytes))
}

/// What the picture is: what the tag says when that's an image type, else
/// what its first bytes say. Not a picture at all: nothing.
fn mime(said: Option<&str>, bytes: &[u8]) -> Option<String> {
    if let Some(said) = said.map(str::trim).filter(|s| s.starts_with("image/")) {
        return Some(if said == "image/jpg" { "image/jpeg".into() } else { said.to_string() });
    }
    let kind = match bytes {
        [0xFF, 0xD8, ..] => "image/jpeg",
        [0x89, b'P', b'N', b'G', ..] => "image/png",
        [b'G', b'I', b'F', b'8', ..] => "image/gif",
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => "image/webp",
        [b'B', b'M', ..] => "image/bmp",
        _ => return None,
    };
    Some(kind.into())
}

/// The cover for a local file, as a data: URL; nothing for a station.
pub fn cover_url(path: &str) -> Option<String> {
    if path.starts_with("http://") || path.starts_with("https://") {
        return None;
    }
    let file = Path::new(path);
    let (kind, bytes) = embedded(file).or_else(|| in_folder(file))?;
    Some(format!(
        "data:{kind};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

#[tauri::command]
pub async fn local_cover(path: String) -> Option<String> {
    tauri::async_runtime::spawn_blocking(move || cover_url(&path))
        .await
        .ok()
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nnot really the rest of a png";

    /// FLAC's CRC-8 (polynomial 0x07), which guards a frame header.
    fn crc8(bytes: &[u8]) -> u8 {
        bytes.iter().fold(0u8, |mut crc, b| {
            crc ^= b;
            for _ in 0..8 {
                crc = if crc & 0x80 != 0 { (crc << 1) ^ 0x07 } else { crc << 1 };
            }
            crc
        })
    }

    /// A FLAC with a front cover in a PICTURE block, then the header of its
    /// first frame (the reader looks for one before it's ready) but no sound.
    fn flac_with_cover() -> Vec<u8> {
        let mut f = b"fLaC".to_vec();
        // STREAMINFO: 4096-sample blocks, 44.1 kHz, stereo, 16 bit
        f.extend([0x00, 0x00, 0x00, 34]);
        f.extend([0x10, 0x00, 0x10, 0x00, 0, 0, 0, 0, 0, 0]);
        f.extend([0x0A, 0xC4, 0x42, 0xF0, 0, 0, 0, 0]);
        f.extend([0u8; 16]);
        // PICTURE, the last block: front cover, image/png
        let mut p = Vec::new();
        p.extend(3u32.to_be_bytes());
        p.extend((b"image/png".len() as u32).to_be_bytes());
        p.extend(b"image/png");
        p.extend(0u32.to_be_bytes());
        p.extend([0u8; 16]);
        p.extend((PNG.len() as u32).to_be_bytes());
        p.extend(PNG);
        let len = p.len() as u32;
        f.extend([0x80 | 6, (len >> 16) as u8, (len >> 8) as u8, len as u8]);
        f.extend(p);
        // frame 0: 4096 samples, 44.1 kHz, two channels, 16 bit
        let header = [0xFF, 0xF8, 0xC9, 0x18, 0x00];
        f.extend(header);
        f.push(crc8(&header));
        f.extend([0u8; 16]);
        f
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("spotiamp-cover-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_flac_shows_its_own_picture() {
        let dir = scratch("flac");
        let song = dir.join("song.flac");
        std::fs::write(&song, flac_with_cover()).unwrap();
        let url = cover_url(song.to_str().unwrap()).expect("the FLAC's picture");
        assert!(url.starts_with("data:image/png;base64,"), "{url}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_without_one_takes_the_folders_cover() {
        let dir = scratch("folder");
        let song = dir.join("01 song.mp3");
        std::fs::write(&song, b"not an mp3").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        std::fs::write(dir.join("AlbumArtSmall.jpg"), [0xFF, 0xD8, 1, 2]).unwrap();
        std::fs::write(dir.join("Folder.JPG"), [0xFF, 0xD8, 9, 9]).unwrap();
        let url = cover_url(song.to_str().unwrap()).expect("Folder.jpg");
        let want = base64::engine::general_purpose::STANDARD.encode([0xFF, 0xD8, 9, 9]);
        assert_eq!(url, format!("data:image/jpeg;base64,{want}"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Real files: every song in SPOTIAMP_COVER_DIR, how many have a cover and
    /// the slowest. `cargo test every_song -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn every_song_in_a_real_folder() {
        let Ok(dir) = std::env::var("SPOTIAMP_COVER_DIR") else {
            return;
        };
        let (mut with, mut without, mut slowest) = (0, Vec::new(), (0u128, String::new()));
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
            if !matches!(ext.as_str(), "mp3" | "flac" | "m4a" | "ogg" | "opus" | "wav") {
                continue;
            }
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            let start = std::time::Instant::now();
            match cover_url(path.to_str().unwrap()) {
                Some(url) if url.starts_with("data:image/") => with += 1,
                _ => without.push(name.clone()),
            }
            let ms = start.elapsed().as_millis();
            if ms > slowest.0 {
                slowest = (ms, name);
            }
        }
        println!(
            "{with} with a cover, {} without {:?}; slowest {} ms ({})",
            without.len(),
            &without[..without.len().min(10)],
            slowest.0,
            slowest.1
        );
    }

    #[test]
    fn stations_and_bare_folders_have_none() {
        assert_eq!(cover_url("http://example.com/stream"), None);
        let dir = scratch("none");
        let song = dir.join("song.mp3");
        std::fs::write(&song, b"x").unwrap();
        assert_eq!(cover_url(song.to_str().unwrap()), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
