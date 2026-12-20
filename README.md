# dictate-linux

Local, real-time push-to-talk dictation for Linux Wayland (Hyprland & KDE Plasma first, designed modularly so GNOME can be added later).

Inspired by the macOS `dictate` app: talk, watch live words appear in a non-focus-stealing bottom overlay, and insert the polished final transcript into whatever app has focus.

## Agreed architecture

- **Language**: Rust (single binary: daemon + control CLI).
- **Daemon lifecycle (both supported)**:
  - Always-on via `systemd --user` service (keeps models warm, listens on `evdev`).
  - On-demand via DE shortcut / Hyprland bind (`dictate toggle` spawns the daemon if not running, waits for socket, starts recording).
  - Optional `idle_timeout` in `config.toml` to unload/exit after inactivity.
  - Control CLI over a Unix socket: `start | stop | toggle | cancel | paste-last | status | reload-vocab | quit`.
- **Dual-engine ASR (on-device ONNX Runtime)**:
  - Live streaming: Nemotron 0.6B streaming (560 ms chunks).
  - Final pass: Parakeet TDT 0.6B (v2/v3).
  - Optional early-word peek bridge (re-reads the first ~2.5 s using the final model until Nemotron's first chunk arrives).
  - CPU-first (fast on modern x86_64); designed cleanly behind a trait so other backends can be swapped in.
- **Modular platform backends (for future GNOME support)**:
  - `Injector` trait (auto-detected from Wayland globals, configurable `auto | ime | clipboard | paste`):
    1. `zwp_input_method_manager_v2` (`commit_string`) — zero keypress emulation, zero clipboard touch when the focused app activates text input.
    2. Fallback: clipboard (`ext_data_control_manager_v1` / `zwlr_data_control_manager_v1` or `wl-copy`) + virtual-keyboard paste (`Ctrl+V` vs `Ctrl+Shift+V` for terminals), restoring the previous clipboard.
    3. Clipboard-only mode.
  - `Overlay` trait:
    1. `zwlr_layer_shell_v1` bottom-center non-focus-stealing overlay (Hyprland, Sway, Niri, KDE KWin).
    2. Designed so a GNOME backend can be plugged in later without touching the core.
  - `Hotkey` trait:
    1. `evdev` listener (tracks right-Alt independently of left-Alt, hold ≥ 350 ms vs tap for hands-free, cancels on modifier interrupt, Esc cancels while recording).
    2. Always paired with the Unix socket CLI so any DE/compositor shortcut works.
- **Audio**: PipeWire capture (fresh stream per recording, 16 kHz mono f32, level meter, timeout guard) + optional `wpctl` output ducking that respects manual volume changes.
- **Text & storage (XDG dirs)**:
  - `~/.config/dictate/config.toml`
  - `~/.config/dictate/vocabulary.txt` (plain-text alias swaps; acoustic CTC boosting omitted)
  - `~/.local/share/dictate/history.jsonl` (and optional WAV retention)
  - Filler-word removal and sentence capitalization.
- **Explicit non-goals for v1**:
  - GNOME-specific backends (extension, IBus, `libei` portal) — keep traits clean, don't implement yet.
  - `--transcribe <file> [--json]` CLI mode / subtitle segmentation.
  - Settings GUI / system tray (config file + CLI first).
