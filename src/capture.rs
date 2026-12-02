//! WASAPI microphone capture: live enumeration by endpoint id, 16 kHz mono.
//!
//! Devices are looked up by endpoint id on every open, so there is no cached
//! device index to go stale when hardware is docked, unplugged or reordered.

use crate::audio_logic::Mic;
use anyhow::{anyhow, Context, Result};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    eCapture, eConsole, IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, DEVICE_STATE_ACTIVE, WAVEFORMATEX, WAVE_FORMAT_PCM,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

const SAMPLE_RATE: u32 = 16_000;
const OPEN_TIMEOUT: Duration = Duration::from_secs(3);

fn init_com() {
    // S_FALSE / RPC_E_CHANGED_MODE just mean COM is already up on this thread.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn enumerator() -> Result<IMMDeviceEnumerator> {
    init_com();
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.context("create device enumerator")
}

unsafe fn device_id(device: &IMMDevice) -> Result<String> {
    let raw = device.GetId()?;
    let id = raw.to_string().unwrap_or_default();
    CoTaskMemFree(Some(raw.0 as _));
    Ok(id)
}

unsafe fn device_name(device: &IMMDevice) -> String {
    device
        .OpenPropertyStore(STGM_READ)
        .and_then(|store| store.GetValue(&PKEY_Device_FriendlyName))
        .map(|value| value.to_string())
        .unwrap_or_else(|_| "Unknown microphone".into())
}

/// Active capture endpoints plus the system default's id, enumerated fresh.
pub fn list_mics() -> Result<(Vec<Mic>, Option<String>)> {
    let enumerator = enumerator()?;
    unsafe {
        let collection = enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
        let mut mics = Vec::new();
        for i in 0..collection.GetCount()? {
            let device = collection.Item(i)?;
            mics.push(Mic { id: device_id(&device)?, name: device_name(&device) });
        }
        let default = enumerator
            .GetDefaultAudioEndpoint(eCapture, eConsole)
            .ok()
            .and_then(|d| device_id(&d).ok());
        Ok((mics, default))
    }
}

/// A live capture stream. Samples accumulate until `stop` or `pause`.
pub struct Capture {
    stop: Arc<AtomicBool>,
    /// False while the stream is held open between dictations: audio is
    /// still drained from the device but thrown away.
    recording: Arc<AtomicBool>,
    samples: Arc<Mutex<Vec<f32>>>,
    failed: Arc<Mutex<Option<String>>>,
    thread: Option<JoinHandle<()>>,
    pub mic_id: String,
    pub open_ms: u128,
}

impl Capture {
    /// Open the endpoint and start capturing. Returns once audio is flowing
    /// or with the reason it could not be opened.
    pub fn start(mic_id: &str) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let recording = Arc::new(AtomicBool::new(true));
        let samples = Arc::new(Mutex::new(Vec::with_capacity(SAMPLE_RATE as usize * 30)));
        let failed = Arc::new(Mutex::new(None));
        let (ready_tx, ready_rx) = mpsc::channel::<Result<()>>();
        let started = Instant::now();

        let thread = {
            let (stop, recording, samples, failed, id) =
                (stop.clone(), recording.clone(), samples.clone(), failed.clone(), mic_id.to_string());
            std::thread::Builder::new().name("capture".into()).spawn(move || {
                init_com();
                match unsafe { open_stream(&id) } {
                    Ok(stream) => {
                        let _ = ready_tx.send(Ok(()));
                        if let Err(e) = unsafe { pump(&stream, &stop, &recording, &samples) } {
                            *failed.lock().unwrap() = Some(format!("{e:#}"));
                        }
                        unsafe {
                            let _ = stream.client.Stop();
                            let _ = CloseHandle(stream.event);
                        }
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                    }
                }
            })?
        };

        match ready_rx.recv_timeout(OPEN_TIMEOUT) {
            Ok(Ok(())) => Ok(Self {
                stop,
                recording,
                samples,
                failed,
                thread: Some(thread),
                mic_id: mic_id.to_string(),
                open_ms: started.elapsed().as_millis(),
            }),
            Ok(Err(e)) => Err(e),
            Err(_) => {
                stop.store(true, Ordering::SeqCst);
                Err(anyhow!("microphone did not open within {}s", OPEN_TIMEOUT.as_secs()))
            }
        }
    }

    /// Stop capturing and return everything recorded, plus any mid-stream
    /// failure (e.g. the device was unplugged).
    pub fn stop(mut self) -> (Vec<f32>, Option<String>) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let samples = std::mem::take(&mut *self.samples.lock().unwrap());
        (samples, self.failed.lock().unwrap().take())
    }

    /// End a recording but keep the stream open. Returns what `stop` would.
    pub fn pause(&mut self) -> (Vec<f32>, Option<String>) {
        self.recording.store(false, Ordering::SeqCst);
        let samples = std::mem::take(&mut *self.samples.lock().unwrap());
        (samples, self.failed.lock().unwrap().take())
    }

    /// Start a new recording on a stream held open by `pause`.
    pub fn resume(&mut self) {
        self.samples.lock().unwrap().clear();
        self.recording.store(true, Ordering::SeqCst);
        self.open_ms = 0;
    }

    /// False once the stream has ended, e.g. the device was unplugged.
    pub fn is_alive(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

struct Stream {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    event: HANDLE,
}

unsafe fn open_stream(mic_id: &str) -> Result<Stream> {
    let enumerator = enumerator()?;
    let wide: Vec<u16> = mic_id.encode_utf16().chain(Some(0)).collect();
    let device = enumerator.GetDevice(PCWSTR(wide.as_ptr())).context("microphone not found")?;
    let client: IAudioClient = device.Activate(CLSCTX_ALL, None).context("activate microphone")?;

    // Ask Windows to convert whatever the device produces to 16 kHz mono
    // 16-bit, which is exactly what Whisper consumes.
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_PCM as u16,
        nChannels: 1,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * 2,
        nBlockAlign: 2,
        wBitsPerSample: 16,
        cbSize: 0,
    };
    client
        .Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            2_000_000, // 200 ms buffer, in 100 ns units
            0,
            &format,
            None,
        )
        .context("initialize microphone stream")?;
    let event = CreateEventW(None, false, false, None)?;
    client.SetEventHandle(event)?;
    let capture: IAudioCaptureClient = client.GetService()?;
    client.Start().context("start microphone stream")?;
    Ok(Stream { client, capture, event })
}

unsafe fn pump(stream: &Stream, stop: &AtomicBool, recording: &AtomicBool, samples: &Mutex<Vec<f32>>) -> Result<()> {
    let mut silent_waits = 0;
    while !stop.load(Ordering::SeqCst) {
        if WaitForSingleObject(stream.event, 100) != WAIT_OBJECT_0 {
            silent_waits += 1;
            if silent_waits >= 30 {
                return Err(anyhow!("microphone delivered no audio for 3s"));
            }
            continue;
        }
        silent_waits = 0;
        loop {
            let frames = stream.capture.GetNextPacketSize().context("microphone stream lost")?;
            if frames == 0 {
                break;
            }
            let mut data = std::ptr::null_mut();
            let mut count = 0;
            let mut flags = 0;
            stream.capture.GetBuffer(&mut data, &mut count, &mut flags, None, None)?;
            if recording.load(Ordering::SeqCst) {
                let mut out = samples.lock().unwrap();
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                    out.extend(std::iter::repeat(0.0).take(count as usize));
                } else {
                    let pcm = std::slice::from_raw_parts(data as *const i16, count as usize);
                    out.extend(pcm.iter().map(|&s| s as f32 / 32768.0));
                }
            }
            stream.capture.ReleaseBuffer(count)?;
        }
    }
    Ok(())
}
