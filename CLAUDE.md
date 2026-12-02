# CLAUDE.md

Windows hold-to-talk dictation in Rust: hold a hotkey to record, release to
transcribe with Whisper (whisper.cpp, CUDA) and type into the focused window.
Version 2 of dictate-lite; the Python version ends at commit `1b1d105`.

## Build and test

```powershell
pwsh -File build.ps1                         # release build
pwsh -File build.ps1 test --release --lib    # unit tests
```

- Always build with `--release`. Any other profile recompiles whisper.cpp's
  CUDA kernels, which takes about 48 minutes on the development laptop.
- Windows locks a running exe. Exit the tray app (or rename the exe) before
  rebuilding.
- On networks that block certificate revocation lookups, cargo needs
  `CARGO_HTTP_CHECK_REVOKE=false` to fetch crates.

## Architecture

Three threads, connected by channels. The UI thread never blocks.

1. **UI thread** (`ui.rs`): hidden window, tray icon, `RegisterHotKey`.
   `WM_HOTKEY` is treated as a hint and confirmed against `GetAsyncKeyState`;
   a 10 ms timer detects release. Both only send `RecorderCmd`s.
2. **Recorder thread** (`engine.rs`, `capture.rs`): opens the mic per press via
   WASAPI by endpoint id (enumerated fresh each time), closes it on release,
   queues the clip.
3. **Transcriber thread** (`engine.rs`, `transcribe.rs`): loads the model, then
   processes clips in order: loudness gate, Silero speech detector, split at
   pauses if over 28 s, Whisper, sanitize, type.

Pure logic with unit tests lives in `hotkey.rs`, `text.rs`, `audio_logic.rs`
and `config.rs`. Win32 calls live in `ui.rs`, `capture.rs`, `inject.rs`.

## Decisions worth knowing

- **Mic open only while recording, unless `mic_hold_open_seconds` is set.**
  A Bluetooth headset held open drops to call-quality audio, so that is the
  default. But its mic takes about a second to open, which loses the first
  words; the hold window keeps it open (audio discarded) after a dictation
  so the next one starts instantly. The held mic is reused only if it is
  still alive and still the one a fresh enumeration picks.
- **Mic preference is saved only on explicit tray selection.** A fallback to
  the default mic never overwrites it.
- **Typing is Unicode `SendInput` in 32-char bursts with 100 ms pauses.** The
  pacing exists because faster input crashed Claude Code's terminal UI. Do
  not replace it with clipboard paste.
- **Typing waits for Alt/Ctrl/Win to be released before every burst.**
- **Clips are never sent to Whisper without detected speech.** It invents
  words ("you", "so") for silence and noise.
- **Long clips are cut at pauses.** The distil model garbles text at 30 s
  window boundaries, with or without timestamps.
- **Tones are `Beep` over a looping silent `PlaySound`, when
  `tone_lead_in_ms` is set.** An idle Bluetooth headset takes several hundred
  ms to wake and swallows the 160 ms tones. The first tone starts the silence
  and waits the lead-in; the silence then runs until 3 minutes after the last
  tone so later tones are immediate. Do not play the tones through
  `PlaySound`: it runs one sound per process, so each tone restarted the
  silence and was dropped.
- **Failures are loud:** error tone plus orange tray icon with the reason.

## Runtime files

`%LOCALAPPDATA%\dictate-rust\`: `config.toml`, `models\`, `dictate-rust.log`,
`state.json`. `DICTATE_RUST_DIR` relocates config and logs (models stay put)
and gives that profile its own single-instance lock, which is how tests run
beside a live instance. `DICTATE_RUST_TEST_WAV` substitutes a WAV for the
microphone audio.
