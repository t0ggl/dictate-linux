use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use evdev::{Device, EventType, KeyCode};
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

use crate::config::TalkKey;

/// Semantic events emitted by any `HotkeyBackend`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyEvent {
    Pressed,
    Released { held_for: Duration },
    Interrupted,
    Escape,
    PasteLast,
}

/// Platform backend trait for global hotkeys (e.g. `evdev`, future GNOME portal/extension).
pub trait HotkeyBackend: Send + Sync {
    fn set_recording(&self, recording: bool);
    fn shutdown(&self);
}

/// Pure, testable state machine decoding raw Linux `evdev` key events into `HotkeyEvent`s.
///
/// Mirrors `HotKey.swift`:
/// - Tracks the chosen right-side talk key independently of the left-side modifier.
/// - Ignores key autorepeat (`value == 2`).
/// - Pressing any other key while the talk key is held interrupts the press (modifier use).
/// - `Esc` emits `HotkeyEvent::Escape` (and reports `consumed = true`) only while recording.
/// - `Ctrl+Alt+V` (when enabled) emits `HotkeyEvent::PasteLast` (and reports `consumed = true`).
#[derive(Debug)]
pub struct HotkeyGestureDecoder {
    talk_key: KeyCode,
    paste_last_enabled: bool,
    swallow_escape: bool,
    down: bool,
    pressed_at: Option<Instant>,
    interrupted: bool,
    /// Tracks currently held modifiers (left/right Ctrl, left/right Alt, Shift, Meta) across devices.
    pressed_mods: HashSet<KeyCode>,
}

impl HotkeyGestureDecoder {
    pub fn new(talk_key: TalkKey, paste_last_enabled: bool) -> Self {
        Self {
            talk_key: talk_key.evdev_code(),
            paste_last_enabled,
            swallow_escape: false,
            down: false,
            pressed_at: None,
            interrupted: false,
            pressed_mods: HashSet::new(),
        }
    }

    pub fn set_talk_key(&mut self, talk_key: TalkKey) {
        self.talk_key = talk_key.evdev_code();
        self.down = false;
        self.pressed_at = None;
        self.interrupted = false;
    }

    pub fn set_paste_last_enabled(&mut self, enabled: bool) {
        self.paste_last_enabled = enabled;
    }

    pub fn set_swallow_escape(&mut self, swallow: bool) {
        self.swallow_escape = swallow;
    }

    pub fn is_down(&self) -> bool {
        self.down
    }

    /// Processes a single key event (`value`: `0` = release, `1` = press, `2` = repeat).
    /// Returns `(event, consumed)`.
    pub fn handle_key(
        &mut self,
        code: KeyCode,
        value: i32,
        now: Instant,
    ) -> (Option<HotkeyEvent>, bool) {
        // Ignore autorepeat entirely.
        if value == 2 {
            return (None, false);
        }

        let is_press = value == 1;

        // Track generic modifier keys for Ctrl+Alt+V detection.
        if is_modifier_key(code) {
            if is_press {
                self.pressed_mods.insert(code);
            } else {
                self.pressed_mods.remove(&code);
            }
        }

        // Exact talk key (distinguishes KEY_RIGHTALT from KEY_LEFTALT, etc.).
        if code == self.talk_key {
            if is_press && !self.down {
                self.down = true;
                self.interrupted = false;
                self.pressed_at = Some(now);
                return (Some(HotkeyEvent::Pressed), false);
            } else if !is_press && self.down {
                self.down = false;
                let held_for = self
                    .pressed_at
                    .take()
                    .map(|t| now.saturating_duration_since(t))
                    .unwrap_or_default();
                if self.interrupted {
                    self.interrupted = false;
                    return (None, false);
                }
                return (Some(HotkeyEvent::Released { held_for }), false);
            }
            return (None, false);
        }

        // Ignore releases of non-talk keys beyond modifier tracking.
        if !is_press {
            return (None, false);
        }

        // Esc cancels only while recording.
        if code == KeyCode::KEY_ESC && self.swallow_escape {
            return (Some(HotkeyEvent::Escape), true);
        }

        // Ctrl+Alt+V (either side Ctrl/Alt, no Shift/Meta) pastes last transcript.
        if self.paste_last_enabled && code == KeyCode::KEY_V && self.is_ctrl_alt_only() {
            return (Some(HotkeyEvent::PasteLast), true);
        }

        // Any other key pressed while talk key is held means modifier use (e.g. Alt+Tab, RightAlt+a).
        if self.down && !self.interrupted {
            self.interrupted = true;
            return (Some(HotkeyEvent::Interrupted), false);
        }

        (None, false)
    }

    fn is_ctrl_alt_only(&self) -> bool {
        let ctrl = self.pressed_mods.contains(&KeyCode::KEY_LEFTCTRL)
            || self.pressed_mods.contains(&KeyCode::KEY_RIGHTCTRL);
        let alt = self.pressed_mods.contains(&KeyCode::KEY_LEFTALT)
            || self.pressed_mods.contains(&KeyCode::KEY_RIGHTALT);
        let shift = self.pressed_mods.contains(&KeyCode::KEY_LEFTSHIFT)
            || self.pressed_mods.contains(&KeyCode::KEY_RIGHTSHIFT);
        let meta = self.pressed_mods.contains(&KeyCode::KEY_LEFTMETA)
            || self.pressed_mods.contains(&KeyCode::KEY_RIGHTMETA);
        ctrl && alt && !shift && !meta
    }
}

fn is_modifier_key(code: KeyCode) -> bool {
    matches!(
        code,
        KeyCode::KEY_LEFTCTRL
            | KeyCode::KEY_RIGHTCTRL
            | KeyCode::KEY_LEFTALT
            | KeyCode::KEY_RIGHTALT
            | KeyCode::KEY_LEFTSHIFT
            | KeyCode::KEY_RIGHTSHIFT
            | KeyCode::KEY_LEFTMETA
            | KeyCode::KEY_RIGHTMETA
    )
}

/// Passive `evdev` hotkey backend that watches all readable keyboard devices in `/dev/input/`.
///
/// Passive monitoring (no `EVIOCGRAB`) ensures a crash or hang can never lock out the user's
/// keyboard; `Esc` still cancels recordings immediately, though it is not swallowed from apps.
pub struct EvdevHotkeyBackend {
    recording: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
}

impl EvdevHotkeyBackend {
    pub fn start(
        talk_key: TalkKey,
        paste_last_enabled: bool,
        tx: mpsc::UnboundedSender<HotkeyEvent>,
    ) -> anyhow::Result<Self> {
        let recording = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::new(AtomicBool::new(false));
        let devices = find_keyboard_devices(talk_key.evdev_code());

        if devices.is_empty() {
            warn!("no readable /dev/input keyboard devices found for evdev hotkey");
        } else {
            info!(
                count = devices.len(),
                talk_key = %talk_key.short_label(),
                "evdev hotkey listener active"
            );
        }

        let rec_flag = recording.clone();
        let stop_flag = shutdown.clone();
        std::thread::Builder::new()
            .name("dictate-evdev".into())
            .spawn(move || {
                run_evdev_loop(devices, talk_key, paste_last_enabled, tx, rec_flag, stop_flag);
            })?;

        Ok(Self {
            recording,
            shutdown,
        })
    }
}

impl HotkeyBackend for EvdevHotkeyBackend {
    fn set_recording(&self, recording: bool) {
        self.recording.store(recording, Ordering::Relaxed);
    }

    fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
    }
}

fn find_keyboard_devices(talk_key: KeyCode) -> Vec<(PathBuf, Device)> {
    let Ok(entries) = std::fs::read_dir("/dev/input") else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !name.starts_with("event") {
            continue;
        }
        let Ok(dev) = Device::open(&path) else {
            continue;
        };
        let Some(keys) = dev.supported_keys() else {
            continue;
        };
        // Pick real keyboards that carry both regular keys (e.g. Esc/V) or the talk key.
        let is_kbd = keys.contains(KeyCode::KEY_ESC) && keys.contains(KeyCode::KEY_V);
        let has_talk = keys.contains(talk_key);
        if is_kbd || has_talk {
            debug!(path = %path.display(), name = dev.name().unwrap_or("?"), "opened evdev keyboard");
            found.push((path, dev));
        }
    }
    found
}

fn run_evdev_loop(
    mut devices: Vec<(PathBuf, Device)>,
    talk_key: TalkKey,
    paste_last_enabled: bool,
    tx: mpsc::UnboundedSender<HotkeyEvent>,
    recording: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
) {
    use std::os::fd::AsRawFd;

    let mut decoder = HotkeyGestureDecoder::new(talk_key, paste_last_enabled);
    let mut last_rescan = Instant::now();

    for (_, dev) in &mut devices {
        let _ = dev.set_nonblocking(true);
    }

    while !shutdown.load(Ordering::Relaxed) {
        // Periodically check for newly plugged keyboards when none are open.
        if devices.is_empty() && last_rescan.elapsed() > Duration::from_secs(3) {
            devices = find_keyboard_devices(talk_key.evdev_code());
            for (_, dev) in &mut devices {
                let _ = dev.set_nonblocking(true);
            }
            last_rescan = Instant::now();
        }

        if devices.is_empty() {
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }

        let mut pollfds: Vec<libc::pollfd> = devices
            .iter()
            .map(|(_, dev)| libc::pollfd {
                fd: dev.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();

        let rc = unsafe { libc::poll(pollfds.as_mut_ptr(), pollfds.len() as libc::nfds_t, 50) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }

        decoder.set_swallow_escape(recording.load(Ordering::Relaxed));

        let mut dead = Vec::new();
        for (idx, pfd) in pollfds.iter().enumerate() {
            if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                dead.push(idx);
                continue;
            }
            if pfd.revents & libc::POLLIN == 0 {
                continue;
            }
            let (path, dev) = &mut devices[idx];
            match dev.fetch_events() {
                Ok(events) => {
                    let now = Instant::now();
                    for ev in events {
                        if ev.event_type() != EventType::KEY {
                            continue;
                        }
                        let code = KeyCode::new(ev.code());
                        let (mapped, _consumed) = decoder.handle_key(code, ev.value(), now);
                        if let Some(hotkey_ev) = mapped
                            && tx.send(hotkey_ev).is_err()
                        {
                            return;
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => {
                    debug!(path = %path.display(), error = %e, "evdev device disconnected");
                    dead.push(idx);
                }
            }
        }

        for idx in dead.into_iter().rev() {
            devices.remove(idx);
        }
    }
}
