# dictate-linux

Local, real-time push-to-talk dictation for Linux Wayland (Hyprland & KDE Plasma first, designed behind modular traits so GNOME can be added later without changing the core).

Inspired by the macOS `dictate` app: hold a talk key (or toggle from a compositor bind), watch live words appear in a non-focus-stealing bottom overlay, and insert the polished final transcript into whatever app has focus.

## Features

- **Single Rust binary (`dictate`)** providing both the daemon (`dictate daemon`) and control CLI (`start | stop | toggle | cancel | paste-last | status | reload-vocab | quit | download-models | example-config`).
- **Both lifecycle modes**:
  - Always-on via `systemd --user` (keeps models warm, `evdev` active).
  - On-demand startup: CLI commands (`start`, `stop`, `toggle`, `cancel`, `paste-last`, `reload-vocab`) auto-spawn `dictate daemon` detached if the Unix socket isn't running, wait for it to become ready, and send the command.
  - Optional `idle_timeout` (`0` = stay warm forever) with `idle_action = "unload" | "exit"`.
- **Dual-engine on-device ASR (ONNX Runtime CPU via `parakeet-rs`)**:
  - Live streaming: **Nemotron 0.6B streaming (560 ms, INT8)**.
  - Final pass: **Parakeet TDT 0.6B** (`parakeet-v2` English or `parakeet-v3` 25 languages, INT8).
  - Optional early-word peek bridge re-reading the first ~2.5 s using the already-loaded final model until Nemotron catches up, guarded by onset detection (two 40 ms frames out of three above 0.02 RMS), filler rejection, and Latin-script filtering.
- **Modular platform backends**:
  - `Injector` (`inject_mode = "auto" | "ime" | "clipboard" | "paste"`, default `"auto"`):
    - Primary: `zwp_input_method_manager_v2` (`commit_string`) when the focused surface has an active text input — zero keypress emulation, zero clipboard touch.
    - Fallback: clipboard (`wl-copy`/`wl-paste`, using `ext_data_control_manager_v1` / `zwlr_data_control_manager_v1`) + virtual keyboard (`zwp_virtual_keyboard_manager_v1`, with `wtype` fallback), sending `Ctrl+Shift+V` for terminal window classes detected via `hyprctl activewindow -j` and `Ctrl+V` otherwise, restoring the previous clipboard after ~0.6 s.
    - Clipboard-only mode.
  - `Overlay`: `zwlr_layer_shell_v1` bottom-center non-focus-stealing overlay rendered with Cairo/Pango (overlay layer, `keyboard_interactivity = none`, empty input region / click-through). Shows a pulsing mic-level dot, elapsed timer, status text, `esc cancels` hint, and settled + volatile transcript text.
  - `Hotkey`: passive `evdev` listener (tracks right-Alt independently of left-Alt, hold ≥ 350 ms vs tap < 350 ms hands-free lock, modifier interrupt cancels quietly, `Esc` cancels while recording, optional `Ctrl+Alt+V` paste-last) plus Unix socket IPC for compositor shortcuts.
- **Audio & feedback**:
  - Fresh `pw-record` PipeWire capture stream per recording (16 kHz mono f32, mic level meter, 3 s start/stop timeout guard with stuck tracking so device swaps never freeze the daemon).
  - Optional audio ducking (`duck_mode = "streams"` default via `pactl` so desktop volume OSDs stay silent and cues aren't ducked, or `"sink"` via `wpctl`; fades down on start, restores on stop/cancel/exit, skips near-zero initial volumes, leaves volume alone if adjusted manually while ducked).
  - Optional start/stop/cancel cues via `pw-play`.
- **Config, vocabulary & history (XDG dirs)**:
  - `~/.config/dictate/config.toml` (run `dictate example-config` for documented defaults).
  - `~/.config/dictate/vocabulary.txt` (plain-text, case-insensitive, whole-word, longest-alias-first swaps; comments and blank lines ignored; reload live with `dictate reload-vocab`).
  - `~/.local/share/dictate/history.jsonl` + optional `audio/*.wav` retention (`0` = don't save / delete all, `-1` = keep forever, positive `N` = keep `N` days).
  - Filler-word removal (`um`, `uh`, `erm`, `er`, `ah`, `hmm`, `mm`) with punctuation mending and sentence capitalization that preserves words like `umbrella`, `hmm-style`, and filenames like `server.ts`.

### Explicit non-goals for v1

- No GNOME backends yet (modular traits are in place so GNOME extension / IBus / `libei` can be added later).
- No `--transcribe <file> [--json]` CLI mode or subtitle segmentation.
- No Settings GUI or system tray.

## Build & install

Prerequisites (Arch Linux package names):
- Rust toolchain (`cargo`, `rustc`)
- `pipewire` (`pw-record`, `pw-play`, `wpctl`)
- `wl-clipboard` (`wl-copy`, `wl-paste`)
- `wtype` (optional fallback for virtual keyboard paste)
- `libevdev`, `wayland`, `cairo`, `pango`

```sh
cargo build --release
install -Dm755 target/release/dictate ~/.local/bin/dictate
```

### Distro packages

Pre-configured packaging lives under [packaging/](packaging/README.md):

- **Arch Linux** ([packaging/arch/PKGBUILD](packaging/arch/PKGBUILD)): `cd packaging/arch && makepkg -si`
- **Fedora** ([packaging/fedora/dictate-linux.spec](packaging/fedora/dictate-linux.spec)): `./packaging/fedora/build-rpm.sh` and install the resulting RPM with `sudo dnf install`

Both packages install `/usr/bin/dictate` and `/usr/lib/systemd/user/dictate.service` (rewriting `ExecStart=` from `%h/.local/bin/dictate` to `/usr/bin/dictate daemon`). See [packaging/README.md](packaging/README.md) for full instructions.

Make sure your user is in the `input` group if using the `evdev` talk key:

```sh
sudo usermod -aG input "$USER"
# log out and back in for group membership to take effect
```

## Model setup

On startup, `dictate daemon` ensures the configured ONNX models exist in `~/.local/share/dictate/models/` and automatically downloads any missing files. You can also pre-fetch them manually:

```sh
dictate download-models
```

Models downloaded by default:
- Live streaming: [`lokkju/nemotron-speech-streaming-en-0.6b-int8`](https://huggingface.co/lokkju/nemotron-speech-streaming-en-0.6b-int8) (~850 MB, dynamic INT8 quantized from `altunenes/parakeet-rs`; note its PolyForm Shield 1.0.0 license).
- Final pass (`final_model = "parakeet-v3"`, default): [`istupakov/parakeet-tdt-0.6b-v3-onnx`](https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx) INT8 (~634 MB). Set `final_model = "parakeet-v2"` for English-only (`istupakov/parakeet-tdt-0.6b-v2-onnx`).

## Configuration

```sh
mkdir -p ~/.config/dictate
dictate example-config > ~/.config/dictate/config.toml
```

See [config/config.example.toml](config/config.example.toml) for all options and defaults.

On first daemon start, `~/.config/dictate/vocabulary.txt` is seeded with a starter list if missing. Edit it and apply changes without restarting:

```sh
dictate reload-vocab
```

## Lifecycle modes

### 1. Always-on (`systemd --user`)

```sh
install -Dm644 systemd/dictate.service ~/.config/systemd/user/dictate.service
systemctl --user daemon-reload
systemctl --user enable --now dictate.service
```

Check status:

```sh
dictate status
journalctl --user -u dictate.service -f
```

### 2. On-demand (compositor shortcut)

Skip the systemd unit and bind `dictate toggle` (or `start`/`stop`). On first press, the CLI spawns `dictate daemon` in the background, waits for `$XDG_RUNTIME_DIR/dictate.sock`, and sends the command. Set `idle_timeout = 600` and `idle_action = "unload"` (or `"exit"`) in `config.toml` to reclaim memory after inactivity.

## Hyprland Lua configuration (`~/.config/hypr/hyprland.lua`)

```lua
-- Toggle hands-free dictation on Super+D
hl.bind("SUPER + D", hl.dsp.exec_cmd("dictate toggle"))

-- Cancel active recording
hl.bind("SUPER + SHIFT + D", hl.dsp.exec_cmd("dictate cancel"))

-- Re-paste last transcript
hl.bind("SUPER + ALT + V", hl.dsp.exec_cmd("dictate paste-last"))
```

If you prefer standard `hyprland.conf` syntax:

```ini
bind = SUPER, D, exec, dictate toggle
bind = SUPER SHIFT, D, exec, dictate cancel
bind = SUPER ALT, V, exec, dictate paste-last
```

> **Note on `evdev` and `Esc`:** `evdev` monitoring is intentionally passive (no `EVIOCGRAB`) so a daemon crash can never lock out your keyboard. Pressing `Esc` cancels an active recording immediately, though the `Esc` keystroke is not swallowed from the focused application.

## Testing

```sh
cargo test
```

Tests use fake/mock implementations of the backend traits to verify user-visible behavior: controller state machine, hotkey gesture decoding, text cleanup & vocabulary aliasing, speech gate & bridged live handover, injector selection & fallback, audio ducking, history & retention pruning, config parsing/validation, and Unix socket IPC end-to-end.

## Live verification checklist

Unit and integration tests cover all core logic and IPC without requiring audio hardware, downloaded ONNX weights, or a running Wayland seat. Before daily driving, verify live on the desktop:

1. `dictate download-models` downloads Nemotron INT8 and Parakeet TDT INT8 into `~/.local/share/dictate/models/`.
2. `dictate daemon` loads both models cleanly and `dictate status` reports `phase: "ready"`, `live_ready: true`, `final_ready: true`.
3. Hold / tap **Right Alt** triggers recording, shows the bottom-center overlay without stealing focus, and streams live words.
4. `zwp_input_method_manager_v2` commits directly into native Wayland apps (e.g. kitty/ghostty/foot/GTK4) without touching the clipboard, and falls back to clipboard + paste on XWayland apps (restoring the previous clipboard after 0.6 s).
5. `wpctl` ducking fades down on start, restores on stop/cancel, and respects manual volume changes during recording.
