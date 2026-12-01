# TODO

## Backlog

- [ ] **Open mic / wake word mode.** Hands-free dictation for when away from
  the keyboard, running alongside the hotkey (either trigger works at any
  time). Needs an ONNX runtime for the three OpenWakeWord models, an
  always-open mic with stream recovery, and a decision on where text goes
  when nobody is looking at the screen (focused window vs. a file).
  The Python version's implementation was unreliable in practice.
- [ ] Bare-modifier hotkeys (e.g. `right ctrl` alone). RegisterHotKey cannot
  express these; needs a low-level keyboard hook.
- [ ] Mic-muted warning on the tray while recording silence.
- [ ] Noise reduction before transcription.
- [ ] Log diagnostics analyzer.
- [ ] Installer / Start Menu shortcut / run at login.

## Open questions

- Two of six early end-to-end test runs lost characters at the start of the
  first typed text. Not reproduced in three later traced runs or in ten
  typing-only repeats. Cause unknown; `dictate-rust type-test` exists to
  probe a specific target application.
- The Python version's log showed bursts of 11-14 stale WM_HOTKEY messages
  per recording on two days. Never explained. This version ignores a hotkey
  message unless the keys are physically held.
