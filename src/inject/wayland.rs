use std::ffi::CString;
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tracing::{debug, info, warn};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_manager_v1::ExtDataControlManagerV1;
use wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_manager_v2::ZwpInputMethodManagerV2;
use wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_v2::{
    self, ZwpInputMethodV2,
};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1;
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1;
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1;

use crate::inject::{
    ActiveWindowDetector, ClipboardBackend, ClipboardSnapshot, ImeBackend, InjectError, KeyEmitter,
};

/// Minimal US XKB keymap covering Control_L, Shift_L, v, and Return for virtual keyboard paste.
const MINIMAL_XKB_KEYMAP: &str = r#"xkb_keymap {
  xkb_keycodes {
    <RTRN> = 36;
    <LCTL> = 37;
    <LFSH> = 50;
    <AB04> = 55;
  };
  xkb_types "minimal" {
    virtual_modifiers NumLock;
    type "ONE_LEVEL" { modifiers = none; };
    type "TWO_LEVEL" { modifiers = Shift; map[Shift] = Level2; };
  };
  xkb_compatibility "minimal" {
    interpret Any+AnyOf(all) { action = SetMods(modifiers=modMapMods); };
  };
  xkb_symbols "minimal" {
    key <RTRN> { [ Return ] };
    key <LCTL> { [ Control_L ] };
    key <LFSH> { [ Shift_L ] };
    key <AB04> { [ v, V ] };
    modifier_map Control { <LCTL> };
    modifier_map Shift { <LFSH> };
  };
};
"#;

const KEY_ENTER: u32 = 28;
const KEY_LEFTCTRL: u32 = 29;
const KEY_LEFTSHIFT: u32 = 42;
const KEY_V: u32 = 47;
const MOD_SHIFT: u32 = 1 << 0;
const MOD_CTRL: u32 = 1 << 2;

enum WaylandCmd {
    CommitIme {
        text: String,
        reply: mpsc::Sender<Result<(), InjectError>>,
    },
    SendPaste {
        terminal: bool,
        reply: mpsc::Sender<Result<(), InjectError>>,
    },
    SendReturn {
        reply: mpsc::Sender<Result<(), InjectError>>,
    },
    Shutdown,
}

struct WaylandState {
    seat: Option<WlSeat>,
    im_manager: Option<ZwpInputMethodManagerV2>,
    vk_manager: Option<ZwpVirtualKeyboardManagerV1>,
    has_ext_data_control: bool,
    has_wlr_data_control: bool,
    im: Option<ZwpInputMethodV2>,
    vk: Option<ZwpVirtualKeyboardV1>,
    im_pending_active: bool,
    im_active: Arc<AtomicBool>,
    im_serial: u32,
}

impl Dispatch<WlRegistry, ()> for WaylandState {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind::<WlSeat, _, _>(name, version.min(7), qh, ()));
                }
                "zwp_input_method_manager_v2" if state.im_manager.is_none() => {
                    state.im_manager = Some(registry.bind::<ZwpInputMethodManagerV2, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                }
                "zwp_virtual_keyboard_manager_v1" if state.vk_manager.is_none() => {
                    state.vk_manager = Some(registry.bind::<ZwpVirtualKeyboardManagerV1, _, _>(
                        name,
                        version.min(1),
                        qh,
                        (),
                    ));
                }
                "ext_data_control_manager_v1" => {
                    state.has_ext_data_control = true;
                }
                "zwlr_data_control_manager_v1" => {
                    state.has_wlr_data_control = true;
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlSeat, ()> for WaylandState {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: wayland_client::protocol::wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpInputMethodManagerV2, ()> for WaylandState {
    fn event(
        _: &mut Self,
        _: &ZwpInputMethodManagerV2,
        _: wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_manager_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpInputMethodV2, ()> for WaylandState {
    fn event(
        state: &mut Self,
        _: &ZwpInputMethodV2,
        event: zwp_input_method_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_input_method_v2::Event::Activate => {
                state.im_pending_active = true;
            }
            zwp_input_method_v2::Event::Deactivate => {
                state.im_pending_active = false;
            }
            zwp_input_method_v2::Event::Done => {
                state.im_serial = state.im_serial.wrapping_add(1);
                state
                    .im_active
                    .store(state.im_pending_active, Ordering::Release);
            }
            zwp_input_method_v2::Event::Unavailable => {
                warn!("zwp_input_method_v2 unavailable (another IME may be running on this seat)");
                state.im_pending_active = false;
                state.im_active.store(false, Ordering::Release);
                state.im = None;
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpVirtualKeyboardManagerV1, ()> for WaylandState {
    fn event(
        _: &mut Self,
        _: &ZwpVirtualKeyboardManagerV1,
        _: wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpVirtualKeyboardV1, ()> for WaylandState {
    fn event(
        _: &mut Self,
        _: &ZwpVirtualKeyboardV1,
        _: wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtDataControlManagerV1, ()> for WaylandState {
    fn event(
        _: &mut Self,
        _: &ExtDataControlManagerV1,
        _: wayland_protocols::ext::data_control::v1::client::ext_data_control_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrDataControlManagerV1, ()> for WaylandState {
    fn event(
        _: &mut Self,
        _: &ZwlrDataControlManagerV1,
        _: wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

/// Handle to the dedicated Wayland client thread providing both `ImeBackend`
/// (`zwp_input_method_manager_v2`) and `KeyEmitter` (`zwp_virtual_keyboard_manager_v1`).
pub struct WaylandHandle {
    tx: mpsc::Sender<WaylandCmd>,
    im_active: Arc<AtomicBool>,
    has_ime: bool,
    has_virtual_keyboard: bool,
    has_data_control: bool,
}

impl WaylandHandle {
    pub fn connect() -> anyhow::Result<Self> {
        let conn = Connection::connect_to_env()?;
        let mut event_queue = conn.new_event_queue::<WaylandState>();
        let qh = event_queue.handle();
        let display = conn.display();
        let _registry = display.get_registry(&qh, ());

        let im_active = Arc::new(AtomicBool::new(false));
        let mut state = WaylandState {
            seat: None,
            im_manager: None,
            vk_manager: None,
            has_ext_data_control: false,
            has_wlr_data_control: false,
            im: None,
            vk: None,
            im_pending_active: false,
            im_active: im_active.clone(),
            im_serial: 0,
        };

        event_queue.roundtrip(&mut state)?;

        if let (Some(seat), Some(im_mgr)) = (&state.seat, &state.im_manager) {
            state.im = Some(im_mgr.get_input_method(seat, &qh, ()));
        }
        if let (Some(seat), Some(vk_mgr)) = (&state.seat, &state.vk_manager) {
            let vk = vk_mgr.create_virtual_keyboard(seat, &qh, ());
            if let Ok((fd, size)) = create_keymap_memfd(MINIMAL_XKB_KEYMAP) {
                vk.keymap(
                    1, /* WL_KEYBOARD_KEYMAP_FORMAT_XKB_V1 */
                    fd.as_fd(),
                    size,
                );
            }
            state.vk = Some(vk);
        }

        event_queue.roundtrip(&mut state)?;

        let has_ime = state.im.is_some();
        let has_virtual_keyboard = state.vk.is_some();
        let has_data_control = state.has_ext_data_control || state.has_wlr_data_control;

        info!(
            ime = has_ime,
            virtual_keyboard = has_virtual_keyboard,
            data_control = has_data_control,
            "connected Wayland IME/input backend"
        );

        let (tx, rx) = mpsc::channel::<WaylandCmd>();
        std::thread::Builder::new()
            .name("dictate-wayland".into())
            .spawn(move || run_wayland_thread(conn, event_queue, state, rx))?;

        Ok(Self {
            tx,
            im_active,
            has_ime,
            has_virtual_keyboard,
            has_data_control,
        })
    }

    pub fn has_ime(&self) -> bool {
        self.has_ime
    }

    pub fn has_virtual_keyboard(&self) -> bool {
        self.has_virtual_keyboard
    }

    pub fn has_data_control(&self) -> bool {
        self.has_data_control
    }
}

impl Drop for WaylandHandle {
    fn drop(&mut self) {
        let _ = self.tx.send(WaylandCmd::Shutdown);
    }
}

fn create_keymap_memfd(keymap: &str) -> anyhow::Result<(OwnedFd, u32)> {
    let bytes = keymap.as_bytes();
    let total = bytes.len() + 1; // NUL-terminated for libxkbcommon
    let name = CString::new("dictate-keymap")?;
    let raw_fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
    if raw_fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    let mut file = std::fs::File::from(fd.try_clone()?);
    file.write_all(bytes)?;
    file.write_all(&[0])?;
    file.flush()?;
    Ok((fd, total as u32))
}

fn run_wayland_thread(
    conn: Connection,
    mut event_queue: wayland_client::EventQueue<WaylandState>,
    mut state: WaylandState,
    rx: mpsc::Receiver<WaylandCmd>,
) {
    let start = Instant::now();
    let ts = move || start.elapsed().as_millis() as u32;

    loop {
        let _ = event_queue.dispatch_pending(&mut state);
        let _ = conn.flush();

        // Drain any queued commands before waiting on the Wayland socket.
        loop {
            match rx.try_recv() {
                Ok(WaylandCmd::CommitIme { text, reply }) => {
                    let res = match &state.im {
                        Some(im) if state.im_active.load(Ordering::Acquire) => {
                            im.commit_string(text);
                            im.commit(state.im_serial);
                            let _ = conn.flush();
                            Ok(())
                        }
                        _ => Err(InjectError::ImeInactive),
                    };
                    let _ = reply.send(res);
                }
                Ok(WaylandCmd::SendPaste { terminal, reply }) => {
                    let res = match &state.vk {
                        Some(vk) => {
                            send_paste_keys(vk, terminal, ts());
                            let _ = conn.flush();
                            Ok(())
                        }
                        None => Err(InjectError::Paste(
                            "zwp_virtual_keyboard_v1 unavailable".into(),
                        )),
                    };
                    let _ = reply.send(res);
                }
                Ok(WaylandCmd::SendReturn { reply }) => {
                    let res = match &state.vk {
                        Some(vk) => {
                            vk.modifiers(0, 0, 0, 0);
                            vk.key(ts(), KEY_ENTER, 1);
                            vk.key(ts(), KEY_ENTER, 0);
                            let _ = conn.flush();
                            Ok(())
                        }
                        None => Err(InjectError::Paste(
                            "zwp_virtual_keyboard_v1 unavailable".into(),
                        )),
                    };
                    let _ = reply.send(res);
                }
                Ok(WaylandCmd::Shutdown) => return,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        }

        if let Some(guard) = event_queue.prepare_read() {
            let fd = guard.connection_fd().as_raw_fd();
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let rc = unsafe { libc::poll(&mut pfd, 1, 15) };
            if rc > 0 {
                let _ = guard.read();
            } else {
                drop(guard);
            }
        }
    }
}

fn send_paste_keys(vk: &ZwpVirtualKeyboardV1, terminal: bool, t: u32) {
    let mods = if terminal {
        MOD_CTRL | MOD_SHIFT
    } else {
        MOD_CTRL
    };
    vk.key(t, KEY_LEFTCTRL, 1);
    if terminal {
        vk.key(t, KEY_LEFTSHIFT, 1);
    }
    vk.modifiers(mods, 0, 0, 0);
    vk.key(t.wrapping_add(10), KEY_V, 1);
    vk.key(t.wrapping_add(30), KEY_V, 0);
    if terminal {
        vk.key(t.wrapping_add(40), KEY_LEFTSHIFT, 0);
    }
    vk.key(t.wrapping_add(40), KEY_LEFTCTRL, 0);
    vk.modifiers(0, 0, 0, 0);
}

impl ImeBackend for WaylandHandle {
    fn is_available(&self) -> bool {
        self.has_ime
    }

    fn is_active(&self) -> bool {
        self.has_ime && self.im_active.load(Ordering::Acquire)
    }

    fn commit_string(&self, text: &str) -> Result<(), InjectError> {
        let (reply_tx, reply_rx) = mpsc::channel();
        self.tx
            .send(WaylandCmd::CommitIme {
                text: text.to_owned(),
                reply: reply_tx,
            })
            .map_err(|_| InjectError::ImeInactive)?;
        reply_rx
            .recv_timeout(Duration::from_secs(1))
            .map_err(|_| InjectError::ImeInactive)?
    }
}

#[async_trait]
impl KeyEmitter for WaylandHandle {
    async fn send_paste(&self, terminal: bool) -> Result<(), InjectError> {
        if self.has_virtual_keyboard {
            let (reply_tx, reply_rx) = mpsc::channel();
            if self
                .tx
                .send(WaylandCmd::SendPaste {
                    terminal,
                    reply: reply_tx,
                })
                .is_ok()
                && let Ok(Ok(())) = reply_rx.recv_timeout(Duration::from_secs(1))
            {
                return Ok(());
            }
        }
        // Fallback to `wtype` if virtual keyboard failed or was unavailable.
        wtype_paste(terminal).await
    }

    async fn send_return(&self) -> Result<(), InjectError> {
        if self.has_virtual_keyboard {
            let (reply_tx, reply_rx) = mpsc::channel();
            if self
                .tx
                .send(WaylandCmd::SendReturn { reply: reply_tx })
                .is_ok()
                && let Ok(Ok(())) = reply_rx.recv_timeout(Duration::from_secs(1))
            {
                return Ok(());
            }
        }
        wtype_return().await
    }
}

async fn wtype_paste(terminal: bool) -> Result<(), InjectError> {
    let mut cmd = tokio::process::Command::new("wtype");
    cmd.args(["-M", "ctrl"]);
    if terminal {
        cmd.args(["-M", "shift"]);
    }
    cmd.args(["-k", "v"]);
    if terminal {
        cmd.args(["-m", "shift"]);
    }
    cmd.args(["-m", "ctrl"]);
    let status = cmd
        .status()
        .await
        .map_err(|e| InjectError::Paste(format!("failed to run wtype: {e}")))?;
    if !status.success() {
        return Err(InjectError::Paste(format!("wtype exited with {status}")));
    }
    Ok(())
}

async fn wtype_return() -> Result<(), InjectError> {
    let status = tokio::process::Command::new("wtype")
        .args(["-k", "Return"])
        .status()
        .await
        .map_err(|e| InjectError::Paste(format!("failed to run wtype: {e}")))?;
    if !status.success() {
        return Err(InjectError::Paste(format!("wtype exited with {status}")));
    }
    Ok(())
}

/// Fallback no-op IME when Wayland connection is unavailable.
#[derive(Debug, Default)]
pub struct UnavailableIme;

impl ImeBackend for UnavailableIme {
    fn is_active(&self) -> bool {
        false
    }
    fn commit_string(&self, _text: &str) -> Result<(), InjectError> {
        Err(InjectError::ImeInactive)
    }
}

/// `wtype`-only key emitter when native virtual keyboard is unavailable.
#[derive(Debug, Default)]
pub struct WtypeKeyEmitter;

#[async_trait]
impl KeyEmitter for WtypeKeyEmitter {
    async fn send_paste(&self, terminal: bool) -> Result<(), InjectError> {
        wtype_paste(terminal).await
    }

    async fn send_return(&self) -> Result<(), InjectError> {
        wtype_return().await
    }
}

/// Clipboard backend using `wl-copy`/`wl-paste` (which speak `ext_data_control_manager_v1`
/// and `zwlr_data_control_manager_v1` cleanly across Hyprland, Sway, Niri, and KWin).
#[derive(Debug, Default)]
pub struct WlClipboardBackend;

impl WlClipboardBackend {
    async fn list_types(&self) -> Vec<String> {
        let out = tokio::time::timeout(
            Duration::from_millis(500),
            tokio::process::Command::new("wl-paste")
                .arg("--list-types")
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .output(),
        )
        .await;
        let Ok(Ok(output)) = out else {
            return Vec::new();
        };
        if !output.status.success() {
            return Vec::new();
        }
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    }

    fn pick_mime(types: &[String]) -> Option<String> {
        for preferred in [
            "text/plain;charset=utf-8",
            "text/plain",
            "UTF8_STRING",
            "STRING",
        ] {
            if types.iter().any(|t| t == preferred) {
                return Some(preferred.to_owned());
            }
        }
        types.first().cloned()
    }
}

#[async_trait]
impl ClipboardBackend for WlClipboardBackend {
    async fn save(&self) -> Option<ClipboardSnapshot> {
        let types = self.list_types().await;
        let mime_type = Self::pick_mime(&types)?;
        let out = tokio::time::timeout(
            Duration::from_millis(800),
            tokio::process::Command::new("wl-paste")
                .args(["--no-newline", "--type", &mime_type])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .output(),
        )
        .await
        .ok()?
        .ok()?;
        if !out.status.success() {
            return None;
        }
        Some(ClipboardSnapshot {
            mime_type,
            data: out.stdout,
        })
    }

    async fn set_text(&self, text: &str) -> Result<(), InjectError> {
        let mut child = tokio::process::Command::new("wl-copy")
            .args(["--type", "text/plain;charset=utf-8"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| InjectError::Clipboard(format!("failed to spawn wl-copy: {e}")))?;

        if let Some(mut stdin) = child.stdin.take() {
            use tokio::io::AsyncWriteExt;
            stdin.write_all(text.as_bytes()).await.map_err(|e| {
                InjectError::Clipboard(format!("failed to write wl-copy stdin: {e}"))
            })?;
        }
        let status = tokio::time::timeout(Duration::from_secs(2), child.wait())
            .await
            .map_err(|_| InjectError::Clipboard("wl-copy timed out".into()))?
            .map_err(|e| InjectError::Clipboard(format!("wl-copy wait failed: {e}")))?;
        if !status.success() {
            return Err(InjectError::Clipboard(format!(
                "wl-copy exited with {status}"
            )));
        }
        Ok(())
    }

    async fn restore(&self, snapshot: Option<ClipboardSnapshot>) -> Result<(), InjectError> {
        let Some(snap) = snapshot else {
            let _ = tokio::process::Command::new("wl-copy")
                .arg("--clear")
                .status()
                .await;
            return Ok(());
        };
        let mut child = tokio::process::Command::new("wl-copy")
            .args(["--type", &snap.mime_type])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| InjectError::Clipboard(format!("failed to spawn wl-copy restore: {e}")))?;
        if let Some(mut stdin) = child.stdin.take() {
            use tokio::io::AsyncWriteExt;
            let _ = stdin.write_all(&snap.data).await;
        }
        let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
        Ok(())
    }
}

/// Detects the focused window class via `hyprctl activewindow -j` when running on Hyprland.
#[derive(Debug, Default)]
pub struct HyprlandWindowDetector;

impl ActiveWindowDetector for HyprlandWindowDetector {
    fn active_window_class(&self) -> Option<String> {
        if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
            return None;
        }
        let output = std::process::Command::new("hyprctl")
            .args(["activewindow", "-j"])
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let val: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
        let class = val
            .get("class")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .or_else(|| val.get("initialClass").and_then(|v| v.as_str()))
            .map(ToOwned::to_owned);
        debug!(window_class = ?class, "detected active Hyprland window");
        class
    }
}

/// Ensures `WEnum` stays referenced cleanly if protocol events expand later.
#[allow(dead_code)]
fn _unused(_: WEnum<wl_registry::Event>) {}
