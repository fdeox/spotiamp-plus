//! Loading classic Winamp 2.x skins (.wsz — a plain zip of BMP sprite sheets).
//! The sheets are extracted once into the config dir and served to every
//! window as data-URLs that override the `--skin-*` CSS variables.

use std::{collections::HashMap, io::Read, path::PathBuf};

use base64::Engine;
use tauri::AppHandle;
use tauri_plugin_dialog::DialogExt;

use crate::settings::{Settings, get_config_dir};

/// Find the centre X of the title plate in a GEN.BMP titlebar, or None when the
/// titlebar is smooth and has no distinct plate.
///
/// A classic titlebar is a strip of horizontal "grip" bars with a flat plate
/// left clear in the middle for the title. Scanning down a column, a bar column
/// crosses those bright lines (high variance) while a plate column is near-flat
/// (low variance). The plate is the widest run of low-variance columns in the
/// central region — but only if it stays well short of the whole width, because
/// a smooth titlebar reads as low-variance everywhere and must NOT be mistaken
/// for a plate. Verified against six real skins (Winamp3/5, Nucleo all resolve
/// to the same centre; Bento and Sony CDX correctly report no plate).
fn locate_title_plate(sheet: &image::DynamicImage) -> Option<u32> {
    use image::GenericImageView;
    let (w, h) = sheet.dimensions();
    if w < 80 || h < 12 {
        return None;
    }
    let bright = |x: u32, y: u32| -> f32 {
        let p = sheet.get_pixel(x, y).0;
        (p[0] as f32 + p[1] as f32 + p[2] as f32) / 3.0
    };
    // Per-column brightness variance over the plate's clear band (rows 4..=10).
    let variance: Vec<f32> = (0..w)
        .map(|x| {
            let (mut s, mut s2) = (0.0f32, 0.0f32);
            for y in 4..=10 {
                let v = bright(x, y);
                s += v;
                s2 += v * v;
            }
            let n = 7.0;
            (s2 / n - (s / n).powi(2)).max(0.0)
        })
        .collect();

    // Search the centre, skipping the corner pieces on each side.
    let lo = 24usize;
    let hi = (w as usize).saturating_sub(28);
    if hi <= lo {
        return None;
    }
    // Adaptive threshold: a low percentile of the central variances, so it
    // scales to whatever brightness a given skin's bars have.
    let mut central: Vec<f32> = variance[lo..hi].to_vec();
    central.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let threshold = central[central.len() * 35 / 100] * 3.0 + 2.0;

    // a run of plate columns, first and last
    type Run = Option<(usize, usize)>;
    let (mut best, mut cur): (Run, Run) = (None, None);
    for (x, &v) in variance.iter().enumerate().take(hi).skip(lo) {
        if v <= threshold {
            cur = Some(match cur {
                Some((a, _)) => (a, x),
                None => (x, x),
            });
        } else if let Some(run) = cur.take()
            && best.is_none_or(|b| run.1 - run.0 > b.1 - b.0)
        {
            best = Some(run);
        }
    }
    if let Some(run) = cur
        && best.is_none_or(|b| run.1 - run.0 > b.1 - b.0)
    {
        best = Some(run);
    }

    let (a, b) = best?;
    // A run spanning most of the width means a smooth titlebar, not a plate.
    if (b - a + 1) as f32 > w as f32 * 0.45 {
        return None;
    }
    Some(((a + b) / 2) as u32)
}

/// Classic skins shipped inside the binary (embedded so they always ship with
/// the installer — external bundle resources don't survive NSIS reliably).
/// `(display name, .wsz bytes)`.
const BUNDLED_SKINS: &[(&str, &[u8])] = &[
    // our own: the base skin in the logo's colours, with SPOTIAMP+ titles
    ("Spotiamp+", include_bytes!("../../skins/Spotiamp+.wsz")),
    (
        "Bento Classified",
        include_bytes!("../../skins/Bento_Classified.wsz"),
    ),
    (
        "Winamp3 Classified",
        include_bytes!("../../skins/Winamp3_Classified_v5.5.wsz"),
    ),
    (
        "Winamp5 Classified",
        include_bytes!("../../skins/Winamp5_Classified_v5.5.wsz"),
    ),
    (
        "Nucleo NLog",
        include_bytes!("../../skins/Nucleo-NLog-2G1.wsz"),
    ),
    (
        "Sony CDX-MP3",
        include_bytes!("../../skins/Sony CDX-MP3.wsz"),
    ),
    (
        "Sony Esprit V2",
        include_bytes!("../../skins/Sony_Esprit_V2.wsz"),
    ),
];

/// Extra skin files that aren't 1:1 sprite sheets: GEN.BMP is cropped into the
/// generic-window titlebar tiles (library/visualizer), PLEDIT.TXT carries the
/// playlist colours, VISCOLOR.TXT the spectrum's.
const EXTRA_FILES: [&str; 6] = ["GEN.BMP", "GENEX.BMP", "PLEDIT.TXT", "SPOTIAMP.TXT", "VISCOLOR.TXT", "REGION.TXT"];

/// Winamp's cursors, each for its part of a window (NORMAL the main window,
/// PNORMAL the playlist, EQNORMAL the equalizer, POSBAR the seek bar…). A skin
/// brings any of them; the base skin's stand in for the rest.
const CURSORS: [&str; 27] = [
    "CLOSE", "EQCLOSE", "EQNORMAL", "EQSLID", "EQTITLE", "MAINMENU", "MIN", "NORMAL", "PCLOSE", "PNORMAL",
    "POSBAR", "PSIZE", "PTBAR", "PVSCROLL", "PWINBUT", "PWSNORM", "PWSSIZE", "SONGNAME", "TITLEBAR", "VOLBAL",
    "VOLBAR", "WINBUT", "WSCLOSE", "WSMIN", "WSNORMAL", "WSPOSBAR", "WSWINBUT",
];

/// The sprite sheets we can re-skin, mapped to their CSS variable suffix.
const SPRITES: [(&str, &str); 13] = [
    ("MAIN.BMP", "main"),
    ("CBUTTONS.BMP", "cbuttons"),
    ("MONOSTER.BMP", "monoster"),
    ("NUMBERS.BMP", "numbers"),
    ("PLAYPAUS.BMP", "playpaus"),
    ("PLEDIT.BMP", "pledit"),
    ("POSBAR.BMP", "posbar"),
    ("SHUFREP.BMP", "shufrep"),
    ("TEXT.BMP", "text"),
    ("TITLEBAR.BMP", "titlebar"),
    ("VOLUME.BMP", "volume"),
    ("BALANCE.BMP", "balance"),
    ("EQMAIN.BMP", "eqmain"),
];

fn custom_skin_dir() -> Option<PathBuf> {
    get_config_dir().map(|dir| dir.join("custom-skin"))
}

/// The list of files the current skin brought, written when it's extracted.
const SKIN_FILE_LIST: &str = "SKIN-FILES.TXT";

/// The extracted skin's files, as listed when it was put on. Reads go through
/// this, so a file from the skin before that couldn't be deleted (Windows can
/// hold one for a moment, an antivirus scanning it) never bleeds into this one:
/// a stale GENEX.BMP gave pink skins the previous skin's grey buttons. A skin
/// extracted before the list existed reads everything, as it used to.
struct SkinFiles {
    dir: PathBuf,
    listed: Option<std::collections::HashSet<String>>,
}

impl SkinFiles {
    fn open(dir: PathBuf) -> Self {
        let listed = std::fs::read_to_string(dir.join(SKIN_FILE_LIST)).ok().map(|text| {
            text.lines()
                .map(|line| line.trim().to_uppercase())
                .filter(|line| !line.is_empty())
                .collect()
        });
        Self { dir, listed }
    }

    fn has(&self, name: &str) -> bool {
        self.listed.as_ref().is_none_or(|listed| listed.contains(name)) && self.dir.join(name).exists()
    }

    fn read(&self, name: &str) -> Option<Vec<u8>> {
        if !self.has(name) {
            return None;
        }
        std::fs::read(self.dir.join(name)).ok()
    }
}

/// Extract the BMP sprite sheets from a .wsz/.zip file into the config dir.
fn extract_wsz(path: &std::path::Path) -> Result<(), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("Could not open skin ({e})"))?;
    extract_wsz_bytes(&bytes)
}

/// Extract the BMP sprite sheets from raw .wsz/.zip bytes into the config dir.
fn extract_wsz_bytes(bytes: &[u8]) -> Result<(), String> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|e| format!("Not a valid .wsz/.zip ({e})"))?;

    let dir = custom_skin_dir().ok_or("no config dir")?;
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create skin dir ({e})"))?;
    // Delete every file from a previously-loaded skin, one by one
    // (`remove_dir_all` can fail silently on Windows). A file can still be held
    // for a moment (the antivirus scanning it), so try a few times; whatever
    // stays is left out of the new skin's file list anyway (SkinFiles).
    for attempt in 0..5 {
        let mut left = false;
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                left |= std::fs::remove_file(entry.path()).is_err();
            }
        }
        if !left {
            break;
        }
        if attempt < 4 {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    let mut written = Vec::new();
    let mut found_main = false;
    let mut unpacked = 0u64;
    for i in 0..zip.len() {
        let mut entry = zip
            .by_index(i)
            .map_err(|e| format!("Bad zip entry ({e})"))?;
        if !entry.is_file() {
            continue;
        }
        // skins usually nest the sheets in a folder — match by basename
        let Ok(full) = entry.name() else { continue };
        let name = full.rsplit(['/', '\\']).next().unwrap_or("").to_uppercase();
        if SPRITES.iter().any(|(bmp, _)| *bmp == name)
            || name == "NUMS_EX.BMP"
            || EXTRA_FILES.contains(&name.as_str())
            || name.strip_suffix(".CUR").is_some_and(|stem| CURSORS.contains(&stem))
        {
            // Real sprite sheets are a few hundred KB at most; refuse anything
            // that would unpack to something huge (skins also come from the
            // internet now, via the Skin Museum). The size a file claims can
            // be a lie (a zip bomb), so the reading itself stops there too.
            let too_big = || format!("{name} in this skin is far too large");
            if entry.size() > MAX_SKIN_FILE {
                return Err(too_big());
            }
            let bytes = read_capped(&mut entry)
                .map_err(|e| format!("Could not read {name} ({e})"))?
                .ok_or_else(too_big)?;
            // the same name over and over (a skin can hold it a thousand
            // times) adds up as well
            unpacked += bytes.len() as u64;
            if unpacked > MAX_SKIN_TOTAL {
                return Err("This skin unpacks to far too much".into());
            }
            std::fs::write(dir.join(&name), bytes)
                .map_err(|e| format!("Could not save {name} ({e})"))?;
            if name == "MAIN.BMP" {
                found_main = true;
            }
            written.push(name);
        }
    }
    if !found_main {
        return Err("No MAIN.BMP in the archive, so it isn't a Winamp 2.x skin".into());
    }
    std::fs::write(dir.join(SKIN_FILE_LIST), written.join("\n"))
        .map_err(|e| format!("Could not save the skin's file list ({e})"))?;
    Ok(())
}

/// Open a file picker for a .wsz and activate it as the current skin.
/// Returns the skin's file name, or None when the user cancelled.
#[tauri::command]
pub async fn pick_and_load_skin(app_handle: AppHandle) -> Result<Option<String>, String> {
    let Some(path) = app_handle
        .dialog()
        .file()
        .add_filter("Winamp skin", &["wsz", "zip"])
        .blocking_pick_file()
        .and_then(|file_path| file_path.into_path().ok())
    else {
        return Ok(None); // cancelled
    };

    extract_wsz(&path)?;
    Settings::current_mut().skin = "custom".to_string();
    Ok(Some(
        path.file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default(),
    ))
}

/// Put on a skin from raw .wsz bytes (the Skin Museum's downloads).
pub fn apply_wsz_bytes(bytes: &[u8]) -> Result<(), String> {
    extract_wsz_bytes(bytes)
}

/// The display names of the skins embedded in the binary, for the skin menu.
#[tauri::command]
pub fn list_bundled_skins() -> Vec<String> {
    BUNDLED_SKINS
        .iter()
        .map(|(name, _)| name.to_string())
        .collect()
}

/// Activate one of the embedded skins by display name (from list_bundled_skins).
#[tauri::command(async)]
pub fn load_bundled_skin(name: String) -> Result<(), String> {
    let Some((_, bytes)) = BUNDLED_SKINS.iter().find(|(n, _)| *n == name) else {
        return Err(format!("bundled skin '{name}' not found"));
    };
    extract_wsz_bytes(bytes)?;
    Settings::current_mut().skin = "custom".to_string();
    Ok(())
}

/// The extracted custom skin as data-URLs keyed by CSS variable suffix
/// ("main" → `--skin-main`). Sheets a skin doesn't ship are simply absent —
/// the frontend keeps the base art for those.
#[tauri::command(async)]
pub fn get_custom_skin() -> Result<HashMap<String, String>, String> {
    let files = SkinFiles::open(custom_skin_dir().ok_or("no config dir")?);
    let mut sprites = HashMap::new();
    for (bmp, var) in SPRITES {
        let mut name = bmp;
        // some skins ship NUMS_EX.BMP instead of NUMBERS.BMP
        if var == "numbers" && !files.has(name) {
            name = "NUMS_EX.BMP";
        }
        // skins without BALANCE.BMP reuse the volume art (Winamp behaviour)
        if var == "balance" && !files.has(name) {
            name = "VOLUME.BMP";
        }
        let Some(bytes) = files.read(name) else {
            continue;
        };
        let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        sprites.insert(var.to_string(), format!("data:image/bmp;base64,{b64}"));
    }

    // A skin made for Spotiamp+ can name the media library's window
    // (SPOTIAMP.TXT, LibraryTitle=...); others keep "WINAMP LIBRARY"
    if let Some(title) = files
        .read("SPOTIAMP.TXT")
        .and_then(|b| library_title(&String::from_utf8_lossy(&b)))
    {
        sprites.insert("libtitle".into(), format!("\"{title}\""));
    }

    // Winamp draws the playlist's time display in TEXT.BMP's letters; ours is
    // plain text, so it takes their colour (skins without one keep the green)
    if let Some(c) = files
        .read("TEXT.BMP")
        .and_then(|b| image::load_from_memory(&b).ok())
        .and_then(|sheet| text_colour(&sheet))
    {
        sprites.insert("textcolor".into(), format!("#{:02X}{:02X}{:02X}", c[0], c[1], c[2]));
    }

    // The library / visualizer / lyrics titlebars are built from three tiles —
    // left corner, repeating fill, right corner — plus an optional title plate.
    //
    // GEN.BMP is the proper source, but most classic 2.x skins never shipped it
    // (it's a later addition), so those windows used to fall back to the default
    // blue on the majority of loaded skins. PLEDIT.BMP, on the other hand, is in
    // every skin — so when GEN.BMP is missing we take the equivalent pieces from
    // the playlist titlebar instead, and the windows finally match the skin.
    let gen_img = files.read("GEN.BMP").and_then(|b| image::load_from_memory(&b).ok());
    let from_gen = gen_img.is_some();
    let sheet = gen_img.or_else(|| {
        files.read("PLEDIT.BMP").and_then(|b| image::load_from_memory(&b).ok())
    });

    if let Some(sheet) = sheet {
        // Left corner, repeating fill, right corner. In PLEDIT the plain-bars
        // fill is at x=127 — the title area at 26..126 has "WINAMP PLAYLIST"
        // baked in, so it can't be used as a generic tile.
        let tiles = if from_gen {
            [
                ("gentl", 0u32, 0u32, 25u32, 20u32),
                ("genfill", 82, 0, 8, 20),
                ("gentr", 140, 0, 15, 20),
            ]
        } else {
            [
                ("gentl", 0, 0, 25, 20),
                ("genfill", 127, 0, 25, 20),
                ("gentr", 153, 0, 25, 20),
            ]
        };
        for (var, x, y, w, h) in tiles {
            let tile = sheet.crop_imm(x, y, w, h);
            let mut png = Vec::new();
            if tile
                .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                .is_ok()
            {
                let b64 = base64::engine::general_purpose::STANDARD.encode(png);
                sprites.insert(var.to_string(), format!("data:image/png;base64,{b64}"));
            }
        }

        // Sample the titlebar's own colour so the window frame and the title
        // text key off it, not off the window body (genexwndbg). Those two are
        // often different — which is exactly why a gold-bodied skin ended up
        // with a gold frame wrapped around a silver titlebar. The frame then
        // matches the titlebar, and the title text picks black or white for
        // contrast so it stays readable on every skin (this is what fixes the
        // unreadable dark title text some skins shipped).
        let (fx, fw) = if from_gen { (82u32, 8u32) } else { (127u32, 25u32) };
        {
            use image::GenericImageView;
            let (sw, sh) = sheet.dimensions();
            let (mut r, mut g, mut b, mut n) = (0u64, 0u64, 0u64, 0u64);
            for yy in 0..20u32.min(sh) {
                for xx in fx..(fx + fw).min(sw) {
                    let p = sheet.get_pixel(xx, yy).0;
                    r += p[0] as u64;
                    g += p[1] as u64;
                    b += p[2] as u64;
                    n += 1;
                }
            }
            let avg = |sum: u64| sum.checked_div(n).map(|v| v as u8);
            if let (Some(r), Some(g), Some(b)) = (avg(r), avg(g), avg(b)) {
                sprites.insert("titlebarcolor".into(), format!("#{r:02X}{g:02X}{b:02X}"));
                let lum = 0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32;
                let text = if lum > 140.0 { "#101014" } else { "#f0f2f8" };
                sprites.insert("titletext".into(), text.into());
            }
        }

        // The title plate is the plain area some GEN.BMP titlebars leave between
        // the bars. Its X isn't fixed — a hardcoded offset hit the wrong pixels
        // on other skins — so it's found by scanning (see locate_title_plate).
        // PLEDIT has no textless plate, and neither do smooth GEN titlebars, so
        // in those cases the title just sits on the bars (transparent plate).
        let plate = if from_gen {
            locate_title_plate(&sheet)
        } else {
            None
        };
        match plate {
            Some(center) => {
                let tile = sheet.crop_imm(center.saturating_sub(2), 0, 4, 20);
                let mut png = Vec::new();
                if tile
                    .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                    .is_ok()
                {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(png);
                    sprites.insert("gentitle".to_string(), format!("data:image/png;base64,{b64}"));
                }
            }
            // no GEN.BMP: a plain plate made from the playlist's titlebar
            // tile, so the title doesn't sit on its pattern
            None if !from_gen => match pledit_title_plate(&sheet) {
                Some((plate, band)) => {
                    let mut png = Vec::new();
                    if image::DynamicImage::ImageRgb8(plate)
                        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                        .is_ok()
                    {
                        let b64 = base64::engine::general_purpose::STANDARD.encode(png);
                        sprites.insert("gentitle".to_string(), format!("data:image/png;base64,{b64}"));
                        let lum = 0.299 * band[0] as f32 + 0.587 * band[1] as f32 + 0.114 * band[2] as f32;
                        let text = if lum > 140.0 { "#101014" } else { "#f0f2f8" };
                        sprites.insert("titletext".into(), text.into());
                    }
                }
                None => {
                    sprites.insert("gentitle".to_string(), "transparent".to_string());
                }
            },
            None => {
                sprites.insert("gentitle".to_string(), "transparent".to_string());
            }
        }
    }

    // The whole GEN.BMP too, so the windows can build their titlebars the way
    // Winamp does (see GenTop.svelte): the corners, the end caps either side
    // of the title, the fills between them, and the title in the skin's own
    // letters. Only for a sheet whose titlebar row is really drawn; the
    // letters only when they're there (some skins leave the cells blank).
    // One of the bundled skins reads it from the app's own copy, so a fix to
    // it (Spotiamp+'s letters, in 0.7.7) reaches a skin unpacked before.
    // A skin without one (most 2.x skins) gets one made from its playlist's
    // frame (wsz_gen.rs), so the windows don't fall back to Winamp's blue.
    if let Some(sheet) = files
        .read("MAIN.BMP")
        .and_then(|main| bundled_twin(&main))
        .and_then(|twin| zip_file(twin, "GEN.BMP"))
        .or_else(|| files.read("GEN.BMP"))
        .and_then(|b| image::load_from_memory(&b).ok())
        .map(|img| img.to_rgb8())
        .filter(gen_titlebar_drawn)
        .or_else(|| {
            let pledit = files.read("PLEDIT.BMP").and_then(|b| image::load_from_memory(&b).ok())?.to_rgb8();
            let txt = files.read("PLEDIT.TXT").map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
            crate::wsz_gen::from_pledit(&pledit, pledit_colour(&txt, "current"), pledit_colour(&txt, "normal"))
        })
    {
        let mut png = Vec::new();
        if image::DynamicImage::ImageRgb8(sheet.clone())
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .is_ok()
        {
            let b64 = base64::engine::general_purpose::STANDARD.encode(png);
            sprites.insert("gen".into(), format!("data:image/png;base64,{b64}"));
            // the focused window's letters (the windows always look focused)
            if let Some(letters) = gen_letters(&sheet, 88) {
                sprites.insert("genletters".into(), letters);
            }
            // the two repeating tiles on their own (a slice of a sprite sheet
            // can't repeat in CSS): the fill between the pieces, and the one
            // behind the title, from the focused row (y=0)
            for (var, x) in [("genbar", 104u32), ("genmid", 52)] {
                let tile = image::DynamicImage::ImageRgb8(sheet.clone()).crop_imm(x, 0, 25, 20);
                let mut png = Vec::new();
                if tile.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).is_ok() {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(png);
                    sprites.insert(var.into(), format!("data:image/png;base64,{b64}"));
                }
            }
        }
    }

    // GENEX.BMP is how real Winamp colours plugin windows (the media library):
    // single pixels along the top row define the UI palette, and the sheet
    // carries the generic button face (normal + pressed).
    if let Some(genex_bytes) = files.read("GENEX.BMP")
        && let Ok(genex) = image::load_from_memory(&genex_bytes)
    {
        use image::GenericImageView;
        // the whole sheet, for the Library drawn as Winamp's Media Library
        // (lib/winampml): all its colours, its button and scrollbar parts
        {
            let mut png = Vec::new();
            if genex
                .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                .is_ok()
            {
                let b64 = base64::engine::general_purpose::STANDARD.encode(png);
                sprites.insert("genex".to_string(), format!("data:image/png;base64,{b64}"));
            }
        }
        // documented colour pixels at (x, 0)
        for (var, x) in [
            ("genexitembg", 48u32),  // list/edit background
            ("genexitemfg", 50),     // list/edit text (the classic green)
            ("genexwndbg", 52),      // window background
            ("genexbtntext", 54),    // button label
            ("genexwndtext", 56),    // window text / labels
            ("genexdivider", 58),    // dividers and sunken borders
            ("genexselbg", 60),      // list selection bar
            ("genexhdrbg", 62),      // listview header background
            ("genexhdrtext", 64),    // listview header text
        ] {
            if x < genex.width() && genex.height() > 0 {
                let p = genex.get_pixel(x, 0);
                sprites.insert(
                    var.to_string(),
                    format!("#{:02X}{:02X}{:02X}", p[0], p[1], p[2]),
                );
            }
        }
        // generic button face, normal + pressed (used via border-image)
        for (var, y) in [("genexbtn", 0u32), ("genexbtnp", 15u32)] {
            if genex.width() >= 47 && genex.height() >= y + 15 {
                let tile = genex.crop_imm(0, y, 47, 15);
                let mut png = Vec::new();
                if tile
                    .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                    .is_ok()
                {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(png);
                    sprites.insert(var.to_string(), format!("data:image/png;base64,{b64}"));
                }
            }
        }
    }

    // Playlist colours (PLEDIT.TXT) — also drive the library list. Values are
    // plain #RRGGBB strings (the frontend sets them raw, not as url()).
    if let Some(bytes) = files.read("PLEDIT.TXT") {
        let text = String::from_utf8_lossy(&bytes);
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim().trim_matches('"');
            // the playlist's font (Winamp's Font=, usually Arial or Tahoma),
            // quoted for CSS; only plain font-name characters get through
            if key.trim().eq_ignore_ascii_case("font") {
                if let Some(font) = skin_font(value) {
                    sprites.insert("plfont".to_string(), font);
                }
                continue;
            }
            if !value.starts_with('#') {
                continue;
            }
            let Some(value) = value.get(..7).map(str::to_string) else {
                continue;
            };
            match key.trim().to_ascii_lowercase().as_str() {
                "normal" => {
                    sprites.insert("plnormal".to_string(), value);
                }
                "current" => {
                    sprites.insert("plcurrent".to_string(), value);
                }
                "normalbg" => {
                    sprites.insert("plbg".to_string(), value);
                }
                "selectedbg" => {
                    sprites.insert("plselbg".to_string(), value);
                }
                _ => {}
            }
        }
    }

    // The spectrum's 24 colours (VISCOLOR.TXT), as "r,g,b r,g,b …" for the
    // main window's visualizer to read. Without the file it keeps the base
    // skin's, as Winamp did.
    // Skins picked before 0.7.7 were unpacked without it (and before 0.7.8
    // without their cursors): for one of the bundled skins they're read from
    // the app's own copy.
    let twin = files.read("MAIN.BMP").and_then(|main| bundled_twin(&main));
    let extra = |name: &str| files.read(name).or_else(|| twin.and_then(|bytes| zip_file(bytes, name)));
    if let Some(colours) = extra("VISCOLOR.TXT").and_then(|bytes| viscolor(&String::from_utf8_lossy(&bytes))) {
        sprites.insert("viscolor".to_string(), colours);
    }
    // the skin's cursors, as --skin-cur-<name> (data: URLs, set as url())
    for cursor in CURSORS {
        if let Some(bytes) = extra(&format!("{cursor}.CUR")) {
            let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
            sprites.insert(format!("cur-{}", cursor.to_lowercase()), format!("data:image/x-icon;base64,{b64}"));
        }
    }

    // Most classic 2.x skins ship no GENEX.BMP (the media-library palette came
    // later). Without it the library would keep the BASE genex colours, so it
    // wouldn't follow the loaded skin. Derive the library palette from the
    // skin's playlist colours (PLEDIT.TXT) instead, so EVERY skin re-colours it.
    if !sprites.contains_key("genexwndbg") {
        let derive = |sprites: &mut HashMap<String, String>, key: &str, from: &str| {
            if let Some(v) = sprites.get(from).cloned() {
                sprites.entry(key.to_string()).or_insert(v);
            }
        };
        derive(&mut sprites, "genexwndbg", "plbg");
        derive(&mut sprites, "genexitembg", "plbg");
        derive(&mut sprites, "genexhdrbg", "plbg");
        derive(&mut sprites, "genexitemfg", "plnormal");
        derive(&mut sprites, "genexwndtext", "plnormal");
        derive(&mut sprites, "genexhdrtext", "plnormal");
        derive(&mut sprites, "genexbtntext", "plnormal");
        derive(&mut sprites, "genexselbg", "plselbg");
        derive(&mut sprites, "genexdivider", "plselbg");
    }

    // No button face of its own either: the library buttons borrowed the base
    // skin's grey one, with this skin's label colour on it (pink on grey, hard
    // to read, out of place). "none" makes the page draw them in the skin's
    // frame colour instead, with a label colour that reads on that face.
    if !sprites.contains_key("genexbtn") {
        sprites.insert("genexbtn".into(), "none".into());
        sprites.insert("genexbtnp".into(), "none".into());
        // drawn instead: a thin bevel, 1 px edge (see the Library's .ml-btn)
        sprites.insert("genexbtnw".into(), "1px".into());
        let frame = ["titlebarcolor", "genexwndbg", "plbg"]
            .iter()
            .find_map(|key| sprites.get(*key).and_then(|v| hex_rgb(v)));
        if let Some(frame) = frame {
            let own = sprites.get("genexbtntext").and_then(|v| hex_rgb(v));
            let text = button_label_colour(frame, own);
            sprites.insert(
                "genexbtntext".into(),
                format!("#{:02X}{:02X}{:02X}", text[0], text[1], text[2]),
            );
        }
    }

    Ok(sprites)
}

/// A colour PLEDIT.TXT gives (Normal=#00FF00 and the like), by its key
fn pledit_colour(text: &str, key: &str) -> Option<[u8; 3]> {
    text.lines().find_map(|line| {
        let (k, v) = line.split_once('=')?;
        if !k.trim().eq_ignore_ascii_case(key) {
            return None;
        }
        hex_rgb(v.trim().trim_matches('"').get(..7)?)
    })
}

fn hex_rgb(value: &str) -> Option<[u8; 3]> {
    let hex = value.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    Some([byte(0)?, byte(2)?, byte(4)?])
}

/// WCAG contrast ratio between two colours (1 = none, 21 = black on white).
pub(crate) fn contrast(a: [u8; 3], b: [u8; 3]) -> f64 {
    let luminance = |c: [u8; 3]| {
        let lin = |v: u8| {
            let s = v as f64 / 255.0;
            if s <= 0.03928 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2])
    };
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// The label colour for a library button drawn in the frame colour (the
/// page's face: 82 % frame, 18 % white): the skin's own if it reads well
/// there, else near-black or near-white, whichever reads better.
fn button_label_colour(frame: [u8; 3], own: Option<[u8; 3]>) -> [u8; 3] {
    let face = frame.map(|c| (c as f64 * 0.82 + 255.0 * 0.18).round() as u8);
    match own {
        Some(own) if contrast(own, face) >= 4.5 => own,
        _ => {
            let (dark, light) = ([16, 16, 20], [240, 242, 248]);
            if contrast(dark, face) >= contrast(light, face) { dark } else { light }
        }
    }
}

/// The plate the window titles sit on in a skin without GEN.BMP, 1x20: a
/// column of PLEDIT.BMP's titlebar tile (127..151) with its frame rows kept
/// (each row's commonest colour) and the rows the title covers (3..14) in the
/// tile's commonest colour there, so the title isn't drawn over the tile's
/// pattern (grip lines, a circuit board…). Also gives that colour.
fn pledit_title_plate(sheet: &image::DynamicImage) -> Option<(image::RgbImage, [u8; 3])> {
    use image::GenericImageView;
    if sheet.width() < 152 || sheet.height() < 20 {
        return None;
    }
    let commonest = |rows: std::ops::Range<u32>| -> [u8; 3] {
        let mut counts: HashMap<[u8; 3], u32> = HashMap::new();
        for y in rows {
            for x in 127..152 {
                let p = sheet.get_pixel(x, y).0;
                *counts.entry([p[0], p[1], p[2]]).or_default() += 1;
            }
        }
        // ties go to the same colour every time
        counts.into_iter().max_by_key(|&(c, n)| (n, c)).map(|(c, _)| c).unwrap_or([0, 0, 0])
    };
    const BAND: std::ops::Range<u32> = 3..15;
    let band = commonest(BAND);
    let mut plate = image::RgbImage::new(1, 20);
    for y in 0..20 {
        let c = if BAND.contains(&y) { band } else { commonest(y..y + 1) };
        plate.put_pixel(0, y, image::Rgb(c));
    }
    Some((plate, band))
}

/// Whether GEN.BMP's titlebar pieces (the top 20 rows, 155 wide) are really
/// drawn and the pressed close button (148,42 9x9) is on the sheet. A sheet
/// left in its background colour up there would draw an empty bar.
fn gen_titlebar_drawn(sheet: &image::RgbImage) -> bool {
    if sheet.width() < 157 || sheet.height() < 51 {
        return false;
    }
    let mut seen = std::collections::HashSet::new();
    for y in 0..20 {
        for x in 0..155 {
            seen.insert(sheet.get_pixel(x, y).0);
            if seen.len() >= 8 {
                return true;
            }
        }
    }
    false
}

/// GEN.BMP's title letters A-Z on row `y` (88 focused, 96 not), 7 rows tall,
/// as "x:width" pairs. They start at x=1, each ended by a column in the
/// colour at x=0 (as webamp reads them). None when the row doesn't hold 26
/// sensible letters, or when the cells are blank (all the same picture).
pub(crate) fn gen_letters(sheet: &image::RgbImage, y: u32) -> Option<String> {
    if sheet.height() < y + 7 {
        return None;
    }
    let background = *sheet.get_pixel(0, y);
    let mut cells = Vec::with_capacity(26);
    let mut x = 1;
    for _ in 0..26 {
        let mut end = x;
        while end < sheet.width() && *sheet.get_pixel(end, y) != background {
            end += 1;
        }
        if end == x || end - x > 16 || (end >= sheet.width() && cells.len() < 25) {
            return None;
        }
        cells.push((x, end - x));
        x = end + 1;
    }
    let pictures: std::collections::HashSet<Vec<[u8; 3]>> = cells
        .iter()
        .map(|&(x, w)| {
            (y..y + 7)
                .flat_map(|yy| (x..x + w).map(move |xx| (xx, yy)))
                .map(|(xx, yy)| sheet.get_pixel(xx, yy).0)
                .collect()
        })
        .collect();
    if pictures.len() < 13 {
        return None;
    }
    Some(cells.iter().map(|(x, w)| format!("{x}:{w}")).collect::<Vec<_>>().join(" "))
}

/// SPOTIAMP.TXT's `LibraryTitle=`: letters, digits, spaces and a little
/// punctuation (it ends up in CSS as a string), up to 32 of them.
fn library_title(text: &str) -> Option<String> {
    let value = text.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        key.trim().eq_ignore_ascii_case("LibraryTitle").then(|| value.trim())
    })?;
    let title: String = value
        .chars()
        .filter(|c| c.is_alphanumeric() || " +-&.!'".contains(*c))
        .take(32)
        .collect();
    let title = title.trim().to_string();
    (!title.is_empty()).then_some(title)
}

/// PLEDIT.TXT's Font=, as a quoted CSS font name; None for an empty or odd one.
fn skin_font(value: &str) -> Option<String> {
    let name = value.trim();
    let ok = !name.is_empty()
        && name.len() <= 40
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.'));
    ok.then(|| format!("\"{name}\""))
}

#[cfg(test)]
mod gen_tests {
    use super::*;

    fn sheet_of(name: &str) -> image::RgbImage {
        let (_, skin) = BUNDLED_SKINS.iter().find(|(n, _)| n.starts_with(name)).unwrap();
        image::load_from_memory(&zip_file(skin, "GEN.BMP").unwrap()).unwrap().to_rgb8()
    }

    #[test]
    fn reads_the_title_letters() {
        let sheet = sheet_of("Winamp5");
        assert!(gen_titlebar_drawn(&sheet));
        let letters = gen_letters(&sheet, 88).unwrap();
        let cells: Vec<&str> = letters.split(' ').collect();
        assert_eq!(cells.len(), 26);
        assert_eq!(cells[0], "1:8");
        assert!(gen_letters(&sheet, 96).is_some());
        // Bento draws the bar but leaves its letter cells blank
        let bento = sheet_of("Bento");
        assert!(gen_titlebar_drawn(&bento));
        assert_eq!(gen_letters(&bento, 88), None);
    }

    #[test]
    fn spotiamp_letters_are_whole() {
        // its letters were scrambled below row 91 (cyan lines under them)
        let sheet = sheet_of("Spotiamp+");
        let letters = gen_letters(&sheet, 88).unwrap();
        for cell in letters.split(' ') {
            let (x, w) = cell.split_once(':').unwrap();
            let (x, w): (u32, u32) = (x.parse().unwrap(), w.parse().unwrap());
            for y in [88u32, 96] {
                for yy in y..y + 7 {
                    for xx in x..x + w {
                        assert_ne!(sheet.get_pixel(xx, yy).0, [0, 198, 255], "{cell} row {yy}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_plain_plate_from_the_playlist_tile() {
        // a tile of grip lines (rows 6 and 10 bright) on navy, a frame row on top
        let mut sheet = image::RgbImage::from_pixel(280, 186, image::Rgb([40, 40, 90]));
        for x in 127..152 {
            sheet.put_pixel(x, 0, image::Rgb([200, 200, 200]));
            sheet.put_pixel(x, 6, image::Rgb([230, 230, 240]));
            sheet.put_pixel(x, 10, image::Rgb([230, 230, 240]));
        }
        let (plate, band) = pledit_title_plate(&image::DynamicImage::ImageRgb8(sheet)).unwrap();
        assert_eq!(band, [40, 40, 90]);
        assert_eq!(plate.get_pixel(0, 0).0, [200, 200, 200]); // the frame row stays
        assert_eq!(plate.get_pixel(0, 6).0, [40, 40, 90]); // the grip lines don't
        assert_eq!(plate.get_pixel(0, 10).0, [40, 40, 90]);
        assert!(pledit_title_plate(&image::DynamicImage::new_rgb8(100, 20)).is_none());
    }

    #[test]
    fn an_empty_sheet_is_no_titlebar() {
        let blank = image::RgbImage::from_pixel(194, 109, image::Rgb([0, 198, 255]));
        assert!(!gen_titlebar_drawn(&blank));
        assert_eq!(gen_letters(&blank, 88), None);
        assert!(!gen_titlebar_drawn(&image::RgbImage::new(100, 40)));
    }
}

#[cfg(test)]
mod skin_font_tests {
    use super::*;

    #[test]
    fn a_plain_font_name_only() {
        assert_eq!(skin_font(" Arial ").as_deref(), Some("\"Arial\""));
        assert_eq!(skin_font("MS Sans Serif").as_deref(), Some("\"MS Sans Serif\""));
        assert_eq!(skin_font("Arial\"; } body { x"), None);
        assert_eq!(skin_font(""), None);
    }
}

/// Winamp's own spectrum colours, for what a skin's VISCOLOR.TXT leaves out.
const BASE_VISCOLOR: [&str; 24] = [
    "0,0,0", "24,33,41", "239,49,16", "206,41,16", "214,90,0", "214,102,0", "214,115,0", "198,123,8",
    "222,165,24", "214,181,33", "189,222,41", "148,222,33", "41,206,16", "50,190,16", "57,181,16", "49,156,8",
    "41,148,0", "24,132,8", "255,255,255", "214,214,222", "181,189,189", "160,170,175", "148,156,165", "150,150,150",
];

/// VISCOLOR.TXT: a colour a line, "r,g,b," and a comment after it (0 the
/// background, 1 the dots, 2-17 the bars top to bottom, 18-22 the
/// oscilloscope, 23 the peaks). Skins write it loosely (spaces, tabs, no
/// trailing comma, a blank line here and there), so each line gives its first
/// three numbers. Many older skins stop at 23 (no peak colour): as in Winamp,
/// the base skin's fill in what's missing. Nothing at all gives None.
fn viscolor(text: &str) -> Option<String> {
    let mut colours = Vec::with_capacity(24);
    for line in text.lines() {
        let line = line.split("//").next().unwrap_or("");
        let rgb: Vec<u8> = line
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|t| !t.is_empty())
            .map_while(|t| t.parse::<u16>().ok().map(|v| v.min(255) as u8))
            .take(3)
            .collect();
        if rgb.len() == 3 {
            colours.push(format!("{},{},{}", rgb[0], rgb[1], rgb[2]));
        }
        if colours.len() == 24 {
            break;
        }
    }
    if colours.is_empty() {
        return None;
    }
    colours.extend(BASE_VISCOLOR[colours.len()..].iter().map(|c| c.to_string()));
    // spaces between them: a ";" can't be in a CSS variable
    Some(colours.join(" "))
}

/// A file from a skin archive by its name, in whatever folder (as skins nest
/// them), any case.
fn zip_file(bytes: &[u8], want: &str) -> Option<Vec<u8>> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).ok()?;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).ok()?;
        let Ok(full) = entry.name() else { continue };
        let name = full.rsplit(['/', '\\']).next().unwrap_or("").to_uppercase();
        if name == want {
            return read_capped(&mut entry).ok().flatten();
        }
    }
    None
}

/// The most one file of a skin may unpack to, and all of them together.
const MAX_SKIN_FILE: u64 = 16 * 1024 * 1024;
const MAX_SKIN_TOTAL: u64 = 64 * 1024 * 1024;

/// A file out of an archive, read no further than MAX_SKIN_FILE: None if it
/// goes on past that, whatever size its header claimed.
fn read_capped(entry: impl Read) -> std::io::Result<Option<Vec<u8>>> {
    let mut out = Vec::new();
    entry.take(MAX_SKIN_FILE + 1).read_to_end(&mut out)?;
    Ok((out.len() as u64 <= MAX_SKIN_FILE).then_some(out))
}

/// REGION.TXT: for a part of a window ([Normal] and [WindowShade] the main
/// window, [Equalizer] and [EqualizerWS] the EQ) the polygons it keeps, in
/// skin pixels: NumPoints the point count of each, PointList all the points.
/// Skins write it loosely (spaces, line breaks, "x,y, x,y"); a polygon of
/// fewer than 3 points is left out, a list that runs short gives nothing.
fn region(text: &str, section: &str) -> Option<Vec<Vec<(i32, i32)>>> {
    let mut current = String::new();
    let (mut counts, mut points) = (None::<Vec<i32>>, None::<Vec<i32>>);
    for line in text.lines() {
        let line = line.split(';').next().unwrap_or("").trim();
        if line.starts_with('[') {
            current = line.trim_matches(|c| c == '[' || c == ']').trim().to_ascii_lowercase();
            continue;
        }
        if current != section.to_ascii_lowercase() {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let numbers: Option<Vec<i32>> = value
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|t| !t.is_empty())
            .map(|t| t.parse::<i32>().ok())
            .collect();
        match key.trim().to_ascii_lowercase().as_str() {
            "numpoints" => counts = numbers,
            "pointlist" => points = numbers,
            _ => {}
        }
    }
    let (counts, points) = (counts?, points?);
    let mut polygons = Vec::new();
    let mut at = 0usize;
    for n in counts {
        let n = n.max(0) as usize;
        let end = at.checked_add(n * 2)?;
        if end > points.len() {
            return None;
        }
        if n >= 3 {
            polygons.push(points[at..end].chunks(2).map(|p| (p[0], p[1])).collect());
        }
        at = end;
    }
    (!polygons.is_empty()).then_some(polygons)
}

/// Shapes a window to the skin's REGION.TXT section, at the window's scale
/// (screen pixels per skin pixel). Without one, or with a built-in skin, the
/// window is a plain rectangle again. Gives whether it has a shape.
#[tauri::command]
pub fn apply_skin_region(window: tauri::WebviewWindow, section: String, scale: f64) -> Result<bool, String> {
    let polygons = if Settings::current().skin == "custom" {
        let files = SkinFiles::open(custom_skin_dir().ok_or("no config dir")?);
        files
            .read("REGION.TXT")
            .or_else(|| {
                let main = files.read("MAIN.BMP")?;
                zip_file(bundled_twin(&main)?, "REGION.TXT")
            })
            .and_then(|bytes| region(&String::from_utf8_lossy(&bytes), &section))
    } else {
        None
    };
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (window, scale, polygons);
        return Ok(false);
    }
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::Foundation::POINT;
        use windows::Win32::Graphics::Gdi::{CreatePolyPolygonRgn, SetWindowRgn, WINDING};
        let hwnd = window.hwnd().map_err(|e| e.to_string())?;
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        let shape = polygons.as_ref().map(|polygons| {
            let points: Vec<POINT> = polygons
                .iter()
                .flatten()
                .map(|&(x, y)| POINT { x: (x as f64 * scale).round() as i32, y: (y as f64 * scale).round() as i32 })
                .collect();
            let counts: Vec<i32> = polygons.iter().map(|p| p.len() as i32).collect();
            unsafe { CreatePolyPolygonRgn(points.as_ptr(), &counts, WINDING) }
        });
        // the system owns the region from here (and frees the one before)
        let taken = unsafe { SetWindowRgn(hwnd, shape, true) } != 0;
        Ok(polygons.is_some() && taken)
    }
}

#[cfg(test)]
mod region_tests {
    use super::*;

    #[test]
    fn reads_each_part_of_the_window() {
        let text = "[Normal]\r\nNumPoints=4, 3\r\nPointList=0,0, 275,0, 275,116, 0,116,  10,10 20,10 15,20\r\n\r\n[WindowShade]\nNumPoints=4\nPointList=0,0,275,0,275,14,0,14\n";
        let normal = region(text, "normal").unwrap();
        assert_eq!(normal.len(), 2);
        assert_eq!(normal[0], vec![(0, 0), (275, 0), (275, 116), (0, 116)]);
        assert_eq!(normal[1], vec![(10, 10), (20, 10), (15, 20)]);
        assert_eq!(region(text, "WindowShade").unwrap()[0][2], (275, 14));
        assert_eq!(region(text, "Equalizer"), None);
        // the list runs short: nothing rather than a wrong shape
        assert_eq!(region("[Normal]\nNumPoints=4\nPointList=0,0,1,1", "Normal"), None);
    }

    #[test]
    fn the_bundled_skins_with_a_shape_have_one() {
        let (_, bento) = BUNDLED_SKINS.iter().find(|(name, _)| name.starts_with("Bento")).unwrap();
        let text = String::from_utf8_lossy(&zip_file(bento, "REGION.TXT").unwrap()).into_owned();
        assert!(region(&text, "Normal").is_some());
    }
}

/// The bundled skin with this MAIN.BMP, if it's one of them.
fn bundled_twin(main: &[u8]) -> Option<&'static [u8]> {
    BUNDLED_SKINS
        .iter()
        .find(|(_, bytes)| zip_file(bytes, "MAIN.BMP").as_deref() == Some(main))
        .map(|(_, bytes)| *bytes)
}

#[cfg(test)]
mod viscolor_tests {
    use super::*;

    #[test]
    fn a_bundled_skin_unpacked_before_gets_its_colours_and_cursors_back() {
        let (_, spotiamp) = BUNDLED_SKINS.iter().find(|(name, _)| name.starts_with("Spotiamp")).unwrap();
        let twin = bundled_twin(&zip_file(spotiamp, "MAIN.BMP").unwrap()).unwrap();
        let colours = viscolor(&String::from_utf8_lossy(&zip_file(twin, "VISCOLOR.TXT").unwrap())).unwrap();
        assert!(colours.starts_with("12,12,14 40,40,44 "));
        assert!(bundled_twin(b"not a bundled skin").is_none());
        // a bundled skin with its own cursors
        let (_, sony) = BUNDLED_SKINS.iter().find(|(name, _)| name.starts_with("Sony CDX")).unwrap();
        let twin = bundled_twin(&zip_file(sony, "MAIN.BMP").unwrap()).unwrap();
        assert!(CURSORS.iter().filter(|c| zip_file(twin, &format!("{c}.CUR")).is_some()).count() > 10);
    }

    #[test]
    fn reads_the_24_colours_however_loosely_written() {
        let mut text = String::from("0,0,0, // color 0 = black\r\n24, 33 ,41 // dots\r\n\r\n");
        for i in 2..24 {
            text.push_str(&format!("\t{i},{},300,\n", i * 2));
        }
        let got = viscolor(&text).unwrap();
        let parts: Vec<&str> = got.split(' ').collect();
        assert_eq!(parts.len(), 24);
        assert_eq!(parts[0], "0,0,0");
        assert_eq!(parts[1], "24,33,41");
        assert_eq!(parts[23], "23,46,255"); // past 255: kept in range
        // an older skin's 23 (no peak colour), or fewer: Winamp's fill in
        let few = viscolor("1,2,3\n4,5,6").unwrap();
        assert!(few.starts_with("1,2,3 4,5,6 239,49,16 "));
        assert!(few.ends_with(" 150,150,150"));
        assert_eq!(few.split(' ').count(), 24);
        assert_eq!(viscolor("// just a comment\n"), None);
    }
}

#[cfg(test)]
mod library_title_tests {
    use super::*;

    #[test]
    fn reads_it_and_keeps_it_harmless() {
        assert_eq!(library_title("[Spotiamp+]\r\nLibraryTitle=LIBRARY\r\n").as_deref(), Some("LIBRARY"));
        assert_eq!(library_title("libraytitle=x\nlibrarytitle = My Music ").as_deref(), Some("My Music"));
        // nothing that could close the CSS string
        assert_eq!(library_title("LibraryTitle=A\"; }x{\\").as_deref(), Some("A x"));
        assert_eq!(library_title("LibraryTitle=  ").as_deref(), None);
        assert_eq!(library_title("[Spotiamp+]").as_deref(), None);
    }
}

/// The colour of TEXT.BMP's letters: the commonest colour that stands out
/// from the commonest one (the background). None when nothing does.
fn text_colour(sheet: &image::DynamicImage) -> Option<[u8; 3]> {
    let mut counts: HashMap<[u8; 3], u32> = HashMap::new();
    for p in sheet.to_rgb8().pixels() {
        *counts.entry(p.0).or_default() += 1;
    }
    let bg = *counts.iter().max_by_key(|(c, n)| (**n, **c))?.0;
    counts
        .into_iter()
        .filter(|(c, _)| contrast(*c, bg) >= 3.0)
        .max_by_key(|(c, n)| (*n, *c))
        .map(|(c, _)| c)
}

#[cfg(test)]
mod text_colour_tests {
    use super::*;

    #[test]
    fn the_letters_not_the_background_or_their_soft_edges() {
        let mut sheet = image::RgbImage::from_pixel(20, 6, image::Rgb([0, 0, 0]));
        for x in 0..12 {
            sheet.put_pixel(x, 2, image::Rgb([255, 160, 40])); // letters
        }
        for x in 0..4 {
            sheet.put_pixel(x, 3, image::Rgb([40, 24, 6])); // their dim edges
        }
        let sheet = image::DynamicImage::ImageRgb8(sheet);
        assert_eq!(text_colour(&sheet), Some([255, 160, 40]));
        // one colour only: nothing stands out
        let flat = image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(4, 4, image::Rgb([9, 9, 9])));
        assert_eq!(text_colour(&flat), None);
    }
}

#[cfg(test)]
mod button_label_tests {
    use super::*;

    #[test]
    fn keeps_a_readable_skin_colour_and_replaces_an_unreadable_one() {
        // light grey frame, the skin's dark label: kept
        assert_eq!(button_label_colour([200, 200, 200], Some([20, 20, 60])), [20, 20, 60]);
        // hot pink frame, a pale pink label: swapped for one that reads
        assert_eq!(button_label_colour([230, 80, 160], Some([255, 200, 230])), [16, 16, 20]);
        // dark frame, no label colour: light text
        assert_eq!(button_label_colour([30, 20, 40], None), [240, 242, 248]);
        assert_eq!(hex_rgb("#FF8000"), Some([255, 128, 0]));
        assert_eq!(hex_rgb("none"), None);
    }
}

#[cfg(test)]
mod skin_files_tests {
    use super::*;

    #[test]
    fn a_file_left_from_the_skin_before_is_ignored() {
        let dir = std::env::temp_dir().join(format!("spotiamp-skinfiles-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("MAIN.BMP"), b"main").unwrap();
        std::fs::write(dir.join("GENEX.BMP"), b"stale").unwrap();

        // no list yet (a skin put on by an older version): everything reads
        let files = SkinFiles::open(dir.clone());
        assert!(files.has("MAIN.BMP") && files.has("GENEX.BMP"));

        // listed: only what this skin brought
        std::fs::write(dir.join(SKIN_FILE_LIST), "MAIN.BMP\nPLEDIT.TXT").unwrap();
        let files = SkinFiles::open(dir.clone());
        assert_eq!(files.read("MAIN.BMP").as_deref(), Some(&b"main"[..]));
        assert!(!files.has("GENEX.BMP"));
        assert!(files.read("GENEX.BMP").is_none());
        // listed but not on disk
        assert!(!files.has("PLEDIT.TXT"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod size_cap_tests {
    use super::*;
    use std::io::{Cursor, Write};

    fn zip_of(name: &str, bytes: &[u8]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let packed = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        zip.start_file(name, packed).unwrap();
        zip.write_all(bytes).unwrap();
        zip.finish().unwrap().into_inner()
    }

    #[test]
    fn a_file_that_unpacks_to_too_much_is_not_read_whole() {
        // 17 MB of zeros pack to a few KB: a small download, a huge file
        let bomb = zip_of("skin/MAIN.BMP", &vec![0u8; MAX_SKIN_FILE as usize + 1024 * 1024]);
        assert!(bomb.len() < 100 * 1024);
        assert!(zip_file(&bomb, "MAIN.BMP").is_none());

        let fine = zip_of("skin/MAIN.BMP", b"BM a small picture");
        assert_eq!(zip_file(&fine, "MAIN.BMP").as_deref(), Some(&b"BM a small picture"[..]));
    }
}
