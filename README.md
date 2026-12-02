# dictate-lite (dictate-rust)

> **Version 2 is a complete rewrite in Rust.** The entire application has been
> ported from Python, and the Rust version (`dictate-rust`) is now the current
> version of this project. The last Python release is v1.12.0, at commit
> `1b1d105`; check that out if you need the old code.

Windows hold-to-talk dictation. Hold a hotkey, speak, release: the speech is
transcribed on the GPU with Whisper and typed into the focused window. Runs in
the system tray as a single executable, with no Python environment.

## Install

1. Download `dictate-rust-v<version>-win64.zip` from the
   [releases page](https://github.com/bigminer/dictate-lite/releases) and
   unzip it anywhere.
2. Double-click `dictate-rust.exe`. A gray circle appears in the system tray.
   On first run it downloads the speech model (about 1.5 GB); the circle turns
   green when ready.
3. Hold `Alt+F`, speak, release.

Needs Windows 10/11 and an NVIDIA GPU with a current driver. The zip carries
the NVIDIA cuBLAS and Microsoft C++ runtime DLLs, so no CUDA Toolkit install
is required. Behaviour without an NVIDIA GPU is untested.

## Use

```
dictate-rust.exe                     start in the tray
dictate-rust.exe healthcheck         record 4s, transcribe, report
dictate-rust.exe calibrate           measure room vs speech, set the threshold
dictate-rust.exe transcribe a.wav    transcribe a 16 kHz 16-bit WAV
dictate-rust.exe import-config <dictate-lite>\src\config.py
dictate-rust.exe download-model [name]
dictate-rust.exe type-test "<text>" [n]   type text into the focused window
```

Tray icon: gray = loading model, green = ready, red = recording,
yellow = transcribing, orange = a failure needs attention (hover for the reason).

Say "send it" at the end of a dictation to press Enter after the text.

Only one app can own a hotkey. Exit the Python version before starting this
one with the same hotkey; until then the icon is orange and it retries every 5s.

## Files

Everything lives in `%LOCALAPPDATA%\dictate-rust\`:

| File | Purpose |
|---|---|
| `config.toml` | Settings (created on first run; tray menu > Edit config) |
| `models\ggml-<model>.bin` | Whisper models in GGML format, plus the Silero speech detector |
| `dictate-rust.log` | Log, rotated at 2 MB |
| `state.json` | Last lifecycle state, for external tools |

## Configuration

```toml
hotkey = "alt+f"              # modifiers + one key
model = "distil-large-v3.5"   # name in models\, or a full path to a .bin
beam_size = 5                 # 1 = greedy (fastest)
language = "en"               # or "auto", or a language code
use_gpu = true
vocabulary = ""               # "Claude, TypeScript, JIRA"
mic_id = ""                   # set from the tray menu; empty = system default
mic_name = ""
speech_threshold = 0.01       # loudest-100ms RMS below this is skipped; 0 = off
use_clipboard = false
log_transcript_text = false
max_typed_chars = 1000
inject_chunk_chars = 32       # typed per burst (0 = one char per 10 ms)
inject_chunk_pause_ms = 100
max_recording_seconds = 120
tone_lead_in_ms = 0           # Bluetooth headsets: try 800 if tones clip or drop
mic_hold_open_seconds = 0     # Bluetooth mics: try 600 if first words are lost
log_level = "info"
```

Restart from the tray menu after editing.

## How it differs from the Python version

- Microphones are identified by WASAPI endpoint id and enumerated on every
  recording, so docking, unplugging or reordering devices cannot leave a stale
  device index behind.
- The microphone preference is saved only when you pick one in the tray menu.
  If it is unplugged, the system default is used until it returns.
- The hotkey thread never blocks. You can start the next dictation while the
  previous one is still transcribing; clips are typed in order.
- Typing waits before every burst until Alt/Ctrl/Win are released, so pressing
  the hotkey mid-typing pauses the text rather than firing shortcuts.
- The speech gate measures the loudest 100 ms, not the whole-clip average, and
  a Silero speech detector keeps noise from being transcribed as stray words.
- Clips longer than 28 s are cut at pauses and transcribed in pieces, because
  Whisper garbles text at its 30 s window boundaries.
- The hotkey is registered once. If another app owns it, the tray goes orange
  and registration is retried until it succeeds.

Not ported from the Python version (see `TODO.md`): open mic / wake word mode,
noise reduction, bare-modifier hotkeys (e.g. `right ctrl` alone), the log
diagnostics analyzer, and the `speak.py` / `claude_status_tts.py` side tools.

## Building

Needs rustup, Visual Studio 2022 with the C++ workload, the NVIDIA CUDA
Toolkit, and `libclang.dll` (for whisper.cpp's bindings). Without an LLVM
install, the `libclang` Python wheel contains the DLL:

```powershell
pip download libclang --no-deps -d $env:LOCALAPPDATA\dictate-rust\libclang
Expand-Archive (Get-Item $env:LOCALAPPDATA\dictate-rust\libclang\*.whl) $env:LOCALAPPDATA\dictate-rust\libclang
```

Then:

```powershell
pwsh -File build.ps1            # release build -> target\release\dictate-rust.exe
pwsh -File build.ps1 test --release --lib   # unit tests
```

Always pass `--release`: a debug build would recompile whisper.cpp from scratch.

The first build compiles whisper.cpp's CUDA kernels and takes a long time
(about 50 minutes on the development laptop); later builds reuse them.
For a CPU-only build: `pwsh -File build.ps1 build --release --no-default-features`.

The CUDA runtime DLLs (`cublas64_*.dll`, `cudart64_*.dll`) must be on `PATH`,
which the CUDA Toolkit installer sets up.
