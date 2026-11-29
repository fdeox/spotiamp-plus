//! Local-file playback (0.7.0): play an MP3/FLAC/AAC/WAV from disk through the
//! same EQ + visualizer the Spotify path uses, so a local track and a Spotify
//! track behave the same in the player.
//!
//! Proven feasible first in an isolated probe: symphonia (already in the tree)
//! decodes the file, a background thread fills a ring buffer, and a cpal output
//! stream plays it gap-free while a tap in the callback carries the samples to
//! the EQ and the visualizer.
//!
//! Shape mirrors `SpotifyPlayer` (`load`/`play`/`pause`/`stop`/`seek`, a
//! position/state to poll, an event queue) so the rest of the app drives a
//! local track the same way. Separate from the librespot path: nothing here
//! touches Spotify playback.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI16, AtomicU16, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

use crate::eq::{EqProcessor, EqState};
use crate::visualizer::Visualizer;

/// What the worker reports back, matching the shape of the librespot player's
/// events so the frontend can treat local and Spotify tracks alike.
#[derive(Debug, Clone, serde::Serialize)]
pub enum LocalEvent {
    Playing { position_ms: u32 },
    Paused { position_ms: u32 },
    Stopped,
    EndOfTrack,
    Position { position_ms: u32 },
    /// The file couldn't be opened or decoded.
    Failed { path: PathBuf, reason: String },
    /// A radio station (radio.rs) said its name or moved to another song.
    StreamInfo { station: String, title: String, kbps: u32, sample_rate: u32 },
}

/// A radio station's link rather than a file (Ctrl+L, radio.rs).
pub fn is_stream(path: &std::path::Path) -> bool {
    let s = path.to_string_lossy().to_ascii_lowercase();
    s.starts_with("http://") || s.starts_with("https://")
}

enum Command {
    Load(PathBuf),
    Play,
    Pause,
    Stop,
    Seek(u32),
}

/// Handle the app holds. Commands are queued to the worker thread; events and
/// the spectrum are read back through shared state.
pub struct LocalPlayer {
    cmd: mpsc::Sender<Command>,
    events: Arc<Mutex<VecDeque<LocalEvent>>>,
    position_ms: Arc<AtomicU64>,
    playing: Arc<AtomicBool>,
    duration_ms: Arc<AtomicU64>,
    /// the player's volume (0-100) and balance (-100 left .. 100 right),
    /// applied to the output like the Spotify path does
    volume: Arc<AtomicU16>,
    balance: Arc<AtomicI16>,
    /// Moves on with every load and stop: a station still being read (which
    /// can keep the worker waiting on the network) lets go at once.
    generation: Arc<AtomicU64>,
}

impl LocalPlayer {
    /// Share the SAME `EqState` and `Visualizer` the Spotify sink uses, so EQ
    /// settings and the spectrum window carry over to local playback unchanged.
    pub fn new(eq: Arc<Mutex<EqState>>, visualizer: Arc<Mutex<Visualizer>>) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let events = Arc::new(Mutex::new(VecDeque::new()));
        let position_ms = Arc::new(AtomicU64::new(0));
        let playing = Arc::new(AtomicBool::new(false));
        let duration_ms = Arc::new(AtomicU64::new(0));
        let volume = Arc::new(AtomicU16::new(100));
        let balance = Arc::new(AtomicI16::new(0));
        let generation = Arc::new(AtomicU64::new(0));

        let worker = Worker {
            eq,
            visualizer,
            events: events.clone(),
            position_ms: position_ms.clone(),
            playing: playing.clone(),
            duration_ms: duration_ms.clone(),
            volume: volume.clone(),
            balance: balance.clone(),
            generation: generation.clone(),
        };
        std::thread::Builder::new()
            .name("local-player".into())
            .spawn(move || worker.run(cmd_rx))
            .expect("spawn local-player thread");

        Self {
            cmd: cmd_tx,
            events,
            position_ms,
            playing,
            duration_ms,
            volume,
            balance,
            generation,
        }
    }

    pub fn set_volume(&self, volume: u16) {
        self.volume.store(volume.min(100), Ordering::Relaxed);
    }
    pub fn set_balance(&self, balance: f32) {
        self.balance.store((balance.clamp(-1.0, 1.0) * 100.0).round() as i16, Ordering::Relaxed);
    }

    pub fn load(&self, path: PathBuf) {
        self.generation.fetch_add(1, Ordering::Relaxed);
        let _ = self.cmd.send(Command::Load(path));
    }
    pub fn play(&self) {
        let _ = self.cmd.send(Command::Play);
    }
    pub fn pause(&self) {
        let _ = self.cmd.send(Command::Pause);
    }
    pub fn stop(&self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
        let _ = self.cmd.send(Command::Stop);
    }
    pub fn seek(&self, position_ms: u32) {
        let _ = self.cmd.send(Command::Seek(position_ms));
    }

    pub fn position_ms(&self) -> u32 {
        self.position_ms.load(Ordering::Relaxed) as u32
    }
    pub fn duration_ms(&self) -> u32 {
        self.duration_ms.load(Ordering::Relaxed) as u32
    }
    pub fn is_playing(&self) -> bool {
        self.playing.load(Ordering::Relaxed)
    }
    /// The same flag, for code that can't reach the player (loopback.rs).
    pub fn playing_flag(&self) -> Arc<AtomicBool> {
        self.playing.clone()
    }

    /// Drain queued events (the app forwards them to the player window, the way
    /// it forwards the librespot event channel).
    pub fn take_events(&self) -> Vec<LocalEvent> {
        self.events.lock().map(|mut q| q.drain(..).collect()).unwrap_or_default()
    }
}

/// The output device to play through: the one the user picked for Spotify
/// (saved in settings), else the system default. Keeping local files on the
/// chosen device matters when the system default is a virtual/monitor output.
fn select_output_device() -> Option<cpal::Device> {
    let host = cpal::default_host();
    // clone the name out first so the settings aren't locked while the audio
    // devices are listed (that can take a while)
    let picked = crate::settings::Settings::current().player.audio_device.clone();
    picked
        .and_then(|name| {
            host.output_devices().ok().and_then(|mut devs| {
                devs.find(|d| d.name().map(|n| n == name).unwrap_or(false))
            })
        })
        .or_else(|| host.default_output_device())
}

/// Streaming linear resampler + channel remap, from the file's rate/channels to
/// the output device's. It exists because a file whose sample rate the device
/// can't play natively used to fail to open the stream at all (silent stop);
/// now it's converted to a rate the device does support. Linear is modest
/// quality but reliable and dependency-free, and it only kicks in on a mismatch.
struct Resampler {
    /// Input frames advanced per output frame (in_rate / out_rate).
    step: f64,
    in_ch: usize,
    out_ch: usize,
    /// Interleaved input frames not yet fully consumed.
    buf: VecDeque<f32>,
    /// Fractional read position within `buf`, in frames.
    pos: f64,
}

impl Resampler {
    fn new(in_rate: u32, out_rate: u32, in_ch: usize, out_ch: usize) -> Self {
        Self {
            step: in_rate as f64 / out_rate.max(1) as f64,
            in_ch: in_ch.max(1),
            out_ch: out_ch.max(1),
            buf: VecDeque::new(),
            pos: 0.0,
        }
    }

    /// Feed interleaved input frames (`in_ch` each) and append interleaved output
    /// frames (`out_ch` each) to `out`.
    fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        self.buf.extend(input.iter().copied());
        let frames = self.buf.len() / self.in_ch;
        // Need frame i+1 to interpolate toward, so stop one short of the end.
        while (self.pos as usize) + 1 < frames {
            let i = self.pos as usize;
            let frac = (self.pos - i as f64) as f32;
            for c in 0..self.out_ch {
                let sc = c.min(self.in_ch - 1); // map/duplicate channels
                let a = self.buf[i * self.in_ch + sc];
                let b = self.buf[(i + 1) * self.in_ch + sc];
                out.push(a + (b - a) * frac);
            }
            self.pos += self.step;
        }
        // Drop the input frames we've moved past, keep the fractional remainder.
        let consumed = self.pos as usize;
        if consumed > 0 {
            self.buf.drain(0..consumed * self.in_ch);
            self.pos -= consumed as f64;
        }
    }
}

/// A file opened and ready to decode, plus the cpal stream playing it.
struct Active {
    /// Where the sound comes from and what decodes it (decoding.rs).
    source: crate::decoding::Source,
    /// The last piece decoded, reused.
    decoded: Vec<f32>,
    /// Output stream rate (what the ring holds and the callback plays).
    sample_rate: u32,
    out_channels: usize,
    ring: Arc<Mutex<VecDeque<f32>>>,
    frames_played: Arc<AtomicU64>,
    finished_ring: Arc<AtomicBool>,
    _stream: cpal::Stream,
    ended_sent: bool,
    /// Set when the sound's rate/channels differ from the output device's.
    resampler: Option<Resampler>,
    /// The rate and channels the resampler was made for: known from the
    /// first piece decoded (HE-AAC turns 22 kHz mono into 44 kHz stereo).
    resampler_for: Option<(u32, usize)>,
    /// Scratch for resampled output, reused across packets.
    resample_out: Vec<f32>,
    /// A radio station's name and song (None for a file).
    stream: Option<Arc<Mutex<crate::radio::StreamMeta>>>,
    /// The file's own sample rate (for a station's readout).
    source_rate: u32,
    /// The player's generation when this was opened.
    generation: u64,
    /// How much decoded audio to keep ahead (samples): a station's sound
    /// comes only as fast as it plays, so it gets seconds, a file a moment.
    lead: usize,
}

struct Worker {
    eq: Arc<Mutex<EqState>>,
    visualizer: Arc<Mutex<Visualizer>>,
    events: Arc<Mutex<VecDeque<LocalEvent>>>,
    position_ms: Arc<AtomicU64>,
    playing: Arc<AtomicBool>,
    duration_ms: Arc<AtomicU64>,
    volume: Arc<AtomicU16>,
    balance: Arc<AtomicI16>,
    generation: Arc<AtomicU64>,
}

impl Worker {
    fn emit(&self, event: LocalEvent) {
        if let Ok(mut q) = self.events.lock() {
            q.push_back(event);
        }
    }

    fn run(self, cmd_rx: mpsc::Receiver<Command>) {
        let mut active: Option<Active> = None;

        loop {
            // Drain any pending commands without blocking, so decoding stays
            // responsive; block only when there's nothing to do.
            let cmd = if active.is_some() {
                cmd_rx.try_recv().ok()
            } else {
                cmd_rx.recv().ok()
            };

            match cmd {
                Some(Command::Load(path)) => {
                    // (before opening: the file's container may say its length)
                    self.duration_ms.store(0, Ordering::Relaxed);
                    let asked_at = self.generation.load(Ordering::Relaxed);
                    match self.open(&path) {
                        Ok(a) => {
                            self.position_ms.store(0, Ordering::Relaxed);
                            self.playing.store(true, Ordering::Relaxed);
                            active = Some(a);
                            self.emit(LocalEvent::Playing { position_ms: 0 });
                        }
                        Err(reason) => {
                            active = None;
                            self.playing.store(false, Ordering::Relaxed);
                            if self.generation.load(Ordering::Relaxed) != asked_at {
                                // let go while connecting (another song, a stop):
                                // not a failure to tell anyone about
                                log::info!("local open of '{}' let go ({reason})", path.display());
                            } else {
                                log::warn!("local open failed for '{}': {}", path.display(), reason);
                                self.emit(LocalEvent::Failed { path, reason });
                            }
                        }
                    }
                }
                Some(Command::Play) => {
                    if active.is_some() {
                        self.playing.store(true, Ordering::Relaxed);
                        self.emit(LocalEvent::Playing {
                            position_ms: self.position_ms.load(Ordering::Relaxed) as u32,
                        });
                    }
                }
                Some(Command::Pause) => {
                    if active.is_some() {
                        self.playing.store(false, Ordering::Relaxed);
                        self.emit(LocalEvent::Paused {
                            position_ms: self.position_ms.load(Ordering::Relaxed) as u32,
                        });
                    }
                }
                Some(Command::Stop) => {
                    active = None;
                    self.playing.store(false, Ordering::Relaxed);
                    self.position_ms.store(0, Ordering::Relaxed);
                    self.emit(LocalEvent::Stopped);
                }
                Some(Command::Seek(ms)) => {
                    if let Some(a) = active.as_mut() {
                        self.seek(a, ms);
                    }
                }
                None if active.is_none() => break, // sender dropped
                None => {}
            }

            // Keep the current file's ring topped up and advance the clock.
            if let Some(a) = active.as_mut() {
                let ended = self.pump(a);
                // Position from frames actually played out (not decoded ahead).
                let played = a.frames_played.load(Ordering::Relaxed);
                let pos = (played * 1000 / a.sample_rate.max(1) as u64) as u32;
                self.position_ms.store(pos as u64, Ordering::Relaxed);
                if self.playing.load(Ordering::Relaxed) {
                    self.emit(LocalEvent::Position { position_ms: pos });
                }
                if let Some(meta) = &a.stream {
                    let mut meta = meta.lock().unwrap_or_else(|e| e.into_inner());
                    if meta.changed {
                        meta.changed = false;
                        let info = LocalEvent::StreamInfo {
                            station: meta.station.clone(),
                            title: meta.title.clone(),
                            kbps: meta.kbps,
                            sample_rate: a.source_rate,
                        };
                        drop(meta);
                        self.emit(info);
                    }
                }
                // a station let go for the next song or a stop hasn't ended
                let let_go = a.stream.is_some() && self.generation.load(Ordering::Relaxed) != a.generation;
                if ended && !a.ended_sent && !let_go {
                    a.ended_sent = true;
                    self.playing.store(false, Ordering::Relaxed);
                    self.emit(LocalEvent::EndOfTrack);
                }
                // ~60 Hz service loop; the cpal callback runs independently.
                std::thread::sleep(std::time::Duration::from_millis(16));
            }
        }
    }

    /// Open a file, build its cpal stream, and return the active state. The
    /// stream's callback is where EQ runs and the visualizer is fed.
    fn open(&self, path: &PathBuf) -> Result<Active, String> {
        use crate::decoding::Source;
        let generation = self.generation.load(Ordering::Relaxed);
        let is_aac_file = path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("aac"));
        // AAC in ADTS (a station, an .aac file) goes to rusty_aac frame by
        // frame; the rest is probed by symphonia
        let (source, station) = if is_stream(path) {
            let tuned = crate::radio::open(&path.to_string_lossy(), self.generation.clone())?;
            let source = if tuned.aac {
                let mut source = Source::adts(Box::new(tuned.audio), None);
                if !source.finds_sound() {
                    return Err("the station didn't send any sound Spotiamp+ can play".into());
                }
                source
            } else {
                self.probe(tuned.audio, &tuned.hint, "the station didn't send any sound Spotiamp+ can play")?
            };
            (source, Some(tuned.meta))
        } else if is_aac_file {
            let file = std::fs::File::open(path).map_err(|e| format!("open: {e}"))?;
            let mut source = Source::adts(Box::new(file), Some(path.clone()));
            if !source.finds_sound() {
                return Err("unsupported: no AAC in it Spotiamp+ can read".into());
            }
            (source, None)
        } else if is_wma(path) {
            (self.open_mf(path)?, None)
        } else {
            let file = std::fs::File::open(path).map_err(|e| format!("open: {e}"))?;
            let mss = MediaSourceStream::new(Box::new(file), Default::default());
            let mut hint = Hint::new();
            if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                hint.with_extension(ext);
            }
            // what symphonia turns away, Windows may still play
            match self.probe(mss, &hint, "") {
                Ok(source) => (source, None),
                Err(e) => (self.open_mf(path).map_err(|_| e)?, None),
            }
        };

        let ring: Arc<Mutex<VecDeque<f32>>> = Arc::new(Mutex::new(VecDeque::with_capacity(1 << 18)));
        let frames_played = Arc::new(AtomicU64::new(0));
        let finished_ring = Arc::new(AtomicBool::new(false));

        // Pick the output device (the one chosen for Spotify, else the system
        // default) and use its OWN default config. Forcing the file's exact rate
        // on a device that can't do it is what made some files fail to open (a
        // silent stop with no log). Anything that doesn't match is resampled.
        // The chosen device can be listed and still not play (a wireless
        // headset switched off: "device no longer available"), which made
        // every local file fail to open with nothing heard; then the system
        // default plays instead.
        let mut devices = vec![select_output_device().ok_or("no output device")?];
        if let Some(default) = cpal::default_host().default_output_device()
            && default.name().ok() != devices[0].name().ok()
        {
            devices.push(default);
        }
        let mut failures = Vec::new();
        let mut opened = None;
        for device in devices {
            let name = device.name().unwrap_or_else(|_| "?".into());
            let attempt = (|| -> Result<_, String> {
                let out_cfg = device
                    .default_output_config()
                    .map_err(|e| format!("no output config: {e}"))?;
                let out_rate = out_cfg.sample_rate().0;
                let out_channels = (out_cfg.channels() as usize).max(1);

                // Log the format decision so a "plays nothing" report is diagnosable
                // from spotiamp.log (device chosen, who decodes; the sound's own rate
                // is known from its first piece, and resampled if it differs).
                log::info!(
                    "local open: '{}' ({}) -> device '{}' {} Hz {} ch ({} fmt)",
                    path.display(),
                    source.kind(),
                    name,
                    out_rate,
                    out_channels,
                    out_cfg.sample_format(),
                );

                // A station: ~1.5 s of sound gathered before it plays, and again after
                // the network falls behind, so it waits in silence instead of
                // stuttering (Winamp buffers a stream the same way).
                let per_second = out_rate as usize * out_channels;
                let (lead, prebuffer) = if station.is_some() { (per_second * 4, per_second * 3 / 2) } else { (1 << 16, 0) };
                let stream = self.build_stream(&device, out_rate, out_channels, &ring, &frames_played, prebuffer)?;
                Ok((stream, out_rate, out_channels, lead))
            })();
            match attempt {
                Ok(done) => {
                    opened = Some(done);
                    break;
                }
                Err(e) => {
                    log::warn!("local open: '{name}' won't play ({e})");
                    failures.push(format!("{name}: {e}"));
                }
            }
        }
        let (stream, out_rate, out_channels, lead) = opened.ok_or_else(|| failures.join("; "))?;

        Ok(Active {
            source,
            decoded: Vec::new(),
            sample_rate: out_rate,
            out_channels,
            ring,
            frames_played,
            finished_ring,
            _stream: stream,
            ended_sent: false,
            resampler: None,
            resampler_for: None,
            resample_out: Vec::new(),
            stream: station,
            source_rate: 0,
            generation,
            lead,
        })
    }

    /// A file for Windows' own decoders (mf.rs): WMA, or one symphonia
    /// turned away. The length comes from the file.
    #[cfg(target_os = "windows")]
    fn open_mf(&self, path: &std::path::Path) -> Result<crate::decoding::Source, String> {
        let (source, duration_ms) = crate::mf::MfSource::open(path)?;
        self.duration_ms.store(duration_ms as u64, Ordering::Relaxed);
        Ok(crate::decoding::Source::MediaFoundation(source))
    }
    #[cfg(not(target_os = "windows"))]
    fn open_mf(&self, _path: &std::path::Path) -> Result<crate::decoding::Source, String> {
        Err("unsupported: WMA plays on Windows only".into())
    }

    /// symphonia's look at a file or stream: its first audio track, its
    /// length when the container says it, and what decodes it.
    fn probe(&self, mss: MediaSourceStream, hint: &Hint, unplayable: &str) -> Result<crate::decoding::Source, String> {
        let probed = symphonia::default::get_probe()
            .format(hint, mss, &FormatOptions::default(), &MetadataOptions::default())
            .map_err(|e| if unplayable.is_empty() { format!("unsupported: {e}") } else { unplayable.to_string() })?;
        let format = probed.format;
        let track = format
            .tracks()
            .iter()
            .find(|t| t.codec_params.sample_rate.is_some())
            .ok_or("no audio track")?
            .clone();
        // Report duration if the container knows it (for the seek bar).
        if let (Some(n), Some(tb)) = (track.codec_params.n_frames, track.codec_params.time_base) {
            let t = tb.calc_time(n);
            let ms = (t.seconds as f64 + t.frac) * 1000.0;
            self.duration_ms.store(ms as u64, Ordering::Relaxed);
        }
        crate::decoding::Source::probed(format, &track)
    }

    /// cpal output stream at the device's own supported rate/channels. The
    /// callback pulls decoded (and, when rates differ, resampled) samples, runs
    /// the EQ in place (reusing `EqProcessor`, live settings), and pushes the
    /// result to the visualizer — the same order the Spotify sink uses.
    fn build_stream(
        &self,
        device: &cpal::Device,
        out_rate: u32,
        out_channels: usize,
        ring: &Arc<Mutex<VecDeque<f32>>>,
        frames_played: &Arc<AtomicU64>,
        prebuffer: usize,
    ) -> Result<cpal::Stream, String> {
        // a station gathering its buffer: silence until it's there
        let mut buffering = prebuffer > 0;
        let config = cpal::StreamConfig {
            channels: out_channels as u16,
            sample_rate: cpal::SampleRate(out_rate),
            buffer_size: cpal::BufferSize::Default,
        };

        let ring = ring.clone();
        let frames_played = frames_played.clone();
        let eq = self.eq.clone();
        let visualizer = self.visualizer.clone();
        let playing = self.playing.clone();
        let volume = self.volume.clone();
        let balance = self.balance.clone();

        let mut eq_proc = EqProcessor::new();
        let mut scratch: Vec<f64> = Vec::new();
        let ch = out_channels;

        let stream = device
            .build_output_stream(
                &config,
                move |out: &mut [f32], _| {
                    // Paused: output silence, don't consume the ring, freeze the
                    // clock. (Play resumes exactly where it left off.)
                    if !playing.load(Ordering::Relaxed) {
                        out.iter_mut().for_each(|s| *s = 0.0);
                        return;
                    }
                    if prebuffer > 0 {
                        let have = ring.lock().unwrap().len();
                        if buffering && have >= prebuffer {
                            buffering = false;
                        } else if !buffering && have == 0 {
                            buffering = true;
                        }
                        if buffering {
                            out.iter_mut().for_each(|s| *s = 0.0);
                            return;
                        }
                    }

                    let mut got = 0usize;
                    {
                        let mut buf = ring.lock().unwrap();
                        for s in out.iter_mut() {
                            if let Some(v) = buf.pop_front() {
                                *s = v;
                                got += 1;
                            } else {
                                *s = 0.0; // underrun / end: silence
                            }
                        }
                    }

                    // EQ in place (f64), matching the Spotify sink. Only over the
                    // frames we actually pulled, so trailing silence stays clean.
                    if got > 0 {
                        if scratch.len() < got {
                            scratch.resize(got, 0.0);
                        }
                        for i in 0..got {
                            scratch[i] = out[i] as f64;
                        }
                        if let Ok(state) = eq.lock() {
                            eq_proc.process(&state, &mut scratch[..got]);
                        }
                        for i in 0..got {
                            out[i] = scratch[i] as f32;
                        }
                        // the visualizer sees it before the volume, so the bars
                        // read the same at any level (as on the Spotify path)
                        if let Ok(mut v) = visualizer.lock() {
                            v.push_samples(&out[..got]);
                        }
                        let gain = crate::sink::volume_amplitude(volume.load(Ordering::Relaxed)) as f32;
                        let bal = balance.load(Ordering::Relaxed) as f32 / 100.0;
                        let (left, right) = (gain * (1.0 - bal.max(0.0)), gain * (1.0 + bal.min(0.0)));
                        for (i, s) in out[..got].iter_mut().enumerate() {
                            *s *= if ch == 2 { if i % 2 == 0 { left } else { right } } else { gain };
                        }
                        frames_played.fetch_add((got / ch.max(1)) as u64, Ordering::Relaxed);
                    }
                },
                |e| log::warn!("local-player stream error: {e}"),
                None,
            )
            .map_err(|e| format!("build stream: {e}"))?;
        stream.play().map_err(|e| format!("play stream: {e}"))?;
        Ok(stream)
    }

    /// Decode a little further into the ring; return true when the file is fully
    /// decoded AND played out (so the caller can emit EndOfTrack).
    fn pump(&self, a: &mut Active) -> bool {
        // Keep a modest lead over playback so live EQ/seek stay responsive
        // (a file: 1 << 16 samples, ~0.3–0.7 s). Never for long, though: a
        // station's sound comes only as fast as it plays, so its lead fills
        // slowly, and the loop has the clock and the commands to see to.
        let started = std::time::Instant::now();
        loop {
            let len = a.ring.lock().unwrap().len();
            if len >= a.lead || started.elapsed() >= std::time::Duration::from_millis(40) {
                break;
            }
            match a.source.next(&mut a.decoded) {
                crate::decoding::Next::Audio { rate, channels } => {
                    // the sound's rate and channels, from its first piece (and
                    // again if they change): resampled to the device's if they
                    // differ
                    if a.resampler_for != Some((rate, channels)) {
                        a.resampler_for = Some((rate, channels));
                        a.source_rate = rate;
                        a.resampler = (rate != a.sample_rate || channels != a.out_channels)
                            .then(|| Resampler::new(rate, a.sample_rate, channels, a.out_channels));
                        log::info!(
                            "local sound: {rate} Hz {channels} ch{}",
                            if a.resampler.is_some() { ", resampled" } else { "" }
                        );
                    }
                    if let Some(rs) = a.resampler.as_mut() {
                        a.resample_out.clear();
                        rs.process(&a.decoded, &mut a.resample_out);
                        a.ring.lock().unwrap().extend(a.resample_out.iter().copied());
                    } else {
                        a.ring.lock().unwrap().extend(a.decoded.iter().copied());
                    }
                }
                crate::decoding::Next::Skip => continue,
                crate::decoding::Next::End => {
                    a.finished_ring.store(true, Ordering::Relaxed);
                    break;
                }
            }
        }
        // Ended once decoding is done and the ring has drained to the speaker.
        a.finished_ring.load(Ordering::Relaxed) && a.ring.lock().unwrap().is_empty()
    }

    /// Seek the reader to `ms`, clear the buffered audio, and reset the clock so
    /// position tracks from the new point.
    fn seek(&self, a: &mut Active, ms: u32) {
        a.source.seek(ms);
        a.ring.lock().unwrap().clear();
        if let Some(rs) = a.resampler.as_mut() {
            rs.buf.clear();
            rs.pos = 0.0;
        }
        a.finished_ring.store(false, Ordering::Relaxed);
        a.ended_sent = false;
        let frames = (ms as u64) * a.sample_rate as u64 / 1000;
        a.frames_played.store(frames, Ordering::Relaxed);
        self.position_ms.store(ms as u64, Ordering::Relaxed);
    }
}

// --- tauri commands --------------------------------------------------------
// The player is managed as `Mutex<LocalPlayer>` (its command Sender isn't Sync).
// Each call just queues a message to the worker, so the lock is held briefly.

type State<'a> = tauri::State<'a, Mutex<LocalPlayer>>;

/// The player's volume (0-100) for local files.
#[tauri::command]
pub fn local_set_volume(volume: u16, player: State) {
    if let Ok(p) = player.lock() {
        p.set_volume(volume);
    }
}

/// The player's balance (-1 left .. 1 right) for local files.
#[tauri::command]
pub fn local_set_balance(balance: f32, player: State) {
    if let Ok(p) = player.lock() {
        p.set_balance(balance);
    }
}

#[tauri::command]
pub fn local_load(path: String, player: State) {
    if let Ok(p) = player.lock() {
        p.load(PathBuf::from(path));
    }
}
#[tauri::command]
pub fn local_play(player: State) {
    if let Ok(p) = player.lock() {
        p.play();
    }
}
#[tauri::command]
pub fn local_pause(player: State) {
    if let Ok(p) = player.lock() {
        p.pause();
    }
}
#[tauri::command]
pub fn local_stop(player: State) {
    if let Ok(p) = player.lock() {
        p.stop();
    }
}
#[tauri::command]
pub fn local_seek(position_ms: u32, player: State) {
    if let Ok(p) = player.lock() {
        p.seek(position_ms);
    }
}
#[tauri::command]
pub fn local_position(player: State) -> u32 {
    player.lock().map(|p| p.position_ms()).unwrap_or(0)
}
#[tauri::command]
pub fn local_duration(player: State) -> u32 {
    player.lock().map(|p| p.duration_ms()).unwrap_or(0)
}
#[tauri::command]
pub fn local_is_playing(player: State) -> bool {
    player.lock().map(|p| p.is_playing()).unwrap_or(false)
}
/// Drain queued events so the frontend can react (position, EndOfTrack, …).
#[tauri::command]
pub fn local_take_events(player: State) -> Vec<LocalEvent> {
    player.lock().map(|p| p.take_events()).unwrap_or_default()
}

/// Audio extensions Spotiamp+ can decode. Kept in sync with the player
/// window's drag-drop filter.
pub(crate) const AUDIO_EXTS: [&str; 9] = [
    // Only formats there's a decoder for (symphonia's Cargo.toml features,
    // rusty_aac, opus-decoder, and Windows' own for WMA: mf.rs). WMA was once
    // offered without one, so a pick just failed; don't advertise what we
    // can't play.
    "mp3", "flac", "m4a", "aac", "wav", "ogg", "oga", "opus", "wma",
];

/// A Windows Media Audio file, which only Windows' decoders play (mf.rs).
fn is_wma(path: &std::path::Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("wma"))
}

/// Show a picker for one or more audio files and return their absolute paths
/// (empty when cancelled). A discoverable entry point alongside drag-drop; the
/// frontend plays the first and queues the rest.
#[tauri::command]
pub async fn local_pick_files(app_handle: tauri::AppHandle) -> Vec<String> {
    use tauri_plugin_dialog::DialogExt;
    app_handle
        .dialog()
        .file()
        .add_filter("Audio", &AUDIO_EXTS)
        .blocking_pick_files()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|f| f.into_path().ok())
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

/// Open the file's folder in Explorer with the file selected (the playlist's
/// right-click "Show in folder").
#[tauri::command(async)]
pub fn local_reveal(path: String) -> Result<(), String> {
    if !std::path::Path::new(&path).is_file() {
        return Err("file not found".into());
    }
    let mut cmd = std::process::Command::new("explorer");
    #[cfg(windows)]
    {
        // explorer wants `/select,"C:\a b\c.mp3"` as one raw argument; the
        // normal quoting would wrap the whole thing and it'd open Documents.
        use std::os::windows::process::CommandExt;
        cmd.raw_arg(format!("/select,\"{path}\""));
    }
    #[cfg(not(windows))]
    cmd.arg(&path);
    cmd.spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// Pick a folder and return every audio file inside it (walks subfolders, since
/// real music libraries are nested), sorted for a stable play order.
#[tauri::command]
pub async fn local_pick_folder(app_handle: tauri::AppHandle) -> Vec<String> {
    use tauri_plugin_dialog::DialogExt;
    let Some(dir) = app_handle
        .dialog()
        .file()
        .blocking_pick_folder()
        .and_then(|f| f.into_path().ok())
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    collect_audio_files(&dir, &mut out, 0);
    out.sort();
    out
}

/// Recursively gather audio files under `dir`. Depth-bounded so an accidental
/// pick of a drive root can't walk the whole disk forever.
pub(crate) fn collect_audio_files(dir: &std::path::Path, out: &mut Vec<String>, depth: u32) {
    if depth > 8 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_audio_files(&path, out, depth + 1);
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| AUDIO_EXTS.contains(&e.to_ascii_lowercase().as_str()))
            .unwrap_or(false)
        {
            out.push(path.to_string_lossy().into_owned());
        }
    }
}

/// Title / artist / album / duration read from a file's tags, so a local track
/// shows real names instead of just its filename.
#[derive(Debug, Default, serde::Serialize)]
pub struct LocalMeta {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u32,
    /// for the kHz readout (0 if unknown)
    pub sample_rate: u32,
    /// the average, for the kbps readout (0 if unknown)
    pub kbps: u32,
    /// Winamp's Track # column: "10" or "10/12"
    pub track: String,
    /// the year of the date tag
    pub year: String,
    pub genre: String,
}

/// Probe a single file for its tags + duration. Separate from the playback
/// path (no stream is built), so it's cheap to call the moment a file loads.
#[tauri::command(async)]
pub fn local_metadata(path: String) -> LocalMeta {
    read_local_meta(&PathBuf::from(path)).unwrap_or_default()
}

/// A tag's text without the zero bytes and spaces some files pad it with
/// (a WAV's INFO list ends each one with a zero, ID3v1 fills its fields).
fn tag_text(value: &symphonia::core::meta::Value) -> String {
    value.to_string().trim_matches(|c: char| c == '\0' || c.is_whitespace()).to_string()
}

fn apply_tags(rev: &symphonia::core::meta::MetadataRevision, meta: &mut LocalMeta) {
    use symphonia::core::meta::StandardTagKey;
    let mut total = String::new();
    for tag in rev.tags() {
        match tag.std_key {
            Some(StandardTagKey::TrackTitle) if meta.title.is_empty() => {
                meta.title = tag_text(&tag.value);
            }
            Some(StandardTagKey::Artist) if meta.artist.is_empty() => {
                meta.artist = tag_text(&tag.value);
            }
            Some(StandardTagKey::AlbumArtist) if meta.artist.is_empty() => {
                meta.artist = tag_text(&tag.value);
            }
            Some(StandardTagKey::Album) if meta.album.is_empty() => {
                meta.album = tag_text(&tag.value);
            }
            Some(StandardTagKey::TrackNumber) if meta.track.is_empty() => {
                meta.track = tag_text(&tag.value);
            }
            Some(StandardTagKey::TrackTotal) => total = tag_text(&tag.value),
            Some(StandardTagKey::Date | StandardTagKey::ReleaseDate | StandardTagKey::OriginalDate)
                if meta.year.is_empty() =>
            {
                meta.year = year_of(&tag_text(&tag.value));
            }
            Some(StandardTagKey::Genre) if meta.genre.is_empty() => {
                meta.genre = genre_name(&tag_text(&tag.value));
            }
            _ => {}
        }
    }
    // a total of its own (Vorbis comments): "number/total" as ID3 writes it
    if !total.is_empty() && !meta.track.is_empty() && !meta.track.contains('/') {
        meta.track = format!("{}/{}", meta.track, total);
    }
}

/// The year of a date tag ("2003", "2003-05-12", "2003-05-12T10:00").
fn year_of(date: &str) -> String {
    let digits: String = date.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.len() >= 4 { digits[..4].to_string() } else { String::new() }
}

/// A genre as text: ID3v1's numbered ones ("(17)", "17") by their names.
fn genre_name(genre: &str) -> String {
    const ID3V1: [&str; 80] = [
        "Blues", "Classic Rock", "Country", "Dance", "Disco", "Funk", "Grunge", "Hip-Hop", "Jazz", "Metal",
        "New Age", "Oldies", "Other", "Pop", "R&B", "Rap", "Reggae", "Rock", "Techno", "Industrial",
        "Alternative", "Ska", "Death Metal", "Pranks", "Soundtrack", "Euro-Techno", "Ambient", "Trip-Hop", "Vocal",
        "Jazz+Funk", "Fusion", "Trance", "Classical", "Instrumental", "Acid", "House", "Game", "Sound Clip",
        "Gospel", "Noise", "AlternRock", "Bass", "Soul", "Punk", "Space", "Meditative", "Instrumental Pop",
        "Instrumental Rock", "Ethnic", "Gothic", "Darkwave", "Techno-Industrial", "Electronic", "Pop-Folk",
        "Eurodance", "Dream", "Southern Rock", "Comedy", "Cult", "Gangsta", "Top 40", "Christian Rap",
        "Pop/Funk", "Jungle", "Native American", "Cabaret", "New Wave", "Psychadelic", "Rave", "Showtunes",
        "Trailer", "Lo-Fi", "Tribal", "Acid Punk", "Acid Jazz", "Polka", "Retro", "Musical", "Rock & Roll",
        "Hard Rock",
    ];
    let inner = genre.trim().trim_start_matches('(').split(')').next().unwrap_or("");
    match inner.parse::<usize>() {
        Ok(n) if inner.len() <= 3 && n < ID3V1.len() && (genre.trim() == inner || genre.trim().starts_with('(')) => {
            let rest = genre.trim().split_once(')').map(|(_, r)| r.trim()).unwrap_or("");
            if rest.is_empty() { ID3V1[n].to_string() } else { rest.to_string() }
        }
        _ => genre.trim().to_string(),
    }
}

/// The file's average bitrate (what Winamp shows for a file): all of it,
/// tags and cover included, over its length.
fn average_kbps(bytes: u64, duration_ms: u32) -> u32 {
    if duration_ms == 0 {
        return 0;
    }
    (bytes * 8 / duration_ms as u64) as u32
}

/// Tags and length from Windows' property system, for what symphonia can't
/// read (WMA).
fn shell_meta(path: &std::path::Path) -> Option<LocalMeta> {
    #[cfg(target_os = "windows")]
    {
        let tags = crate::mf::read_tags(path)?;
        let bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let kbps = match average_kbps(bytes, tags.duration_ms) {
            0 => tags.kbps,
            kbps => kbps,
        };
        Some(LocalMeta {
            title: tags.title,
            artist: tags.artist,
            album: tags.album,
            duration_ms: tags.duration_ms,
            sample_rate: tags.sample_rate,
            kbps,
            ..Default::default()
        })
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = path;
        None
    }
}

pub(crate) fn read_local_meta(path: &std::path::Path) -> Option<LocalMeta> {
    if is_wma(path) {
        return shell_meta(path);
    }
    let file = std::fs::File::open(path).ok()?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let Ok(mut probed) = symphonia::default::get_probe().format(
        &hint,
        mss,
        &FormatOptions::default(),
        &MetadataOptions::default(),
    ) else {
        // what symphonia can't read, Windows may (it plays it too: open_mf)
        return shell_meta(path);
    };
    let mut meta = LocalMeta::default();

    if let Some(track) = probed
        .format
        .tracks()
        .iter()
        .find(|t| t.codec_params.sample_rate.is_some())
        && let (Some(n), Some(tb)) =
            (track.codec_params.n_frames, track.codec_params.time_base)
    {
        let t = tb.calc_time(n);
        meta.duration_ms = ((t.seconds as f64 + t.frac) * 1000.0) as u32;
    }
    if let Some(track) = probed.format.tracks().iter().find(|t| t.codec_params.sample_rate.is_some()) {
        meta.sample_rate = track.codec_params.sample_rate.unwrap_or(0);
    }
    meta.kbps = average_kbps(std::fs::metadata(path).map(|m| m.len()).unwrap_or(0), meta.duration_ms);

    // Tags the probe collected up front (ID3v2 on MP3 usually lands here)...
    if let Some(rev) = probed.metadata.get().as_ref().and_then(|m| m.current()) {
        apply_tags(rev, &mut meta);
    }
    // ...and tags the format reader exposes (Vorbis comments, etc.).
    if let Some(rev) = probed.format.metadata().current() {
        apply_tags(rev, &mut meta);
    }
    Some(meta)
}

#[cfg(test)]
mod format_tests {
    use super::*;

    #[test]
    fn tags_lose_their_padding() {
        use symphonia::core::meta::Value;
        assert_eq!(tag_text(&Value::from("Tagged Artist\0")), "Tagged Artist");
        assert_eq!(tag_text(&Value::from("  Song \0\0")), "Song");
        assert_eq!(tag_text(&Value::from("Şebnem Ferah")), "Şebnem Ferah");
    }

    #[test]
    fn years_and_genres_as_winamp_shows_them() {
        assert_eq!(year_of("2003-05-12"), "2003");
        assert_eq!(year_of("1980"), "1980");
        assert_eq!(year_of("80"), "");
        assert_eq!(genre_name("(17)"), "Rock");
        assert_eq!(genre_name("13"), "Pop");
        assert_eq!(genre_name("(17)Indie Rock"), "Indie Rock");
        assert_eq!(genre_name("Alternative Metal"), "Alternative Metal");
        assert_eq!(genre_name("2Pac"), "2Pac");
    }

    #[test]
    fn the_average_bitrate_is_size_over_length() {
        // a 3-minute CD-quality WAV: 1411 kbps; an empty length: unknown
        assert_eq!(average_kbps(44_100 * 4 * 180, 180_000), 1411);
        assert_eq!(average_kbps(7_200_000, 180_000), 320);
        assert_eq!(average_kbps(1000, 0), 0);
    }

    /// What the picker offers has to open: WAV was offered (AUDIO_EXTS) with
    /// no WAV reader built in, so every .wav failed to play.
    #[test]
    fn a_wav_opens() {
        // 0.1 s of silence, 16-bit stereo at 44.1 kHz
        let data = 4410u32 * 4;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&44100u32.to_le_bytes());
        wav.extend_from_slice(&(44100u32 * 4).to_le_bytes());
        wav.extend_from_slice(&4u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data.to_le_bytes());
        wav.resize(wav.len() + data as usize, 0);

        let mss = MediaSourceStream::new(Box::new(std::io::Cursor::new(wav)), Default::default());
        let mut hint = Hint::new();
        hint.with_extension("wav");
        let probed = symphonia::default::get_probe()
            .format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())
            .expect("a WAV reader");
        let track = probed.format.tracks()[0].clone();
        assert!(symphonia::default::get_codecs().make(&track.codec_params, &symphonia::core::codecs::DecoderOptions::default()).is_ok());
    }
}
