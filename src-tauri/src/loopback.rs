//! System-audio loopback capture for the Free (controller) mode visualizer.
//!
//! In controller mode there's no librespot sink to tap for a spectrum, so the
//! audio never passes through us. Instead we open the default OUTPUT device as
//! a WASAPI loopback INPUT stream (cpal enables loopback when you build an
//! input stream on a render device) and feed those samples into the same
//! audioviz spectrum the normal visualizer uses.
//!
//! The cpal stream is `!Send`, so it's built and parked on a dedicated thread;
//! the spectrum is shared through an `Arc<Mutex<Visualizer>>` the command reads.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::visualizer::Visualizer;

type SharedViz = Arc<Mutex<Visualizer>>;

/// Free Mode's own player (local files and stations): while it plays, the
/// visualizer shows its sound rather than the PC's, so a video playing in a
/// browser at the same time stays out of it.
static OWN: OnceLock<(SharedViz, Arc<AtomicBool>)> = OnceLock::new();

pub fn set_own_player(viz: SharedViz, playing: Arc<AtomicBool>) {
    let _ = OWN.set((viz, playing));
}

fn own_playing() -> Option<SharedViz> {
    OWN.get().filter(|(_, playing)| playing.load(Ordering::Relaxed)).map(|(viz, _)| viz.clone())
}

fn publish(viz: Option<SharedViz>) {
    if let Ok(mut guard) = shared().lock() {
        *guard = viz;
    }
}

/// The capture's visualizer, once it's running.
fn shared() -> &'static Mutex<Option<SharedViz>> {
    static VIZ: Mutex<Option<SharedViz>> = Mutex::new(None);
    &VIZ
}

/// Start the loopback capture once. Safe to call repeatedly — after the first
/// success it does nothing.
#[cfg(target_os = "windows")]
fn start_capture() {
    // Already running? (one capture thread, whatever it's recording; it
    // keeps trying a device that wouldn't open)
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }

    std::thread::spawn(|| {
        use std::time::{Duration, Instant};
        // Follow the default output device instead of binding to whichever one
        // happened to be default at startup: plugging in headphones changes it,
        // and a stream left on the old device just captures silence — which
        // looked exactly like "the visualizer doesn't work".
        let mut open: Option<(cpal::Stream, String)> = None;
        // In Free Mode, the app it follows, recorded alone (app_audio.rs)
        let mut app: Option<AppRecording> = None;
        let mut refused: Option<u32> = None;
        let mut next_look = Instant::now();
        let mut samples = Vec::new();
        loop {
            if Instant::now() >= next_look {
                next_look = Instant::now() + Duration::from_secs(2);
                let target = crate::smtc::followed_app().and_then(|id| crate::app_audio::process_for(&id));
                if target != app.as_ref().map(|a| a.pid) {
                    app = None;
                    if let Some(pid) = target.filter(|pid| Some(*pid) != refused) {
                        match crate::app_audio::Capture::open(pid) {
                            Ok(capture) => {
                                let viz = Arc::new(Mutex::new(Visualizer::with_sample_rate(crate::app_audio::RATE)));
                                open = None;
                                publish(Some(viz.clone()));
                                log::info!("loopback: recording only the app Free Mode follows (process {pid})");
                                app = Some(AppRecording {
                                    pid,
                                    capture,
                                    feed: Box::new(feeder(viz, crate::app_audio::CHANNELS)),
                                });
                            }
                            Err(e) => {
                                log::info!("loopback: can't record process {pid} alone ({e}); recording everything");
                                refused = Some(pid);
                            }
                        }
                    }
                }
                if app.is_none() {
                    let current = default_device_name();
                    let changed = match (&open, &current) {
                        (Some((_, name)), Some(now)) => name != now,
                        (None, Some(_)) => true,
                        (Some(_), None) => true,
                        (None, None) => false,
                    };
                    if changed {
                        // Drop the previous stream first so the old device is released.
                        open = None;
                        publish(None);
                        if let Some((stream, viz, name, rate)) = open_default_device() {
                            publish(Some(viz));
                            log::info!("loopback: capturing '{name}' at {rate} Hz");
                            open = Some((stream, name));
                        }
                    }
                }
            }
            match app.as_mut() {
                Some(recording) => {
                    samples.clear();
                    if recording.capture.read(&mut samples).is_err() {
                        // the app went away: look again now
                        app = None;
                        next_look = Instant::now();
                    } else if !samples.is_empty() {
                        (recording.feed)(&samples);
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                None => std::thread::sleep(Duration::from_millis(100)),
            }
        }
    });
}

/// Hands captured sound on to a visualizer (see `feeder`).
#[cfg(target_os = "windows")]
type Feed = Box<dyn FnMut(&[f32])>;

#[cfg(target_os = "windows")]
struct AppRecording {
    pid: u32,
    capture: crate::app_audio::Capture,
    feed: Feed,
}

#[cfg(target_os = "windows")]
fn default_device_name() -> Option<String> {
    use cpal::traits::{DeviceTrait, HostTrait};
    cpal::default_host()
        .default_output_device()
        .and_then(|d| d.name().ok())
}

/// Turns captured sound (interleaved, `channels` wide) into the spectrum's input.
fn feeder(viz: SharedViz, channels: usize) -> impl FnMut(&[f32]) + Send + 'static {
    // Downmix to mono, then normalise before handing samples to the spectrum.
    //
    // Loopback is captured *after* the system volume, so it arrives far quieter
    // than the decoded audio the Premium path feeds in — at a normal listening
    // level the bars came out around 2% of usable height, which looked like the
    // visualizer simply not reacting. A fast-attack, slow-decay peak follower
    // scales it back up, so the display reads the same whether the system
    // volume is at 10% or 100%.
    let mut peak = 0.0f32;
    move |data: &[f32]| {
        let mut mono: Vec<f32> = if channels <= 1 {
            data.to_vec()
        } else {
            data.chunks(channels)
                .map(|frame| frame.iter().sum::<f32>() / channels as f32)
                .collect()
        };
        let block_peak = mono.iter().fold(0.0f32, |m, &x| m.max(x.abs()));
        peak = peak.max(block_peak) * 0.999 + block_peak * 0.001;
        let gain = if peak > 0.0005 {
            (0.6 / peak).clamp(1.0, 60.0)
        } else {
            1.0 // silence: leave it alone rather than amplifying noise
        };
        for sample in &mut mono {
            *sample = (*sample * gain).clamp(-1.0, 1.0);
        }
        if let Ok(mut v) = viz.lock() {
            v.push_mono(mono);
        }
    }
}

/// Open a loopback capture on the current default output device.
#[cfg(target_os = "windows")]
fn open_default_device() -> Option<(cpal::Stream, Arc<Mutex<Visualizer>>, String, u32)> {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

    let device = cpal::default_host().default_output_device()?;
    let name = device.name().unwrap_or_else(|_| "?".to_string());
    // cpal rejects default_input_config() on a render device, but building an
    // input stream on one still enables loopback — so take the format from the
    // output config.
    let config = match device.default_output_config() {
        Ok(config) => config,
        Err(e) => {
            log::warn!("loopback: no output config for '{name}' ({e:?})");
            return None;
        }
    };
    let sample_rate = config.sample_rate().0;
    let channels = config.channels() as usize;
    let sample_format = config.sample_format();

    let viz = Arc::new(Mutex::new(Visualizer::with_sample_rate(sample_rate)));
    let viz_cb = viz.clone();

    let mut process = feeder(viz_cb, channels);

    let err_fn = |e| log::warn!("loopback stream error: {e:?}");
    let cfg: cpal::StreamConfig = config.into();

    let stream = match sample_format {
        cpal::SampleFormat::F32 => {
            device.build_input_stream(&cfg, move |data: &[f32], _| process(data), err_fn, None)
        }
        cpal::SampleFormat::I16 => device.build_input_stream(
            &cfg,
            move |data: &[i16], _| {
                let f: Vec<f32> = data.iter().map(|&s| s as f32 / 32768.0).collect();
                process(&f);
            },
            err_fn,
            None,
        ),
        cpal::SampleFormat::U16 => device.build_input_stream(
            &cfg,
            move |data: &[u16], _| {
                let f: Vec<f32> = data
                    .iter()
                    .map(|&s| (s as f32 - 32768.0) / 32768.0)
                    .collect();
                process(&f);
            },
            err_fn,
            None,
        ),
        other => {
            log::warn!("loopback: unsupported sample format {other:?}");
            return None;
        }
    };

    let stream = match stream {
        Ok(stream) => stream,
        Err(e) => {
            log::warn!("loopback: could not build stream on '{name}' ({e:?})");
            return None;
        }
    };
    if let Err(e) = stream.play() {
        log::warn!("loopback: could not start stream on '{name}' ({e:?})");
        return None;
    }
    Some((stream, viz, name, sample_rate))
}

#[cfg(not(target_os = "windows"))]
fn start_capture() {}

#[tauri::command]
pub fn start_loopback() {
    start_capture();
}

/// The current spectrum, in the same `(freq, volume)` shape the player's
/// `take_latest_spectrum` returns, so the visualizer surfaces can poll either
/// one interchangeably. Empty until capture is running (or while nothing plays,
/// which loopback reports as no data — the visualizer idles, as it should).
/// The waveform, like the player's `take_latest_waveform`; silence until
/// capture is running.
#[tauri::command]
pub fn loopback_waveform() -> tauri::ipc::Response {
    let silence = || vec![128u8; crate::visualizer::WAVE_LEN * 3];
    let handle = own_playing().or_else(|| shared().lock().ok().and_then(|g| g.clone()));
    let bytes = match handle {
        Some(viz) => viz.lock().map(|v| v.waveform_bytes()).unwrap_or_else(|_| silence()),
        None => silence(),
    };
    tauri::ipc::Response::new(bytes)
}

#[tauri::command]
pub fn loopback_spectrum() -> Vec<(f32, f32)> {
    let handle = own_playing().or_else(|| shared().lock().ok().and_then(|g| g.clone()));
    match handle {
        Some(viz) => viz
            .lock()
            .map(|mut v| v.take_latest_spectrum())
            .unwrap_or_default(),
        None => Vec::new(),
    }
}
