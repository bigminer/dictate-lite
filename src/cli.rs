//! Console subcommands: healthcheck, calibrate, transcribe, import-config,
//! download-model.

use crate::audio_logic::{self, MicChoice, SAMPLE_RATE};
use crate::capture::{self, Capture};
use crate::config::{self, Config};
use crate::text;
use crate::transcribe::Transcriber;
use anyhow::{bail, Context, Result};
use std::io::Write;
use std::time::{Duration, Instant};

fn record(cfg: &Config, seconds: u64, prompt: &str) -> Result<Vec<f32>> {
    let (mics, default_id) = capture::list_mics()?;
    println!("Microphones:");
    for mic in &mics {
        let marks = [
            (Some(&mic.id) == default_id.as_ref()).then_some("default"),
            (mic.id == cfg.mic_id).then_some("selected"),
        ];
        let marks: Vec<&str> = marks.into_iter().flatten().collect();
        println!("  {} {}", mic.name, if marks.is_empty() { String::new() } else { format!("[{}]", marks.join(", ")) });
    }
    let mic = match audio_logic::choose_mic(&mics, default_id.as_deref(), &cfg.mic_id, &cfg.mic_name) {
        MicChoice::Preferred(m) | MicChoice::Default(m) => m,
        MicChoice::Fallback(m) => {
            println!("[WARN] Selected microphone '{}' is not connected.", cfg.mic_name);
            m
        }
        MicChoice::None => bail!("no microphone connected"),
    };
    println!("Using: {}", mic.name);
    for n in (1..=3).rev() {
        print!("{prompt} in {n}... \r");
        std::io::stdout().flush().ok();
        std::thread::sleep(Duration::from_secs(1));
    }
    let capture = Capture::start(&mic.id)?;
    println!("Recording {seconds}s (mic opened in {}ms)...        ", capture.open_ms);
    std::thread::sleep(Duration::from_secs(seconds));
    let (samples, failure) = capture.stop();
    if let Some(failure) = failure {
        bail!("microphone failed while recording: {failure}");
    }
    Ok(samples)
}

fn transcribe_and_report(cfg: &Config, samples: &[f32]) -> Result<String> {
    let started = Instant::now();
    let mut transcriber = Transcriber::load(cfg)?;
    println!("Model '{}' loaded in {}ms (gpu={})", cfg.model, started.elapsed().as_millis(), cfg.use_gpu);
    let started = Instant::now();
    let raw = transcriber.transcribe(samples)?;
    let seconds = samples.len() as f32 / SAMPLE_RATE as f32;
    println!("Transcribed {seconds:.1}s audio in {}ms", started.elapsed().as_millis());
    Ok(text::sanitize(&raw))
}

pub fn healthcheck(cfg: &Config) -> Result<()> {
    println!("=== dictate-rust healthcheck ===");
    println!("Hotkey: {}   Model: {}", cfg.hotkey, cfg.model);
    let samples = record(cfg, 4, "Say \"check one two three\"")?;
    let level = audio_logic::loudest_window_rms(&samples);
    println!("Loudest 100ms RMS: {level:.4} (speech threshold {})", cfg.speech_threshold);
    if level < 1e-5 {
        bail!("captured pure silence: check mic mute and Windows microphone privacy settings");
    }
    let heard = transcribe_and_report(cfg, &samples)?;
    println!("Heard: {}", if heard.is_empty() { "<nothing>" } else { &heard });
    let normalized = heard.to_lowercase();
    if normalized.contains("check") && (normalized.contains("three") || normalized.contains('3')) {
        println!("[PASS] Microphone and transcription are working.");
        Ok(())
    } else {
        bail!("phrase not recognized; dictation may still work, check the microphone choice")
    }
}

pub fn calibrate(cfg: &mut Config) -> Result<()> {
    println!("=== speech threshold calibration ===");
    let ambient = audio_logic::loudest_window_rms(&record(cfg, 3, "Stay QUIET")?);
    println!("Ambient loudest window: {ambient:.4}");
    let speech = audio_logic::loudest_window_rms(&record(cfg, 4, "SPEAK normally")?);
    println!("Speech loudest window:  {speech:.4}");
    if speech < ambient * 1.5 {
        bail!("speech was not clearly louder than the room; nothing saved");
    }
    let threshold = ((ambient + (speech - ambient) * 0.3).max(0.003) as f64 * 10_000.0).round() / 10_000.0;
    print!("Save speech_threshold = {threshold}? [Y/n] ");
    std::io::stdout().flush().ok();
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if matches!(answer.trim().to_lowercase().as_str(), "" | "y" | "yes") {
        cfg.speech_threshold = threshold;
        cfg.save(&config::config_path())?;
        println!("Saved. Restart dictate-rust from the tray menu to apply.");
    } else {
        println!("Not saved.");
    }
    Ok(())
}

pub fn read_wav(path: &str) -> Result<Vec<f32>> {
    let mut reader = hound::WavReader::open(path).with_context(|| format!("open {path}"))?;
    let spec = reader.spec();
    if spec.sample_rate as usize != SAMPLE_RATE || spec.bits_per_sample != 16 {
        bail!("{path}: need 16 kHz 16-bit PCM, got {} Hz {}-bit", spec.sample_rate, spec.bits_per_sample);
    }
    let all: Vec<i16> = reader.samples::<i16>().collect::<Result<_, _>>()?;
    Ok(all.iter().step_by(spec.channels as usize).map(|&s| s as f32 / 32768.0).collect())
}

pub fn transcribe_wav(cfg: &Config, path: &str) -> Result<()> {
    let samples = read_wav(path)?;
    println!("Clip verdict: {:?}", audio_logic::judge_clip(&samples, cfg.speech_threshold as f32));
    let heard = transcribe_and_report(cfg, &samples)?;
    println!("Text: {heard}");
    Ok(())
}

/// Type `text` into whatever window has focus after a short countdown, using
/// the configured pacing. For checking how a target application copes.
pub fn type_test(cfg: &Config, text: &str, repeats: usize) -> Result<()> {
    println!("Typing {} chars x{repeats} in 3s: focus the target window", text.chars().count());
    std::thread::sleep(Duration::from_secs(3));
    for _ in 0..repeats {
        crate::inject::type_text(
            text,
            cfg.inject_chunk_chars,
            Duration::from_millis(cfg.inject_chunk_pause_ms),
            Duration::from_secs(5),
        )?;
        crate::inject::press_enter()?;
        std::thread::sleep(Duration::from_millis(300));
    }
    Ok(())
}

pub fn import_config(source: &str) -> Result<()> {
    let text = std::fs::read_to_string(source).with_context(|| format!("read {source}"))?;
    let cfg = Config::import_python(&text);
    let path = config::config_path();
    if path.exists() {
        bail!("{} already exists; delete it first to re-import", path.display());
    }
    cfg.save(&path)?;
    println!("Imported {source} -> {}", path.display());
    println!("{}", toml::to_string_pretty(&cfg)?);
    Ok(())
}

pub fn download_model(cfg: &Config, name: Option<&str>) -> Result<()> {
    let name = name.unwrap_or(&cfg.model);
    let url = if name == "distil-large-v3.5" {
        "https://huggingface.co/distil-whisper/distil-large-v3.5-ggml/resolve/main/ggml-model.bin".to_string()
    } else {
        format!("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-{name}.bin")
    };
    let dir = config::models_dir();
    std::fs::create_dir_all(&dir)?;
    fetch(&url, &dir.join(format!("ggml-{name}.bin")), false)?;
    fetch_speech_detector(false)
}

fn fetch_speech_detector(quiet: bool) -> Result<()> {
    let vad = config::models_dir().join(crate::transcribe::VAD_MODEL_FILE);
    if vad.exists() {
        return Ok(());
    }
    let url = format!("https://huggingface.co/ggml-org/whisper-vad/resolve/main/{}", crate::transcribe::VAD_MODEL_FILE);
    fetch(&url, &vad, quiet)
}

/// First-run setup for the tray app: download whichever of the configured
/// model and the speech detector is missing. A model given as a file path
/// is the user's own and is never downloaded.
pub fn ensure_models(cfg: &Config) -> Result<()> {
    let model = cfg.model_path();
    if !model.exists() && model.starts_with(config::models_dir()) {
        log::info!("Model '{}' not found; downloading (first run)", cfg.model);
        std::fs::create_dir_all(config::models_dir())?;
        let url = if cfg.model == "distil-large-v3.5" {
            "https://huggingface.co/distil-whisper/distil-large-v3.5-ggml/resolve/main/ggml-model.bin".to_string()
        } else {
            format!("https://huggingface.co/ggerganov/whisper.cpp/resolve/main/ggml-{}.bin", cfg.model)
        };
        fetch(&url, &model, true)?;
    }
    if model.exists() {
        std::fs::create_dir_all(config::models_dir())?;
        fetch_speech_detector(true)?;
    }
    Ok(())
}

fn fetch(url: &str, dest: &std::path::Path, quiet: bool) -> Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let partial = dest.with_extension("bin.part");
    println!("Downloading {url}");
    // curl.exe ships with Windows. Best-effort revocation keeps the download
    // working on networks that block certificate revocation lookups.
    let mut curl = std::process::Command::new("curl.exe");
    curl.args(["-L", "--fail", "--ssl-revoke-best-effort", "-o"]).arg(&partial).arg(url);
    if quiet {
        // From the tray app there is no console; do not flash one.
        curl.arg("-s").creation_flags(CREATE_NO_WINDOW);
    }
    let status = curl.status().context("run curl.exe")?;
    if !status.success() {
        let _ = std::fs::remove_file(&partial);
        bail!("download failed ({status})");
    }
    std::fs::rename(&partial, dest)?;
    println!("Saved {}", dest.display());
    Ok(())
}
