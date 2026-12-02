//! User configuration (TOML) and one-time import from dictate-lite's config.py.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Hold to record, release to transcribe. Modifiers + one key, e.g. "alt+f".
    pub hotkey: String,
    /// Model name (file ggml-<model>.bin in the models folder) or a full path.
    pub model: String,
    /// 1 = greedy (fastest), 5 = beam search.
    pub beam_size: u32,
    /// "en", "auto", or a language code.
    pub language: String,
    pub use_gpu: bool,
    /// Words the model should spell correctly, e.g. "Claude, TypeScript, JIRA".
    pub vocabulary: String,
    /// WASAPI endpoint id of the chosen microphone. Empty = system default.
    pub mic_id: String,
    /// Friendly name of the chosen microphone (shown in logs; fallback match).
    pub mic_name: String,
    /// Clips whose loudest 100 ms stays below this RMS are skipped. 0 disables.
    pub speech_threshold: f64,
    pub use_clipboard: bool,
    pub log_transcript_text: bool,
    pub max_typed_chars: usize,
    /// Characters typed per full-speed burst (0 = one char at a time).
    pub inject_chunk_chars: usize,
    pub inject_chunk_pause_ms: u64,
    pub max_recording_seconds: u64,
    /// Silence played before each tone. An idle Bluetooth headset needs a few
    /// hundred ms to wake and otherwise clips or drops the tone. When set,
    /// silence also plays for 3 minutes after each tone to keep the headset
    /// awake, so later tones are immediate. 0 = neither.
    pub tone_lead_in_ms: u32,
    /// Keep the microphone open (audio discarded) this long after a
    /// dictation, so the next one starts instantly. A Bluetooth headset mic
    /// takes about a second to open and loses the first words. While held,
    /// the headset stays in call-quality audio. 0 = open only while recording.
    pub mic_hold_open_seconds: u64,
    /// "debug", "info", "warn", "error".
    pub log_level: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            hotkey: "alt+f".into(),
            model: "distil-large-v3.5".into(),
            beam_size: 5,
            language: "en".into(),
            use_gpu: true,
            vocabulary: String::new(),
            mic_id: String::new(),
            mic_name: String::new(),
            speech_threshold: 0.01,
            use_clipboard: false,
            log_transcript_text: false,
            max_typed_chars: 1000,
            inject_chunk_chars: 32,
            inject_chunk_pause_ms: 100,
            max_recording_seconds: 120,
            tone_lead_in_ms: 0,
            mic_hold_open_seconds: 0,
            log_level: "info".into(),
        }
    }
}

/// Folder for config, models, logs. `DICTATE_RUST_DIR` overrides the default.
pub fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("DICTATE_RUST_DIR") {
        return PathBuf::from(dir);
    }
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("dictate-rust")
}

/// Models are large and shared, so they stay in the default location even
/// when `DICTATE_RUST_DIR` points config and logs elsewhere.
pub fn models_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    base.join("dictate-rust").join("models")
}

pub fn config_path() -> PathBuf {
    data_dir().join("config.toml")
}

impl Config {
    /// Load the config; a missing file yields defaults, a broken one is an error.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => Ok(toml::from_str::<Config>(&text)?.clamped()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Write atomically: temp file in the same folder, then rename over.
    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, toml::to_string_pretty(self)?)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    fn clamped(mut self) -> Self {
        self.beam_size = self.beam_size.clamp(1, 10);
        self.max_typed_chars = self.max_typed_chars.max(1);
        self.speech_threshold = self.speech_threshold.max(0.0);
        self.max_recording_seconds = self.max_recording_seconds.clamp(1, 600);
        self.tone_lead_in_ms = self.tone_lead_in_ms.min(2000);
        self.mic_hold_open_seconds = self.mic_hold_open_seconds.min(3600);
        self
    }

    pub fn model_path(&self) -> PathBuf {
        // "distil-large-v3.5" has a dot but is a name, so test for a real path.
        if self.model.ends_with(".bin") || self.model.contains(['\\', '/']) {
            return PathBuf::from(&self.model);
        }
        models_dir().join(format!("ggml-{}.bin", self.model))
    }

    /// Import the settings that carry over from a dictate-lite config.py.
    /// Microphone identity is not imported: it was a PortAudio index/name,
    /// not a WASAPI endpoint id.
    pub fn import_python(text: &str) -> Self {
        let mut cfg = Self::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            let key = key.trim();
            if key.starts_with('#') {
                continue;
            }
            let value = value.split('#').next().unwrap_or("").trim();
            let unquoted = value.trim_matches(|c| c == '\'' || c == '"');
            match key {
                "HOTKEY" => cfg.hotkey = unquoted.into(),
                "MODEL_SIZE" => cfg.model = unquoted.into(),
                "LANGUAGE" => cfg.language = unquoted.into(),
                "VOCABULARY" => cfg.vocabulary = unquoted.into(),
                "DEVICE" => cfg.use_gpu = unquoted == "cuda",
                "USE_CLIPBOARD" => cfg.use_clipboard = value == "True",
                "LOG_TRANSCRIPT_TEXT" => cfg.log_transcript_text = value == "True",
                "LOG_LEVEL" => cfg.log_level = unquoted.to_lowercase().replace("warning", "warn"),
                "BEAM_SIZE" => cfg.beam_size = value.parse().unwrap_or(cfg.beam_size),
                "MAX_TYPED_CHARS" => cfg.max_typed_chars = value.parse().unwrap_or(cfg.max_typed_chars),
                "INJECT_CHUNK_CHARS" => cfg.inject_chunk_chars = value.parse().unwrap_or(cfg.inject_chunk_chars),
                "INJECT_CHUNK_PAUSE_S" => {
                    if let Ok(s) = value.parse::<f64>() {
                        cfg.inject_chunk_pause_ms = (s * 1000.0) as u64;
                    }
                }
                _ => {}
            }
        }
        cfg.clamped()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_gives_defaults_and_partial_file_fills_in() {
        let dir = std::env::temp_dir().join(format!("dictate-rust-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        assert_eq!(Config::load(&path).unwrap(), Config::default());

        std::fs::write(&path, "hotkey = \"ctrl+f9\"\nbeam_size = 99\n").unwrap();
        let cfg = Config::load(&path).unwrap();
        assert_eq!(cfg.hotkey, "ctrl+f9");
        assert_eq!(cfg.beam_size, 10);
        assert_eq!(cfg.model, Config::default().model);

        cfg.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), cfg);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn broken_file_is_an_error_not_silent_defaults() {
        let path = std::env::temp_dir().join(format!("dictate-rust-bad-{}.toml", std::process::id()));
        std::fs::write(&path, "hotkey = [").unwrap();
        assert!(Config::load(&path).is_err());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn tone_lead_in_defaults_to_zero_and_is_capped() {
        assert_eq!(Config::default().tone_lead_in_ms, 0);
        let path = std::env::temp_dir().join(format!("dictate-rust-tone-{}.toml", std::process::id()));
        std::fs::write(&path, "tone_lead_in_ms = 400\n").unwrap();
        assert_eq!(Config::load(&path).unwrap().tone_lead_in_ms, 400);
        std::fs::write(&path, "tone_lead_in_ms = 99999\n").unwrap();
        assert_eq!(Config::load(&path).unwrap().tone_lead_in_ms, 2000);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn mic_hold_open_defaults_to_zero_and_is_capped() {
        assert_eq!(Config::default().mic_hold_open_seconds, 0);
        let path = std::env::temp_dir().join(format!("dictate-rust-hold-{}.toml", std::process::id()));
        std::fs::write(&path, "mic_hold_open_seconds = 600\n").unwrap();
        assert_eq!(Config::load(&path).unwrap().mic_hold_open_seconds, 600);
        std::fs::write(&path, "mic_hold_open_seconds = 99999\n").unwrap();
        assert_eq!(Config::load(&path).unwrap().mic_hold_open_seconds, 3600);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn imports_python_config() {
        let py = "# comment\nHOTKEY = 'ctrl+shift+d'\nMODEL_SIZE = 'distil-large-v3.5'\nDEVICE = 'cpu'\n\
                  BEAM_SIZE = 1  # greedy\nINJECT_CHUNK_PAUSE_S = 0.25\nUSE_CLIPBOARD = True\n\
                  LOG_LEVEL = 'WARNING'\nAUDIO_DEVICE = 'Microphone (Realtek)'\nVOCABULARY = 'Claude, JIRA'\n";
        let cfg = Config::import_python(py);
        assert_eq!(cfg.hotkey, "ctrl+shift+d");
        assert!(!cfg.use_gpu);
        assert_eq!(cfg.beam_size, 1);
        assert_eq!(cfg.inject_chunk_pause_ms, 250);
        assert!(cfg.use_clipboard);
        assert_eq!(cfg.log_level, "warn");
        assert_eq!(cfg.vocabulary, "Claude, JIRA");
        assert_eq!(cfg.mic_name, "");
    }

    #[test]
    fn model_path_accepts_name_or_file() {
        let mut cfg = Config::default();
        assert!(cfg.model_path().ends_with("dictate-rust/models/ggml-distil-large-v3.5.bin"));
        cfg.model = r"D:\m\custom.bin".into();
        assert_eq!(cfg.model_path(), PathBuf::from(r"D:\m\custom.bin"));
    }
}
