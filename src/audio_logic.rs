//! Pure audio decisions: is there speech in a clip, and which microphone to open.

pub const SAMPLE_RATE: usize = 16_000;
const MIN_CLIP_SECONDS: f32 = 0.3;
const WINDOW: usize = SAMPLE_RATE / 10; // 100 ms

#[derive(Debug, PartialEq)]
pub enum ClipVerdict {
    Speech,
    TooShort,
    /// Loudest 100 ms window RMS, below the threshold.
    TooQuiet(f32),
}

/// Loudest 100 ms window RMS. Speech is bursty, so a whole-clip average
/// under-reads any clip with pauses; the loudest window does not.
pub fn loudest_window_rms(samples: &[f32]) -> f32 {
    samples
        .chunks(WINDOW)
        .filter(|w| w.len() == WINDOW)
        .map(|w| (w.iter().map(|s| s * s).sum::<f32>() / w.len() as f32).sqrt())
        .fold(0.0, f32::max)
}

pub fn judge_clip(samples: &[f32], threshold: f32) -> ClipVerdict {
    if (samples.len() as f32) < MIN_CLIP_SECONDS * SAMPLE_RATE as f32 {
        return ClipVerdict::TooShort;
    }
    let loudest = loudest_window_rms(samples);
    if threshold > 0.0 && loudest < threshold {
        return ClipVerdict::TooQuiet(loudest);
    }
    ClipVerdict::Speech
}

/// Split a clip of `total` samples into pieces of at most `max` samples,
/// cutting in the middle of pauses between `speech` regions where possible.
/// A stretch with no usable pause is cut at `max`.
pub fn plan_chunks(speech: &[(usize, usize)], total: usize, max: usize) -> Vec<(usize, usize)> {
    let cuts: Vec<usize> = speech.windows(2).map(|w| (w[0].1 + w[1].0) / 2).collect();
    let mut pieces = Vec::new();
    let mut start = 0;
    while total - start > max {
        let limit = start + max;
        let cut = cuts.iter().copied().filter(|&c| c > start && c <= limit).next_back().unwrap_or(limit);
        pieces.push((start, cut));
        start = cut;
    }
    if start < total {
        pieces.push((start, total));
    }
    pieces
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mic {
    /// WASAPI endpoint id: stable across reboots, replug and reordering.
    pub id: String,
    pub name: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum MicChoice<'a> {
    /// The microphone the user picked is present.
    Preferred(&'a Mic),
    /// The picked microphone is absent; using the system default for now.
    /// The saved preference is left alone so it wins again when it returns.
    Fallback(&'a Mic),
    /// No preference saved: follow the system default.
    Default(&'a Mic),
    None,
}

/// Choose which microphone to open from a fresh enumeration.
pub fn choose_mic<'a>(
    mics: &'a [Mic],
    default_id: Option<&str>,
    saved_id: &str,
    saved_name: &str,
) -> MicChoice<'a> {
    let default = default_id.and_then(|id| mics.iter().find(|m| m.id == id)).or(mics.first());
    if saved_id.is_empty() && saved_name.is_empty() {
        return default.map_or(MicChoice::None, MicChoice::Default);
    }
    let preferred = mics
        .iter()
        .find(|m| !saved_id.is_empty() && m.id == saved_id)
        .or_else(|| mics.iter().find(|m| !saved_name.is_empty() && m.name == saved_name));
    match (preferred, default) {
        (Some(m), _) => MicChoice::Preferred(m),
        (None, Some(m)) => MicChoice::Fallback(m),
        (None, None) => MicChoice::None,
    }
}

/// Whether a microphone held open since the last dictation can serve the
/// next one: its stream must still be running and it must still be the
/// microphone a fresh enumeration would choose.
pub fn can_reuse_mic(held_id: &str, wanted_id: &str, held_alive: bool) -> bool {
    held_alive && held_id == wanted_id
}

pub const TONE_RATE: u32 = 44_100;

/// A 16-bit mono WAV of silence. Looped, it keeps an idle Bluetooth headset's
/// playback link awake, which otherwise swallows the short tones.
pub fn silence_wav(ms: u32) -> Vec<u8> {
    let data_len = TONE_RATE * ms / 1000 * 2;
    let mut wav = Vec::with_capacity(44 + data_len as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&TONE_RATE.to_le_bytes());
    wav.extend_from_slice(&(TONE_RATE * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.resize(44 + data_len as usize, 0);
    wav
}

/// Lead-in for the next tone. A headset already kept awake needs none, so
/// the tone is immediate.
pub fn tone_lead_in(configured_ms: u32, kept_awake: bool) -> u32 {
    if kept_awake {
        0
    } else {
        configured_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lead_in_is_only_used_while_the_headset_is_asleep() {
        assert_eq!(tone_lead_in(800, false), 800);
        assert_eq!(tone_lead_in(800, true), 0);
        assert_eq!(tone_lead_in(0, false), 0);
    }

    #[test]
    fn silence_wav_is_a_valid_wav_of_zeros() {
        let wav = silence_wav(1000);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..16], b"WAVEfmt ");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(u32::from_le_bytes(wav[4..8].try_into().unwrap()) as usize, wav.len() - 8);
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()) as usize, wav.len() - 44);
        // One second of 16-bit mono at 44.1 kHz.
        assert_eq!(wav.len() - 44, 2 * TONE_RATE as usize);
        assert!(wav[44..].iter().all(|&b| b == 0));
    }

    fn tone(seconds: f32, amplitude: f32) -> Vec<f32> {
        (0..(seconds * SAMPLE_RATE as f32) as usize)
            .map(|i| amplitude * (i as f32 * 0.2).sin())
            .collect()
    }

    #[test]
    fn short_clip_is_rejected() {
        assert_eq!(judge_clip(&tone(0.1, 0.5), 0.01), ClipVerdict::TooShort);
    }

    #[test]
    fn silence_is_too_quiet() {
        assert!(matches!(judge_clip(&vec![0.0; SAMPLE_RATE], 0.01), ClipVerdict::TooQuiet(_)));
    }

    #[test]
    fn brief_speech_in_long_silence_passes() {
        // Whole-clip RMS here is ~0.007, under the 0.01 gate that made the
        // Python app fall back to a peak rule for most real recordings.
        let mut clip = vec![0.0; SAMPLE_RATE * 10];
        clip.extend(tone(0.5, 0.05));
        assert_eq!(judge_clip(&clip, 0.01), ClipVerdict::Speech);
    }

    #[test]
    fn zero_threshold_disables_gate() {
        assert_eq!(judge_clip(&vec![0.0; SAMPLE_RATE], 0.0), ClipVerdict::Speech);
    }

    #[test]
    fn short_clip_is_one_piece() {
        assert_eq!(plan_chunks(&[(0, 50)], 100, 280), vec![(0, 100)]);
        assert!(plan_chunks(&[], 0, 280).is_empty());
    }

    #[test]
    fn long_clip_is_cut_at_the_last_pause_that_fits() {
        // Speech 0-100, 120-200, 220-300, 340-400; pauses centred at 110, 210, 320.
        let speech = [(0, 100), (120, 200), (220, 300), (340, 400)];
        assert_eq!(plan_chunks(&speech, 400, 250), vec![(0, 210), (210, 400)]);
    }

    #[test]
    fn stretch_without_a_pause_is_cut_at_the_limit() {
        assert_eq!(plan_chunks(&[(0, 700)], 700, 300), vec![(0, 300), (300, 600), (600, 700)]);
        assert_eq!(plan_chunks(&[], 500, 300), vec![(0, 300), (300, 500)]);
    }

    fn mics() -> Vec<Mic> {
        vec![
            Mic { id: "a".into(), name: "Array".into() },
            Mic { id: "h".into(), name: "Headset".into() },
        ]
    }

    #[test]
    fn no_preference_follows_default() {
        let m = mics();
        assert_eq!(choose_mic(&m, Some("h"), "", ""), MicChoice::Default(&m[1]));
    }

    #[test]
    fn preference_wins_by_id_then_name() {
        let m = mics();
        assert_eq!(choose_mic(&m, Some("a"), "h", "x"), MicChoice::Preferred(&m[1]));
        assert_eq!(choose_mic(&m, Some("a"), "gone", "Headset"), MicChoice::Preferred(&m[1]));
    }

    #[test]
    fn held_mic_is_reused_only_if_alive_and_still_the_wanted_one() {
        assert!(can_reuse_mic("h", "h", true));
        assert!(!can_reuse_mic("h", "a", true));
        assert!(!can_reuse_mic("h", "h", false));
    }

    #[test]
    fn missing_preference_falls_back_to_default() {
        let m = mics();
        assert_eq!(choose_mic(&m, Some("a"), "gone", "Gone"), MicChoice::Fallback(&m[0]));
        assert_eq!(choose_mic(&[], None, "gone", ""), MicChoice::None);
    }
}
