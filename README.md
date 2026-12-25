# dictate-linux

Local, real-time push-to-talk dictation for Linux Wayland.

Typing is slow, and cloud dictation sends your voice to someone else's servers. `dictate-linux` lets you hold a talk key (or toggle from a compositor shortcut), watch live words appear in a small non-focus-stealing bottom overlay, and have the cleaned-up transcript inserted straight into whatever app has focus — entirely on-device.

It ships as a **single Rust binary** (`dictate`) that provides both the daemon and control CLI, with no server, account, or runtime stack to manage.

## What it does

- **Push-to-talk or toggle** from a keyboard key or compositor shortcut.
- **Live transcript preview** in a bottom-center overlay that never steals focus.
- **Polished final transcript** inserted into the focused app: filler words (`um`, `uh`, `er`, `ah`, etc.) are removed with punctuation mending and sentence capitalization, and your custom vocabulary is applied.
- **On-device ASR** via ONNX Runtime on the CPU, with a streaming model for live text and a stronger final model for the finished transcript.
- **Flexible text injection**: direct input-method commit (`zwp_input_method_manager_v2`) when supported, otherwise clipboard + paste via a virtual keyboard, or clipboard-only mode.
- **Comfort features**: optional audio ducking while recording, start/stop/cancel cues, transcript history, and optional WAV retention.
- **Always-on or on-demand lifecycle**: run as a `systemd --user` service, or let CLI commands start the daemon automatically when needed.

## Supported environments

- Linux on Wayland.
- Most Wayland compositors work, including Hyprland and KDE Plasma. **noam** is a known exception.
- GNOME is not currently supported.
- If you run into problems on any environment, please [file an issue](https://github.com/t0ggl/dictate-linux/issues).

## Usage

Start dictation with either:

- **Right Alt** on your keyboard: hold for at least 350 ms while talking, or tap for hands-free recording. Press `Esc` to cancel the current recording.
- **Compositor shortcut**: bind `dictate toggle` (or `dictate start` / `dictate stop` / `dictate cancel`).
- **`Ctrl+Alt+V`** to re-insert the last transcript, or run `dictate paste-last`.

While recording, the overlay shows the live text, microphone activity, elapsed time, and an `esc cancels` hint. When you finish, the final transcript is inserted into the focused application.

The single `dictate` binary also provides:

```text
dictate start | stop | toggle | cancel | paste-last
dictate status | reload-vocab | quit | example-config
```

Run `dictate status` to check whether the daemon is ready, or `dictate quit` to stop it.

## Installation

### Prerequisites

- Rust toolchain (`cargo`, `rustc`)
- PipeWire (`pw-record`, `pw-play`, `wpctl`)
- `wl-clipboard` (`wl-copy`, `wl-paste`)
- `wtype` (optional fallback for virtual-keyboard paste)
- Development libraries: `libevdev`, Wayland, Cairo, and Pango

### Build from source

```sh
cargo build --release
install -Dm755 target/release/dictate ~/.local/bin/dictate
install -Dm755 target/release/dictate-settings ~/.local/bin/dictate-settings
install -Dm644 packaging/dictate-settings.desktop ~/.local/share/applications/dictate-settings.desktop
```

Make sure `~/.local/bin` is on your `PATH`. For a headless build without the GTK4 / libadwaita settings app, pass `--no-default-features`.

### Settings GUI (`dictate-settings`)

A lightweight GTK4 / libadwaita desktop settings app is built by default alongside `dictate` (disable with `--no-default-features`). It provides tabs to edit `~/.config/dictate/config.toml`, manage `vocabulary.txt` with one-click `reload-vocab`, browse/copy/delete `history.jsonl` transcripts, and monitor live daemon status (model readiness, load state, and Wayland IME availability). Distro packages include `dictate-settings` and its `.desktop` entry while keeping `gtk4` and `libadwaita` as optional runtime dependencies.

### Distro packages

Pre-configured packaging lives under [packaging/](packaging/README.md):

- **Arch Linux** ([packaging/arch/PKGBUILD](packaging/arch/PKGBUILD)): `cd packaging/arch && makepkg -si`
- **Fedora** ([packaging/fedora/dictate-linux.spec](packaging/fedora/dictate-linux.spec)): `./packaging/fedora/build-rpm.sh` and install the resulting RPM with `sudo dnf install`

Both packages install `/usr/bin/dictate` and `/usr/lib/systemd/user/dictate.service` (rewriting `ExecStart=` from `%h/.local/bin/dictate` to `/usr/bin/dictate daemon`). See [packaging/README.md](packaging/README.md) for full instructions.

### Keyboard permission

If you use the `evdev` talk key, make sure your user is in the `input` group:

```sh
sudo usermod -aG input "$USER"
# log out and back in for group membership to take effect
```

When `/dev/uinput` is writable, `dictate` grabs keyboard devices (`EVIOCGRAB`) and re-emits non-swallowed events through a paired `uinput` virtual device so solo talk-key presses (e.g. Right Alt opening application menus), `Esc` while recording, and `Ctrl+Alt+V` do not leak into focused applications. If `/dev/uinput` is unavailable, it falls back automatically to passive monitoring.

## Configuration

Create a config file with documented defaults:

```sh
mkdir -p ~/.config/dictate
dictate example-config > ~/.config/dictate/config.toml
```

See [config/config.example.toml](config/config.example.toml) for all options and their defaults. The config file controls:

- **Injection** (`inject_mode = "auto" | "ime" | "clipboard" | "paste"`): how text reaches the focused app. `auto` tries input-method commit first and falls back to clipboard + paste, restoring your previous clipboard after about 0.6 s. Terminal windows are detected and pasted with `Ctrl+Shift+V`; other apps use `Ctrl+V`.
- **Final model** (`final_model = "cohere-transcribe-nano"` by default for Cohere's 450M-parameter 14-language model with automatic language detection; `"parakeet-v3"` for 25 languages and `"parakeet-v2"` for English-only are also supported). The streaming model and final model are loaded automatically.
- **Audio ducking** (disabled by default; `duck_audio = false`): optionally lowers playback volume while recording and restores it afterwards. Set `duck_audio = true` to enable (`duck_mode = "streams"` by default to avoid the desktop volume OSD, or `"sink"` for `wpctl` sink ducking).
- **Start/stop/cancel cues** played through `pw-play`.
- **Lifecycle** (`idle_timeout` and `idle_action = "unload" | "exit"`): unload models or exit the daemon after inactivity.
- **History and audio retention** in `~/.local/share/dictate/`: history is stored in `history.jsonl`, with optional `audio/*.wav` retention (`0` to disable, `-1` to keep forever, or a number of days).

### Vocabulary

On first daemon start, `~/.config/dictate/vocabulary.txt` is seeded with a starter list if missing. It is plain text; entries are case-insensitive whole-word swaps applied longest-alias-first, and comments and blank lines are ignored. Apply changes without restarting the daemon:

```sh
dictate reload-vocab
```

### Lifecycle modes

#### Always-on (`systemd --user`)

Keeps the daemon and models warm:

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

#### On-demand (compositor shortcut)

Skip the systemd unit and bind `dictate toggle` (or `start`/`stop`). On first use, the CLI starts `dictate daemon` detached in the background, waits for `$XDG_RUNTIME_DIR/dictate.sock`, and sends the command. Set `idle_timeout = 600` and `idle_action = "unload"` (or `"exit"`) in `config.toml` to reclaim memory after inactivity.

### Hyprland keybindings

For `~/.config/hypr/hyprland.lua`:

```lua
-- Toggle hands-free dictation on Super+D
hl.bind("SUPER + D", hl.dsp.exec_cmd("dictate toggle"))

-- Cancel active recording
hl.bind("SUPER + SHIFT + D", hl.dsp.exec_cmd("dictate cancel"))

-- Re-paste last transcript
hl.bind("SUPER + ALT + V", hl.dsp.exec_cmd("dictate paste-last"))
```

Or with standard `hyprland.conf` syntax:

```ini
bind = SUPER, D, exec, dictate toggle
bind = SUPER SHIFT, D, exec, dictate cancel
bind = SUPER ALT, V, exec, dictate paste-last
```
