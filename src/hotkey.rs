use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use evdev::uinput::VirtualDevice;
use evdev::{AbsInfo, Device, EventType, InputEvent, KeyCode, UinputAbsSetup};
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

/// Platform backend trait for global hotkeys (e.g. `evdev`).
pub trait HotkeyBackend: Send + Sync {
    fn set_recording(&self, recording: bool);
    fn shutdown(&self);
}

/// Action returned when decoding a key event in grabbing (`EVIOCGRAB` + `uinput`) mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrabDecision {
    /// Semantic hotkey event emitted to the controller, if any.
    pub event: Option<HotkeyEvent>,
    /// Raw key events `(code, value)` to emit to the virtual keyboard, in order.
    pub forward: Vec<(KeyCode, i32)>,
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
    /// Whether the currently held talk key press has already been forwarded to the virtual keyboard.
    talk_key_forwarded: bool,
    /// Keys whose press was swallowed so their autorepeat and release are swallowed too.
    swallowed_keys: HashSet<KeyCode>,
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
            talk_key_forwarded: false,
            swallowed_keys: HashSet::new(),
            pressed_mods: HashSet::new(),
        }
    }

    pub fn set_talk_key(&mut self, talk_key: TalkKey) {
        self.talk_key = talk_key.evdev_code();
        self.down = false;
        self.pressed_at = None;
        self.interrupted = false;
        self.talk_key_forwarded = false;
        self.swallowed_keys.clear();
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

    /// Processes a single key event for grabbing (`EVIOCGRAB` + `uinput`) mode.
    ///
    /// Holds back the talk key press until either:
    /// - it is released solo (both press and release are swallowed so apps never see Alt/Ctrl/etc.), or
    /// - another non-swallowed key is pressed (replays talk key down before that key so combos work).
    pub fn handle_key_grab(&mut self, code: KeyCode, value: i32, now: Instant) -> GrabDecision {
        // Swallow repeats and releases of previously swallowed non-talk keys (e.g. Esc, V).
        if self.swallowed_keys.contains(&code) {
            if value == 0 {
                self.swallowed_keys.remove(&code);
            }
            return GrabDecision {
                event: None,
                forward: Vec::new(),
            };
        }

        // Ignore autorepeat for gesture detection, forwarding only if not suppressed.
        if value == 2 {
            let forward = if code == self.talk_key && self.down && !self.talk_key_forwarded {
                Vec::new()
            } else {
                vec![(code, value)]
            };
            return GrabDecision {
                event: None,
                forward,
            };
        }

        let is_press = value == 1;

        if is_modifier_key(code) {
            if is_press {
                self.pressed_mods.insert(code);
            } else {
                self.pressed_mods.remove(&code);
            }
        }

        // Exact talk key: suppress press until proven to be a modifier combo.
        if code == self.talk_key {
            if is_press && !self.down {
                self.down = true;
                self.interrupted = false;
                self.talk_key_forwarded = false;
                self.pressed_at = Some(now);
                return GrabDecision {
                    event: Some(HotkeyEvent::Pressed),
                    forward: Vec::new(),
                };
            } else if !is_press && self.down {
                self.down = false;
                let held_for = self
                    .pressed_at
                    .take()
                    .map(|t| now.saturating_duration_since(t))
                    .unwrap_or_default();
                if self.interrupted {
                    self.interrupted = false;
                    let forward = if self.talk_key_forwarded {
                        self.talk_key_forwarded = false;
                        vec![(code, 0)]
                    } else {
                        Vec::new()
                    };
                    return GrabDecision {
                        event: None,
                        forward,
                    };
                }
                return GrabDecision {
                    event: Some(HotkeyEvent::Released { held_for }),
                    forward: Vec::new(),
                };
            }
            return GrabDecision {
                event: None,
                forward: if is_press {
                    Vec::new()
                } else {
                    vec![(code, value)]
                },
            };
        }

        // Non-talk key releases pass through.
        if !is_press {
            return GrabDecision {
                event: None,
                forward: vec![(code, value)],
            };
        }

        // Esc cancels only while recording and is swallowed from apps.
        if code == KeyCode::KEY_ESC && self.swallow_escape {
            self.swallowed_keys.insert(code);
            return GrabDecision {
                event: Some(HotkeyEvent::Escape),
                forward: Vec::new(),
            };
        }

        // Ctrl+Alt+V (either side Ctrl/Alt, no Shift/Meta) pastes last transcript and is swallowed.
        if self.paste_last_enabled && code == KeyCode::KEY_V && self.is_ctrl_alt_only() {
            self.swallowed_keys.insert(code);
            if self.down && !self.interrupted {
                self.interrupted = true;
            }
            return GrabDecision {
                event: Some(HotkeyEvent::PasteLast),
                forward: Vec::new(),
            };
        }

        // Any other key pressed while talk key is held means modifier use:
        // replay the held talk key down before forwarding this key.
        if self.down && !self.interrupted {
            self.interrupted = true;
            let mut forward = Vec::with_capacity(2);
            if !self.talk_key_forwarded {
                self.talk_key_forwarded = true;
                forward.push((self.talk_key, 1));
            }
            forward.push((code, value));
            return GrabDecision {
                event: Some(HotkeyEvent::Interrupted),
                forward,
            };
        }

        GrabDecision {
            event: None,
            forward: vec![(code, value)],
        }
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

const VIRTUAL_DEVICE_PREFIX: &str = "dictate-uinput";

/// `evdev` hotkey backend that watches all readable keyboard devices in `/dev/input/`.
///
/// When `/dev/uinput` is writable, each keyboard device is exclusively grabbed (`EVIOCGRAB`) and
/// non-swallowed events are re-emitted through a paired `uinput` virtual device. This prevents
/// solo talk-key presses (e.g. Right Alt opening Electron/T3 File menus), `Esc` while recording,
/// and `Ctrl+Alt+V` from leaking into focused applications. If `/dev/uinput` is unavailable or
/// grabbing fails, the listener falls back automatically to passive (non-grabbing) monitoring.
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
        let devices = open_keyboard_devices(talk_key.evdev_code());

        if devices.is_empty() {
            warn!("no readable /dev/input keyboard devices found for evdev hotkey");
        } else {
            let grabbed = devices.iter().filter(|d| d.virtual_dev.is_some()).count();
            info!(
                count = devices.len(),
                grabbed,
                talk_key = %talk_key.short_label(),
                "evdev hotkey listener active"
            );
        }

        let rec_flag = recording.clone();
        let stop_flag = shutdown.clone();
        std::thread::Builder::new()
            .name("dictate-evdev".into())
            .spawn(move || {
                run_evdev_loop(
                    devices,
                    talk_key,
                    paste_last_enabled,
                    tx,
                    rec_flag,
                    stop_flag,
                );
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

struct ManagedDevice {
    path: PathBuf,
    dev: Device,
    virtual_dev: Option<VirtualDevice>,
}

impl Drop for ManagedDevice {
    fn drop(&mut self) {
        if self.virtual_dev.is_some() {
            let _ = self.dev.ungrab();
        }
    }
}

fn create_virtual_device(src: &Device) -> std::io::Result<VirtualDevice> {
    let base_name = src.name().unwrap_or("keyboard");
    let vname = format!("{VIRTUAL_DEVICE_PREFIX} ({base_name})");
    let mut builder = VirtualDevice::builder()?
        .name(&vname)
        .input_id(src.input_id());

    if let Some(keys) = src.supported_keys() {
        builder = builder.with_keys(keys)?;
    }
    if let Some(rel) = src.supported_relative_axes() {
        builder = builder.with_relative_axes(rel)?;
    }
    if let Some(abs_axes) = src.supported_absolute_axes() {
        for axis in abs_axes.iter() {
            if let Ok(state) = src.get_abs_state()
                && let Some(info) = state.get(axis.0 as usize)
            {
                let setup = UinputAbsSetup::new(
                    axis,
                    AbsInfo::new(
                        info.value,
                        info.minimum,
                        info.maximum,
                        info.fuzz,
                        info.flat,
                        info.resolution,
                    ),
                );
                builder = builder.with_absolute_axis(&setup)?;
            }
        }
    }
    if let Some(sw) = src.supported_switches() {
        builder = builder.with_switches(sw)?;
    }
    if let Some(msc) = src.misc_properties() {
        builder = builder.with_msc(msc)?;
    }
    builder = builder.with_properties(src.properties())?;
    builder.build()
}

fn open_keyboard_devices(talk_key: KeyCode) -> Vec<ManagedDevice> {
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
        let Ok(mut dev) = Device::open(&path) else {
            continue;
        };
        let dev_name = dev.name().unwrap_or("?").to_owned();
        // Never open our own uinput virtual devices.
        if dev_name.starts_with(VIRTUAL_DEVICE_PREFIX) {
            continue;
        }
        let Some(keys) = dev.supported_keys() else {
            continue;
        };
        // Pick real keyboards that carry both regular keys (e.g. Esc/V) or the talk key.
        let is_kbd = keys.contains(KeyCode::KEY_ESC) && keys.contains(KeyCode::KEY_V);
        let has_talk = keys.contains(talk_key);
        if is_kbd || has_talk {
            let _ = dev.set_nonblocking(true);
            let virtual_dev = match create_virtual_device(&dev) {
                Ok(vdev) => match dev.grab() {
                    Ok(()) => {
                        debug!(path = %path.display(), name = %dev_name, "grabbed evdev keyboard with uinput");
                        Some(vdev)
                    }
                    Err(e) => {
                        warn!(
                            path = %path.display(),
                            name = %dev_name,
                            error = %e,
                            "failed to grab evdev keyboard; falling back to passive mode"
                        );
                        None
                    }
                },
                Err(e) => {
                    warn!(
                        path = %path.display(),
                        name = %dev_name,
                        error = %e,
                        "uinput unavailable; falling back to passive evdev monitoring"
                    );
                    None
                }
            };
            found.push(ManagedDevice {
                path,
                dev,
                virtual_dev,
            });
        }
    }
    found
}

fn run_evdev_loop(
    mut devices: Vec<ManagedDevice>,
    talk_key: TalkKey,
    paste_last_enabled: bool,
    tx: mpsc::UnboundedSender<HotkeyEvent>,
    recording: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
) {
    use std::os::fd::AsRawFd;

    let mut decoder = HotkeyGestureDecoder::new(talk_key, paste_last_enabled);
    let mut last_rescan = Instant::now();

    while !shutdown.load(Ordering::Relaxed) {
        // Periodically check for newly plugged keyboards when none are open.
        if devices.is_empty() && last_rescan.elapsed() > Duration::from_secs(3) {
            devices = open_keyboard_devices(talk_key.evdev_code());
            last_rescan = Instant::now();
        }

        if devices.is_empty() {
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }

        let mut pollfds: Vec<libc::pollfd> = devices
            .iter()
            .map(|managed| libc::pollfd {
                fd: managed.dev.as_raw_fd(),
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
            let managed = &mut devices[idx];
            match managed.dev.fetch_events() {
                Ok(events) => {
                    let now = Instant::now();
                    let mut to_emit: Vec<InputEvent> = Vec::new();
                    let grabbing = managed.virtual_dev.is_some();

                    for ev in events {
                        if ev.event_type() == EventType::KEY {
                            let code = KeyCode::new(ev.code());
                            if grabbing {
                                let decision = decoder.handle_key_grab(code, ev.value(), now);
                                for (fwd_code, fwd_val) in decision.forward {
                                    to_emit.push(InputEvent::new(
                                        EventType::KEY.0,
                                        fwd_code.0,
                                        fwd_val,
                                    ));
                                }
                                if let Some(hotkey_ev) = decision.event
                                    && tx.send(hotkey_ev).is_err()
                                {
                                    return;
                                }
                            } else {
                                let (mapped, _consumed) = decoder.handle_key(code, ev.value(), now);
                                if let Some(hotkey_ev) = mapped
                                    && tx.send(hotkey_ev).is_err()
                                {
                                    return;
                                }
                            }
                        } else if grabbing && ev.event_type() != EventType::SYNCHRONIZATION {
                            to_emit.push(ev);
                        }
                    }

                    if let Some(vdev) = &mut managed.virtual_dev
                        && !to_emit.is_empty()
                        && let Err(e) = vdev.emit(&to_emit)
                    {
                        debug!(path = %managed.path.display(), error = %e, "uinput emit failed");
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => {
                    debug!(path = %managed.path.display(), error = %e, "evdev device disconnected");
                    dead.push(idx);
                }
            }
        }

        for idx in dead.into_iter().rev() {
            devices.remove(idx);
        }
    }
}
