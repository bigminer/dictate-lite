//! Background workers: the recorder (mic lifecycle) and the transcription
//! queue. Neither ever runs on the UI thread, so the hotkey stays responsive
//! while a previous utterance is still being transcribed and typed.

use crate::audio_logic::{self, ClipVerdict, MicChoice};
use crate::capture::{self, Capture};
use crate::config::{self, Config};
use crate::transcribe::Transcriber;
use crate::{inject, text};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::PCWSTR;
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FLAGS, SND_LOOP, SND_MEMORY, SND_NODEFAULT};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tray {
    Loading,
    Ready,
    Recording,
    Processing,
    Error,
}

/// Shared status the tray icon is derived from.
pub struct Status {
    pub model_ready: AtomicBool,
    pub downloading: AtomicBool,
    pub recording: AtomicBool,
    pub pending: AtomicUsize,
    /// A latched failure, shown until the thing that failed works again.
    pub problem: Mutex<Option<String>>,
    notify: Box<dyn Fn() + Send + Sync>,
}

impl Status {
    pub fn new(notify: Box<dyn Fn() + Send + Sync>) -> Arc<Self> {
        Arc::new(Self {
            model_ready: AtomicBool::new(false),
            downloading: AtomicBool::new(false),
            recording: AtomicBool::new(false),
            pending: AtomicUsize::new(0),
            problem: Mutex::new(None),
            notify,
        })
    }

    pub fn changed(&self) {
        (self.notify)();
    }

    pub fn set_problem(&self, problem: Option<String>) {
        *self.problem.lock().unwrap() = problem;
        self.changed();
    }

    pub fn snapshot(&self, hotkey: &str) -> (Tray, String) {
        let problem = self.problem.lock().unwrap().clone();
        if self.recording.load(Ordering::SeqCst) {
            (Tray::Recording, "Dictate - Recording...".into())
        } else if let Some(problem) = problem {
            (Tray::Error, format!("Dictate - {problem}"))
        } else if self.pending.load(Ordering::SeqCst) > 0 {
            (Tray::Processing, "Dictate - Transcribing...".into())
        } else if self.downloading.load(Ordering::SeqCst) {
            (Tray::Loading, "Dictate - Downloading speech model (first run, about 1.5 GB)...".into())
        } else if !self.model_ready.load(Ordering::SeqCst) {
            (Tray::Loading, "Dictate - Loading model...".into())
        } else {
            (Tray::Ready, format!("Dictate - Ready [{}]", hotkey.to_uppercase()))
        }
    }
}

static TONE_LEAD_IN_MS: AtomicU32 = AtomicU32::new(0);

/// Set once at startup from the config; tones are played from places that
/// have no config in reach (the panic hook, the UI thread).
pub fn set_tone_lead_in(ms: u32) {
    TONE_LEAD_IN_MS.store(ms, Ordering::Relaxed);
}

/// How long silence keeps playing after a tone so a Bluetooth headset stays
/// awake and the next tone needs no lead-in.
const KEEP_AWAKE: Duration = Duration::from_secs(180);

pub fn tone(first: u32, second: u32, ms: u32) {
    static TONES: OnceLock<Sender<[u32; 3]>> = OnceLock::new();
    let tones = TONES.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || run_tones(rx));
        tx
    });
    let _ = tones.send([first, second, ms]);
}

/// Plays tones one at a time. With a lead-in configured, silence loops from
/// the first tone until `KEEP_AWAKE` after the last one. The tones are a
/// separate stream (Beep) so the loop is never interrupted: restarting it
/// around each tone dropped the tone on a Bluetooth headset.
fn run_tones(tones: Receiver<[u32; 3]>) {
    use windows::Win32::System::Diagnostics::Debug::Beep;
    let silence = audio_logic::silence_wav(1000);
    let mut awake_until: Option<Instant> = None;
    loop {
        let received = match awake_until {
            Some(until) => tones.recv_timeout(until.saturating_duration_since(Instant::now())),
            None => tones.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        let [first, second, ms] = match received {
            Ok(tone) => tone,
            Err(RecvTimeoutError::Timeout) => {
                unsafe {
                    let _ = PlaySoundW(PCWSTR::null(), None, SND_FLAGS(0));
                }
                awake_until = None;
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let configured = TONE_LEAD_IN_MS.load(Ordering::Relaxed);
        let lead_in = audio_logic::tone_lead_in(configured, awake_until.is_some());
        if lead_in > 0 {
            // With SND_MEMORY the "name" is a pointer to the WAV bytes.
            unsafe {
                let name = PCWSTR(silence.as_ptr() as *const u16);
                let _ = PlaySoundW(name, None, SND_MEMORY | SND_NODEFAULT | SND_ASYNC | SND_LOOP);
            }
            std::thread::sleep(Duration::from_millis(lead_in as u64));
        }
        unsafe {
            let _ = Beep(first, ms);
            let _ = Beep(second, ms);
        }
        if configured > 0 {
            awake_until = Some(Instant::now() + KEEP_AWAKE);
        }
    }
}

pub fn start_tone() {
    tone(800, 1000, 80);
}
pub fn stop_tone() {
    tone(1000, 800, 80);
}
pub fn error_tone() {
    tone(300, 200, 150);
}

pub enum RecorderCmd {
    Start,
    Stop,
}

/// Owns the microphone. Start opens it (and plays the start tone once audio
/// is flowing); Stop queues the clip for transcription and closes it, or
/// holds it open for `mic_hold_open_seconds` so the next Start is instant.
pub fn run_recorder(
    cfg: Arc<Mutex<Config>>,
    status: Arc<Status>,
    commands: Receiver<RecorderCmd>,
    clips: Sender<Vec<f32>>,
) {
    let mut live: Option<Capture> = None;
    // A microphone kept open after a dictation, and when to release it.
    let mut held: Option<(Capture, Instant)> = None;
    loop {
        let received = match &held {
            Some((_, release_at)) => commands.recv_timeout(release_at.saturating_duration_since(Instant::now())),
            None => commands.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        let cmd = match received {
            Ok(cmd) => cmd,
            Err(RecvTimeoutError::Timeout) => {
                held = None;
                log::info!("Microphone released after the hold window");
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        match cmd {
            RecorderCmd::Start => {
                if live.is_some() {
                    continue;
                }
                // Snapshot so the UI thread never waits on a slow mic open.
                let snapshot = cfg.lock().unwrap().clone();
                match open_mic(&snapshot, held.take().map(|(capture, _)| capture)) {
                    Ok(capture) => {
                        log::info!("Recording started (mic opened in {}ms)", capture.open_ms);
                        live = Some(capture);
                        status.recording.store(true, Ordering::SeqCst);
                        if status.problem.lock().unwrap().as_deref().is_some_and(|p| p.starts_with("Microphone")) {
                            *status.problem.lock().unwrap() = None;
                        }
                        status.changed();
                        start_tone();
                    }
                    Err(e) => {
                        log::error!("Could not open microphone: {e:#}");
                        error_tone();
                        status.set_problem(Some(format!("Microphone failed: {e}")));
                    }
                }
            }
            RecorderCmd::Stop => {
                let Some(mut capture) = live.take() else { continue };
                let hold = Duration::from_secs(cfg.lock().unwrap().mic_hold_open_seconds);
                let (mut samples, failure) = if hold.is_zero() {
                    capture.stop()
                } else {
                    let ended = capture.pause();
                    if ended.1.is_none() {
                        held = Some((capture, Instant::now() + hold));
                    }
                    ended
                };
                // Test seam: stand in a WAV for the microphone audio.
                if let Some(wav) = std::env::var_os("DICTATE_RUST_TEST_WAV") {
                    match crate::cli::read_wav(&wav.to_string_lossy()) {
                        Ok(test_samples) => samples = test_samples,
                        Err(e) => log::error!("DICTATE_RUST_TEST_WAV: {e:#}"),
                    }
                }
                status.recording.store(false, Ordering::SeqCst);
                let seconds = samples.len() as f32 / audio_logic::SAMPLE_RATE as f32;
                if let Some(failure) = failure {
                    // Loud, and the audio captured before the failure is still used.
                    log::error!("Microphone failed mid-recording after {seconds:.1}s: {failure}");
                    error_tone();
                    status.set_problem(Some(format!("Microphone failed: {failure}")));
                } else {
                    stop_tone();
                }
                log::info!("Recording stopped ({seconds:.1}s captured)");
                status.pending.fetch_add(1, Ordering::SeqCst);
                status.changed();
                let _ = clips.send(samples);
            }
        }
    }
}

/// Open the chosen microphone, or resume `held` if it is still that one.
/// A held microphone that is not reused is dropped, which closes it.
fn open_mic(cfg: &Config, held: Option<Capture>) -> anyhow::Result<Capture> {
    let (mics, default_id) = capture::list_mics()?;
    let mic = match audio_logic::choose_mic(&mics, default_id.as_deref(), &cfg.mic_id, &cfg.mic_name) {
        MicChoice::Preferred(m) | MicChoice::Default(m) => m,
        MicChoice::Fallback(m) => {
            log::warn!("Chosen microphone '{}' is not connected; using '{}' for now", cfg.mic_name, m.name);
            m
        }
        MicChoice::None => anyhow::bail!("no microphone connected"),
    };
    if let Some(mut held) = held {
        if audio_logic::can_reuse_mic(&held.mic_id, &mic.id, held.is_alive()) {
            held.resume();
            return Ok(held);
        }
    }
    log::debug!("Opening microphone '{}'", mic.name);
    Capture::start(&mic.id)
}

/// Loads the model, then transcribes and types queued clips in order.
pub fn run_transcriber(cfg: Config, status: Arc<Status>, clips: Receiver<Vec<f32>>) {
    if !cfg.model_path().exists() {
        status.downloading.store(true, Ordering::SeqCst);
        status.changed();
        if let Err(e) = crate::cli::ensure_models(&cfg) {
            log::error!("Model download failed: {e:#}");
        }
        status.downloading.store(false, Ordering::SeqCst);
        status.changed();
    } else if let Err(e) = crate::cli::ensure_models(&cfg) {
        log::warn!("Speech detector download failed: {e:#}");
    }
    let started = Instant::now();
    let mut transcriber = match Transcriber::load(&cfg) {
        Ok(t) => {
            log::info!("Model '{}' loaded in {}ms (gpu={})", cfg.model, started.elapsed().as_millis(), cfg.use_gpu);
            status.model_ready.store(true, Ordering::SeqCst);
            status.changed();
            write_state("ready", None);
            Some(t)
        }
        Err(e) => {
            log::error!("Model load failed: {e:#}");
            error_tone();
            status.set_problem(Some(format!("Model load failed: {e}")));
            write_state("error", Some(&format!("{e:#}")));
            None
        }
    };

    for samples in clips {
        if let Some(transcriber) = transcriber.as_mut() {
            if let Err(e) = process_clip(&cfg, transcriber, &samples) {
                log::error!("Dictation failed: {e:#}");
                error_tone();
            }
        } else {
            log::warn!("Clip dropped: no model loaded");
        }
        status.pending.fetch_sub(1, Ordering::SeqCst);
        status.changed();
    }
}

fn process_clip(cfg: &Config, transcriber: &mut Transcriber, samples: &[f32]) -> anyhow::Result<()> {
    let seconds = samples.len() as f32 / audio_logic::SAMPLE_RATE as f32;
    match audio_logic::judge_clip(samples, cfg.speech_threshold as f32) {
        ClipVerdict::TooShort => {
            log::info!("Clip too short ({seconds:.2}s), skipped");
            return Ok(());
        }
        ClipVerdict::TooQuiet(level) => {
            log::info!("Clip too quiet (loudest 100ms RMS {level:.4} < {}), skipped", cfg.speech_threshold);
            return Ok(());
        }
        ClipVerdict::Speech => {}
    }
    let started = Instant::now();
    let raw = transcriber.transcribe(samples)?;
    let ms = started.elapsed().as_millis();
    let clean = text::sanitize(&raw);
    let capped = text::truncate(&clean, cfg.max_typed_chars);
    if capped.len() < clean.len() {
        log::warn!("Transcript truncated to {} chars", cfg.max_typed_chars);
    }
    let (body, send_enter) = text::split_send_it(capped);
    log::info!(
        "Transcribed {seconds:.1}s audio in {ms}ms (rtf={:.2}), {} chars{}",
        ms as f32 / 1000.0 / seconds,
        body.chars().count(),
        if send_enter { ", then Enter" } else { "" }
    );
    if cfg.log_transcript_text {
        log::info!("Text: {body}");
    }
    if body.is_empty() && !send_enter {
        log::info!("No speech recognized");
        return Ok(());
    }

    if cfg.use_clipboard && !body.is_empty() {
        if let Err(e) = inject::set_clipboard(body) {
            log::warn!("Clipboard copy failed: {e:#}");
        }
    }
    // Typing while Alt/Ctrl/Win is down (e.g. the hotkey is being held for
    // the next utterance) would fire shortcuts instead of text.
    let modifier_timeout = Duration::from_secs(cfg.max_recording_seconds + 5);
    if !body.is_empty() {
        inject::type_text(
            body,
            cfg.inject_chunk_chars,
            Duration::from_millis(cfg.inject_chunk_pause_ms),
            modifier_timeout,
        )?;
    }
    if send_enter {
        std::thread::sleep(Duration::from_millis(100));
        inject::wait_for_modifiers_released(modifier_timeout);
        inject::press_enter()?;
    }
    Ok(())
}

/// Lifecycle marker for external tools: %LOCALAPPDATA%\dictate-rust\state.json.
pub fn write_state(status: &str, detail: Option<&str>) {
    let escape = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"").replace(['\r', '\n'], " ");
    let detail = detail.map(|d| format!(",\n  \"detail\": \"{}\"", escape(d))).unwrap_or_default();
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let json = format!(
        "{{\n  \"status\": \"{}\",\n  \"pid\": {},\n  \"updated_at_unix\": {secs}{detail}\n}}\n",
        escape(status),
        std::process::id()
    );
    let path = config::data_dir().join("state.json");
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, json).and_then(|_| std::fs::rename(&tmp, &path)).is_err() {
        log::warn!("Could not write {}", path.display());
    }
}

pub fn channels() -> ((Sender<RecorderCmd>, Receiver<RecorderCmd>), (Sender<Vec<f32>>, Receiver<Vec<f32>>)) {
    (mpsc::channel(), mpsc::channel())
}
