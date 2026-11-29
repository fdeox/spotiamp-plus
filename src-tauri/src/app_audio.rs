//! One app's sound for Free Mode's visualizer. Windows 10 2004 and later can
//! record a single program's output (process loopback), so the spectrum
//! follows the app Free Mode follows instead of everything the PC plays: a
//! video in the browser no longer dances in it. When the app's program can't
//! be found or Windows can't do it, loopback.rs records the whole output as
//! before.

#![cfg(target_os = "windows")]

use std::collections::HashSet;
use std::sync::mpsc;
use std::time::Duration;

use windows::core::{implement, Interface, IUnknown, Ref, HRESULT, PWSTR};
use windows::Win32::Foundation::{CloseHandle, E_FAIL};
use windows::Win32::Media::Audio::{
    ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient,
    IAudioClient, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, WAVEFORMATEX,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CoInitializeEx, BLOB, COINIT_MULTITHREADED};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Variant::VT_BLOB;

/// What the recording is asked for (Windows converts the app's sound to it).
pub const RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Activated(mpsc::Sender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
    fn ActivateCompleted(&self, _operation: Ref<'_, IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        let _ = self.0.send(());
        Ok(())
    }
}

/// A running recording of one program (and the programs it started: a
/// browser plays sound from a child process).
pub struct Capture {
    client: IAudioClient,
    capture: IAudioCaptureClient,
}

impl Capture {
    pub fn open(pid: u32) -> windows::core::Result<Self> {
        unsafe {
            // (already initialised on this thread is fine)
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            // The parameters travel as a blob pointing at them. Windows goes on
            // reading them after the call has returned (and after a timeout
            // here), so they're never freed: on the stack, as they first were,
            // the memory was reused by then and the app died of a corrupted
            // heap a moment after Free Mode started recording an app. A few
            // dozen bytes for each recording opened, which happens when the
            // followed app changes.
            let params: &'static AUDIOCLIENT_ACTIVATION_PARAMS = Box::leak(Box::new(AUDIOCLIENT_ACTIVATION_PARAMS {
                ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
                Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                    ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                        TargetProcessId: pid,
                        ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                    },
                },
            }));
            let blob: &'static mut PROPVARIANT = Box::leak(Box::default());
            {
                let inner = &mut *blob.Anonymous.Anonymous;
                inner.vt = VT_BLOB;
                inner.Anonymous.blob = BLOB {
                    cbSize: std::mem::size_of_val(params) as u32,
                    pBlobData: params as *const _ as *mut u8,
                };
            }
            let (done, wait) = mpsc::channel();
            let handler: IActivateAudioInterfaceCompletionHandler = Activated(done).into();
            let operation = ActivateAudioInterfaceAsync(
                VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
                &IAudioClient::IID,
                Some(&*blob),
                &handler,
            )?;
            wait.recv_timeout(Duration::from_secs(3)).map_err(|_| windows::core::Error::from(E_FAIL))?;
            let mut result = HRESULT(0);
            let mut activated: Option<IUnknown> = None;
            operation.GetActivateResult(&mut result, &mut activated)?;
            result.ok()?;
            let client: IAudioClient = activated.ok_or_else(|| windows::core::Error::from(E_FAIL))?.cast()?;
            // 32-bit float stereo (a process recording has no format of its own to ask for)
            let format = WAVEFORMATEX {
                wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
                nChannels: CHANNELS as u16,
                nSamplesPerSec: RATE,
                nAvgBytesPerSec: RATE * 4 * CHANNELS as u32,
                nBlockAlign: (4 * CHANNELS) as u16,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
                2_000_000, // a 200 ms buffer, read every 10 ms
                0,
                &format,
                None,
            )?;
            let capture: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            Ok(Self { client, capture })
        }
    }

    /// What arrived since the last call, appended as interleaved stereo.
    pub fn read(&mut self, out: &mut Vec<f32>) -> windows::core::Result<()> {
        unsafe {
            loop {
                if self.capture.GetNextPacketSize()? == 0 {
                    return Ok(());
                }
                let mut data = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let count = frames as usize * CHANNELS;
                if data.is_null() || flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                    out.extend(std::iter::repeat_n(0.0, count));
                } else {
                    out.extend_from_slice(std::slice::from_raw_parts(data as *const f32, count));
                }
                self.capture.ReleaseBuffer(frames)?;
            }
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

struct Proc {
    pid: u32,
    parent: u32,
    /// the exe's name without ".exe", lower case
    stem: String,
}

fn processes() -> Vec<Proc> {
    let mut out = Vec::new();
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase();
            let stem = name.strip_suffix(".exe").unwrap_or(&name).to_string();
            out.push(Proc { pid: entry.th32ProcessID, parent: entry.th32ParentProcessID, stem });
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    out
}

fn image_path(pid: u32) -> String {
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(process);
        if ok { String::from_utf16_lossy(&buf[..len as usize]).to_lowercase() } else { String::new() }
    }
}

/// The exe name an app id stands for: "Spotify.exe" and "spotify" are
/// spotify.exe, "Brave.EMH5..." is brave.exe, Firefox goes by a hash.
fn exe_stem(id: &str) -> String {
    let base = id.rsplit(['\\', '/', '!']).next().unwrap_or(id).to_lowercase();
    let base = base.strip_suffix(".exe").unwrap_or(&base);
    match base.split('.').next().unwrap_or(base) {
        "308046b0af4a39cb" => "firefox".into(),
        first => first.to_string(),
    }
}

/// The program that plays for a media session's app (the top one of its
/// processes: the recording covers the ones it started), if it's running.
pub fn process_for(app_id: &str) -> Option<u32> {
    let procs = processes();
    let me = std::process::id();
    let mut matches: Vec<&Proc> = Vec::new();
    // a Store app ("Family_publisher!Entry"): its exe lives in
    // WindowsApps\Family_<version>_<arch>__publisher\
    let lower = app_id.to_lowercase();
    if let Some((family, _)) = lower.split_once('!')
        && let Some((name, publisher)) = family.rsplit_once('_')
    {
        let (folder, tail) = (format!("\\windowsapps\\{name}_"), format!("__{publisher}\\"));
        let in_package = |p: &&Proc| {
            let path = image_path(p.pid);
            path.contains(&folder) && path.contains(&tail)
        };
        // the exe named like the app's entry first, every process only if not
        let entry = exe_stem(app_id);
        matches = procs.iter().filter(|p| p.pid != me && p.stem == entry).filter(in_package).collect();
        if matches.is_empty() {
            matches = procs.iter().filter(|p| p.pid != me).filter(in_package).collect();
        }
    }
    if matches.is_empty() {
        let stem = exe_stem(app_id);
        matches = procs.iter().filter(|p| p.pid != me && p.stem == stem).collect();
    }
    let pids: HashSet<u32> = matches.iter().map(|p| p.pid).collect();
    matches.iter().find(|p| !pids.contains(&p.parent)).map(|p| p.pid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_ids_name_their_exe() {
        assert_eq!(exe_stem("Spotify.exe"), "spotify");
        assert_eq!(exe_stem("Brave.EMH5QZ3RFQZ2BWQ7MHYFVGRCUA"), "brave");
        assert_eq!(exe_stem("Chrome"), "chrome");
        assert_eq!(exe_stem("308046B0AF4A39CB"), "firefox");
        assert_eq!(exe_stem("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"), "spotify");
        assert_eq!(exe_stem(r"C:\Program Files\WACUP\wacup.exe"), "wacup");
    }

    /// A real recording: SPOTIAMP_CAPTURE_PID's program, three times a
    /// second each (Windows reading the parameters late used to corrupt the
    /// heap right here), on a thread set up as cpal leaves it (single-threaded
    /// COM) when SPOTIAMP_CAPTURE_STA is set.
    /// `cargo test records_a_running -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn records_a_running_program() {
        let Ok(pid) = std::env::var("SPOTIAMP_CAPTURE_PID") else {
            return;
        };
        let pid: u32 = pid.parse().unwrap();
        let sta = std::env::var("SPOTIAMP_CAPTURE_STA").is_ok();
        std::thread::spawn(move || {
            if sta {
                unsafe {
                    let _ = CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
                }
            }
            for round in 0..3 {
                let mut capture = Capture::open(pid).expect("open");
                let mut samples = Vec::new();
                for _ in 0..100 {
                    capture.read(&mut samples).expect("read");
                    std::thread::sleep(Duration::from_millis(10));
                }
                let loudest = samples.iter().fold(0f32, |m, s| m.max(s.abs()));
                println!("round {round}: {} samples, loudest {loudest}", samples.len());
                assert!(samples.len() > RATE as usize, "about a second of stereo sound");
            }
        })
        .join()
        .unwrap();
    }

    #[test]
    fn this_test_is_found_by_its_exe_but_never_ourselves() {
        // the test binary is a process like any other; it's skipped as "me"
        let me = processes().into_iter().find(|p| p.pid == std::process::id()).expect("ourselves listed");
        let procs = processes();
        let mine = |pid: u32| procs.iter().find(|p| p.pid == pid).map(|p| p.stem.clone());
        if procs.iter().filter(|p| p.stem == me.stem).count() == 1 {
            assert_eq!(process_for(&format!("{}.exe", me.stem)), None);
        }
        // whatever started this test (cargo, a shell): found, and by that name
        let parent = mine(me.parent).expect("the parent listed");
        let found = process_for(&format!("{parent}.exe")).expect("the parent's program found");
        assert_eq!(mine(found).as_deref(), Some(parent.as_str()));
    }
}
