//! Whisper (whisper.cpp) model loading and transcription.

use crate::audio_logic;
use crate::config::Config;
use anyhow::{anyhow, Context, Result};
use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState, WhisperVadContext,
    WhisperVadContextParams, WhisperVadParams,
};

pub struct Transcriber {
    state: WhisperState,
    // The state borrows nothing from the context at the type level, but the
    // context must outlive it.
    _ctx: WhisperContext,
    beam_size: u32,
    language: String,
    vocabulary: String,
    vad: Option<WhisperVadContext>,
}

pub const VAD_MODEL_FILE: &str = "ggml-silero-v6.2.0.bin";
const MAX_PIECE_SAMPLES: usize = 28 * audio_logic::SAMPLE_RATE;

impl Transcriber {
    pub fn load(cfg: &Config) -> Result<Self> {
        let path = cfg.model_path();
        if !path.exists() {
            return Err(anyhow!(
                "model file not found: {} (run `dictate-rust download-model`)",
                path.display()
            ));
        }
        let mut params = WhisperContextParameters::default();
        params.use_gpu(cfg.use_gpu);
        params.flash_attn(cfg.use_gpu);
        let ctx = WhisperContext::new_with_params(&path, params)
            .with_context(|| format!("load model {}", path.display()))?;
        let state = ctx.create_state().context("create whisper state")?;

        let vad_path = crate::config::models_dir().join(VAD_MODEL_FILE);
        let vad = match WhisperVadContext::new(&vad_path.to_string_lossy(), WhisperVadContextParams::default()) {
            Ok(vad) if vad_path.exists() => Some(vad),
            _ => {
                log::warn!(
                    "Speech detector {} not loaded; noise may be transcribed as stray words \
                     (run `dictate-rust download-model`)",
                    vad_path.display()
                );
                None
            }
        };
        Ok(Self {
            state,
            _ctx: ctx,
            beam_size: cfg.beam_size,
            language: cfg.language.clone(),
            vocabulary: cfg.vocabulary.clone(),
            vad,
        })
    }

    /// Speech regions as sample ranges, from the Silero detector. `None`
    /// when the detector is unavailable or fails.
    fn speech_regions(&mut self, samples: &[f32]) -> Option<Vec<(usize, usize)>> {
        let vad = self.vad.as_mut()?;
        match vad.segments_from_samples(WhisperVadParams::default(), samples) {
            // Segment times are in centiseconds: 160 samples each at 16 kHz.
            Ok(segments) => Some(segments.map(|s| ((s.start * 160.0) as usize, (s.end * 160.0) as usize)).collect()),
            Err(e) => {
                log::warn!("Speech detector failed ({e:?}); transcribing anyway");
                None
            }
        }
    }

    /// Transcribe 16 kHz mono samples to raw text. Returns an empty string
    /// when the clip holds no speech: Whisper invents words ("you", "so")
    /// for noise and silence, so such clips are never sent to it.
    ///
    /// Whisper decodes 30 s windows, and this model garbles text at window
    /// boundaries, so longer clips are cut at pauses and decoded in pieces.
    pub fn transcribe(&mut self, samples: &[f32]) -> Result<String> {
        let regions = self.speech_regions(samples);
        if regions.as_ref().is_some_and(|r| r.is_empty()) {
            return Ok(String::new());
        }
        let pieces = audio_logic::plan_chunks(&regions.unwrap_or_default(), samples.len(), MAX_PIECE_SAMPLES);
        let mut text = String::new();
        for (start, end) in pieces {
            let piece = self.transcribe_piece(&samples[start..end])?;
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(piece.trim());
        }
        Ok(text)
    }

    fn transcribe_piece(&mut self, samples: &[f32]) -> Result<String> {
        let mut params = if self.beam_size > 1 {
            FullParams::new(SamplingStrategy::BeamSearch { beam_size: self.beam_size as i32, patience: -1.0 })
        } else {
            FullParams::new(SamplingStrategy::Greedy { best_of: 1 })
        };
        params.set_language(Some(&self.language));
        if !self.vocabulary.is_empty() {
            params.set_initial_prompt(&self.vocabulary);
        }
        params.set_print_progress(false);
        params.set_print_realtime(false);
        params.set_print_timestamps(false);
        params.set_print_special(false);
        params.set_no_timestamps(true);
        params.set_suppress_blank(true);
        params.set_suppress_nst(true);
        // Each utterance is independent; carrying context over invites
        // repetition of the previous dictation.
        params.set_no_context(true);

        self.state.full(params, samples).map_err(|e| anyhow!("whisper failed: {e:?}"))?;
        let mut text = String::new();
        for segment in self.state.as_iter() {
            text.push_str(&segment.to_str_lossy().map_err(|e| anyhow!("segment text: {e:?}"))?);
        }
        Ok(text)
    }
}

/// Keep whisper.cpp's own stderr chatter out of the console.
pub fn quiet_native_logging() {
    whisper_rs::install_logging_hooks();
}
