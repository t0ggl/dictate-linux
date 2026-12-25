use std::ffi::CString;
use std::io::{Seek, Write};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use tracing::{debug, warn};
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_region::WlRegion;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_shm::{Format, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::{
    Layer, ZwlrLayerShellV1,
};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1,
};

use crate::overlay::{Overlay, OverlayPhase, OverlayState};

const OVERLAY_WIDTH: u32 = 680;
const OVERLAY_HEIGHT: u32 = 176;
const COMPACT_WIDTH: u32 = 390;
const COMPACT_HEIGHT: u32 = 52;
const MARGIN_BOTTOM: i32 = 40;
const CORNER_RADIUS: f64 = 12.0;

// Dark ink palette for the overlay.
const BG_R: f64 = 0x21 as f64 / 255.0;
const BG_G: f64 = 0x2C as f64 / 255.0;
const BG_B: f64 = 0x37 as f64 / 255.0;
const RULE_R: f64 = 0x2A as f64 / 255.0;
const RULE_G: f64 = 0x35 as f64 / 255.0;
const RULE_B: f64 = 0x3F as f64 / 255.0;
const FG_R: f64 = 0xDD as f64 / 255.0;
const FG_G: f64 = 0xE5 as f64 / 255.0;
const FG_B: f64 = 0xEC as f64 / 255.0;
const LABEL_R: f64 = 0x95 as f64 / 255.0;
const LABEL_G: f64 = 0xA4 as f64 / 255.0;
const LABEL_B: f64 = 0xB2 as f64 / 255.0;
const LIVE_R: f64 = 0x74 as f64 / 255.0;
const LIVE_G: f64 = 0xB1 as f64 / 255.0;
const LIVE_B: f64 = 0xE6 as f64 / 255.0;

enum OverlayCmd {
    Show(OverlayState),
    Update(OverlayState),
    Hide,
    Shutdown,
}

/// Non-focus-stealing bottom-center overlay using `zwlr_layer_shell_v1` + Cairo/Pango.
/// Works across Hyprland, Sway, Niri, and KDE KWin.
pub struct LayerShellOverlay {
    tx: mpsc::Sender<OverlayCmd>,
}

impl LayerShellOverlay {
    pub fn start() -> anyhow::Result<Self> {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("dictate-overlay".into())
            .spawn(move || {
                if let Err(err) = run_overlay_loop(rx) {
                    warn!(error = %err, "layer-shell overlay thread exited with error");
                }
            })?;
        Ok(Self { tx })
    }
}

impl Overlay for LayerShellOverlay {
    fn show(&self, state: OverlayState) {
        let _ = self.tx.send(OverlayCmd::Show(state));
    }

    fn update(&self, state: OverlayState) {
        let _ = self.tx.send(OverlayCmd::Update(state));
    }

    fn hide(&self) {
        let _ = self.tx.send(OverlayCmd::Hide);
    }
}

impl Drop for LayerShellOverlay {
    fn drop(&mut self) {
        let _ = self.tx.send(OverlayCmd::Shutdown);
    }
}

struct ShellGlobals {
    compositor: Option<WlCompositor>,
    shm: Option<WlShm>,
    layer_shell: Option<ZwlrLayerShellV1>,
    configured: bool,
    closed: bool,
}

impl Dispatch<WlRegistry, ()> for ShellGlobals {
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
                "wl_compositor" if state.compositor.is_none() => {
                    state.compositor =
                        Some(registry.bind::<WlCompositor, _, _>(name, version.min(4), qh, ()));
                }
                "wl_shm" if state.shm.is_none() => {
                    state.shm = Some(registry.bind::<WlShm, _, _>(name, version.min(1), qh, ()));
                }
                "zwlr_layer_shell_v1" if state.layer_shell.is_none() => {
                    state.layer_shell =
                        Some(registry.bind::<ZwlrLayerShellV1, _, _>(name, version.min(4), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<WlCompositor, ()> for ShellGlobals {
    fn event(
        _: &mut Self,
        _: &WlCompositor,
        _: wayland_client::protocol::wl_compositor::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlShm, ()> for ShellGlobals {
    fn event(
        _: &mut Self,
        _: &WlShm,
        _: wayland_client::protocol::wl_shm::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlShmPool, ()> for ShellGlobals {
    fn event(
        _: &mut Self,
        _: &WlShmPool,
        _: wayland_client::protocol::wl_shm_pool::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlBuffer, ()> for ShellGlobals {
    fn event(
        _: &mut Self,
        _: &WlBuffer,
        _: wayland_client::protocol::wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlRegion, ()> for ShellGlobals {
    fn event(
        _: &mut Self,
        _: &WlRegion,
        _: wayland_client::protocol::wl_region::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSurface, ()> for ShellGlobals {
    fn event(
        _: &mut Self,
        _: &WlSurface,
        _: wayland_client::protocol::wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrLayerShellV1, ()> for ShellGlobals {
    fn event(
        _: &mut Self,
        _: &ZwlrLayerShellV1,
        _: wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for ShellGlobals {
    fn event(
        state: &mut Self,
        layer_surface: &ZwlrLayerSurfaceV1,
        event: wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Event;
        match event {
            Event::Configure { serial, .. } => {
                layer_surface.ack_configure(serial);
                state.configured = true;
            }
            Event::Closed => {
                state.closed = true;
            }
            _ => {}
        }
    }
}

struct ActiveSurface {
    surface: WlSurface,
    layer_surface: ZwlrLayerSurfaceV1,
    shm_file: std::fs::File,
    _pool: WlShmPool,
    buffer: WlBuffer,
    width: u32,
    height: u32,
}

impl Drop for ActiveSurface {
    fn drop(&mut self) {
        self.layer_surface.destroy();
        self.surface.destroy();
    }
}

fn surface_dims(state: &OverlayState) -> (u32, u32) {
    if state.compact {
        (COMPACT_WIDTH, COMPACT_HEIGHT)
    } else {
        (OVERLAY_WIDTH, OVERLAY_HEIGHT)
    }
}

fn create_active_surface(
    conn: &Connection,
    event_queue: &mut wayland_client::EventQueue<ShellGlobals>,
    globals: &mut ShellGlobals,
    width: u32,
    height: u32,
) -> anyhow::Result<ActiveSurface> {
    let qh = event_queue.handle();
    let compositor = globals
        .compositor
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("missing wl_compositor"))?;
    let shm = globals
        .shm
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing wl_shm"))?;
    let layer_shell = globals
        .layer_shell
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("missing zwlr_layer_shell_v1"))?;

    let surface = compositor.create_surface(&qh, ());
    // Empty input region makes the overlay fully click-through.
    let empty_region = compositor.create_region(&qh, ());
    surface.set_input_region(Some(&empty_region));
    empty_region.destroy();

    let layer_surface = layer_shell.get_layer_surface(
        &surface,
        None,
        Layer::Overlay,
        "dictate-overlay".into(),
        &qh,
        (),
    );
    layer_surface.set_size(width, height);
    layer_surface.set_anchor(Anchor::Bottom);
    layer_surface.set_margin(0, 0, MARGIN_BOTTOM, 0);
    layer_surface.set_exclusive_zone(-1);
    layer_surface.set_keyboard_interactivity(KeyboardInteractivity::None);

    globals.configured = false;
    globals.closed = false;
    surface.commit();
    event_queue.roundtrip(globals)?;

    let stride = width * 4;
    let size = (stride * height) as usize;
    let name = CString::new("dictate-overlay-shm")?;
    let raw_fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
    if raw_fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    let shm_file = std::fs::File::from(fd);
    shm_file.set_len(size as u64)?;

    let pool = shm.create_pool(shm_file.as_fd(), size as i32, &qh, ());
    let buffer = pool.create_buffer(
        0,
        width as i32,
        height as i32,
        stride as i32,
        Format::Argb8888,
        &qh,
        (),
    );

    let _ = conn.flush();
    Ok(ActiveSurface {
        surface,
        layer_surface,
        shm_file,
        _pool: pool,
        buffer,
        width,
        height,
    })
}

fn run_overlay_loop(rx: mpsc::Receiver<OverlayCmd>) -> anyhow::Result<()> {
    let conn = Connection::connect_to_env()?;
    let mut event_queue = conn.new_event_queue::<ShellGlobals>();
    let qh = event_queue.handle();
    let _registry = conn.display().get_registry(&qh, ());

    let mut globals = ShellGlobals {
        compositor: None,
        shm: None,
        layer_shell: None,
        configured: false,
        closed: false,
    };
    event_queue.roundtrip(&mut globals)?;

    if globals.layer_shell.is_none() {
        return Err(anyhow::anyhow!(
            "compositor does not expose zwlr_layer_shell_v1"
        ));
    }
    debug!("layer-shell overlay ready");

    let mut active: Option<ActiveSurface> = None;
    let mut current_state: Option<OverlayState> = None;
    let mut last_render = Instant::now();

    loop {
        let mut dirty = false;

        let timeout = if active.is_some() {
            Duration::from_millis(50)
        } else {
            Duration::from_millis(200)
        };

        match rx.recv_timeout(timeout) {
            Ok(OverlayCmd::Show(st)) => {
                let (w, h) = surface_dims(&st);
                let needs_new = active
                    .as_ref()
                    .is_none_or(|s| s.width != w || s.height != h);
                current_state = Some(st);
                if needs_new {
                    active = None;
                    match create_active_surface(&conn, &mut event_queue, &mut globals, w, h) {
                        Ok(s) => active = Some(s),
                        Err(e) => warn!(error = %e, "failed to create overlay layer surface"),
                    }
                }
                dirty = true;
            }
            Ok(OverlayCmd::Update(st)) => {
                let (w, h) = surface_dims(&st);
                let size_changed = active
                    .as_ref()
                    .is_some_and(|s| s.width != w || s.height != h);
                current_state = Some(st);
                if size_changed {
                    drop(active.take());
                    active =
                        create_active_surface(&conn, &mut event_queue, &mut globals, w, h).ok();
                }
                dirty = true;
            }
            Ok(OverlayCmd::Hide) => {
                active = None;
                current_state = None;
                let _ = conn.flush();
            }
            Ok(OverlayCmd::Shutdown) => return Ok(()),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
        }

        // Coalesce bursty updates (e.g. rapid mic level callbacks).
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                OverlayCmd::Show(st) => {
                    let (w, h) = surface_dims(&st);
                    let needs_new = active
                        .as_ref()
                        .is_none_or(|s| s.width != w || s.height != h);
                    current_state = Some(st);
                    if needs_new {
                        drop(active.take());
                        active =
                            create_active_surface(&conn, &mut event_queue, &mut globals, w, h).ok();
                    }
                    dirty = true;
                }
                OverlayCmd::Update(st) => {
                    let (w, h) = surface_dims(&st);
                    let size_changed = active
                        .as_ref()
                        .is_some_and(|s| s.width != w || s.height != h);
                    current_state = Some(st);
                    if size_changed {
                        drop(active.take());
                        active =
                            create_active_surface(&conn, &mut event_queue, &mut globals, w, h).ok();
                    }
                    dirty = true;
                }
                OverlayCmd::Hide => {
                    active = None;
                    current_state = None;
                    dirty = false;
                }
                OverlayCmd::Shutdown => return Ok(()),
            }
        }

        let _ = event_queue.dispatch_pending(&mut globals);
        if globals.closed {
            active = None;
            globals.closed = false;
        }

        if let (Some(surface), Some(state)) = (active.as_mut(), current_state.as_ref()) {
            // Animate spinner and mic-level bars smoothly (~16 fps) while the overlay is visible.
            if dirty || last_render.elapsed() >= Duration::from_millis(60) {
                let res = if state.compact {
                    render_compact_overlay(surface.width, surface.height, state)
                } else {
                    render_overlay(surface.width, surface.height, state)
                };
                if let Ok(pixels) = res {
                    let _ = surface.shm_file.rewind();
                    let _ = surface.shm_file.write_all(&pixels);
                    let _ = surface.shm_file.flush();
                    surface.surface.attach(Some(&surface.buffer), 0, 0);
                    surface.surface.damage_buffer(
                        0,
                        0,
                        surface.width as i32,
                        surface.height as i32,
                    );
                    surface.surface.commit();
                    let _ = conn.flush();
                }
                last_render = Instant::now();
            }
        }

        // Pump any pending Wayland socket events non-blockingly.
        if let Some(guard) = event_queue.prepare_read() {
            let mut pfd = libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
            if rc > 0 {
                let _ = guard.read();
            } else {
                drop(guard);
            }
        }
    }
}

fn render_overlay(width: u32, height: u32, state: &OverlayState) -> anyhow::Result<Vec<u8>> {
    let mut surface =
        cairo::ImageSurface::create(cairo::Format::ARgb32, width as i32, height as i32)?;
    {
        let cr = cairo::Context::new(&surface)?;
        let w = width as f64;
        let h = height as f64;

        // Clear transparent.
        cr.set_operator(cairo::Operator::Clear);
        cr.paint()?;
        cr.set_operator(cairo::Operator::Over);

        // Rounded card background.
        rounded_rect(&cr, 0.5, 0.5, w - 1.0, h - 1.0, CORNER_RADIUS);
        cr.set_source_rgba(BG_R, BG_G, BG_B, 0.96);
        cr.fill_preserve()?;
        cr.set_source_rgba(RULE_R, RULE_G, RULE_B, 1.0);
        cr.set_line_width(1.0);
        cr.stroke()?;

        // Header: rotating spinner, mic-level bars while listening, elapsed timer, status text, and "esc cancels".
        let header_y = 22.0;
        let elapsed_dur = state.started_at.elapsed();
        let mut x = 22.0;
        draw_spinner(&cr, x, header_y, 6.5, elapsed_dur);
        x += 17.0;

        if state.phase == OverlayPhase::Listening {
            draw_level_bars(&cr, x, header_y, state.level, elapsed_dur);
            x += 22.0;
        }

        let mono_font = pango::FontDescription::from_string("monospace 10");
        let elapsed = state.elapsed_text(Instant::now());
        let elapsed_layout = pangocairo::functions::create_layout(&cr);
        elapsed_layout.set_font_description(Some(&mono_font));
        elapsed_layout.set_text(&elapsed);
        let (elapsed_w, elapsed_h) = elapsed_layout.pixel_size();
        cr.set_source_rgba(FG_R, FG_G, FG_B, 1.0);
        cr.move_to(x, header_y - elapsed_h as f64 / 2.0);
        pangocairo::functions::show_layout(&cr, &elapsed_layout);

        let status_layout = pangocairo::functions::create_layout(&cr);
        status_layout.set_font_description(Some(&mono_font));
        status_layout.set_text(&state.status_text());
        let (_, status_h) = status_layout.pixel_size();
        cr.set_source_rgba(LABEL_R, LABEL_G, LABEL_B, 1.0);
        cr.move_to(
            x + elapsed_w as f64 + 12.0,
            header_y - status_h as f64 / 2.0,
        );
        pangocairo::functions::show_layout(&cr, &status_layout);

        let esc_layout = pangocairo::functions::create_layout(&cr);
        esc_layout.set_font_description(Some(&mono_font));
        esc_layout.set_text("esc cancels");
        let (esc_w, esc_h) = esc_layout.pixel_size();
        cr.move_to(w - 16.0 - esc_w as f64, header_y - esc_h as f64 / 2.0);
        pangocairo::functions::show_layout(&cr, &esc_layout);

        // Transcript body: settled text in fg, volatile text in label color, bottom-anchored.
        let body_top = 42.0;
        let body_h = h - body_top - 14.0;
        let body_w = w - 32.0;

        cr.save()?;
        cr.rectangle(16.0, body_top, body_w, body_h);
        cr.clip();

        let sans_font = pango::FontDescription::from_string("sans 12");
        let layout = pangocairo::functions::create_layout(&cr);
        layout.set_font_description(Some(&sans_font));
        layout.set_width((body_w * pango::SCALE as f64) as i32);
        layout.set_wrap(pango::WrapMode::WordChar);

        let finalized = &state.finalized;
        let volatile = &state.volatile;
        let combined = if !finalized.is_empty() && !volatile.is_empty() {
            format!("{finalized} {volatile}")
        } else {
            format!("{finalized}{volatile}")
        };
        let escaped_final = escape_pango(finalized);
        let escaped_vol = escape_pango(volatile);
        let markup = if !finalized.is_empty() && !volatile.is_empty() {
            format!(
                "<span foreground=\"#DDE5EC\">{escaped_final} </span><span foreground=\"#95A4B2\">{escaped_vol}</span>"
            )
        } else if !volatile.is_empty() {
            format!("<span foreground=\"#95A4B2\">{escaped_vol}</span>")
        } else {
            format!("<span foreground=\"#DDE5EC\">{escaped_final}</span>")
        };

        if combined.is_empty() {
            layout.set_markup("<span foreground=\"#95A4B2\"></span>");
        } else {
            layout.set_markup(&markup);
        }

        let (_, text_h) = layout.pixel_size();
        let y_offset = if text_h as f64 > body_h {
            body_top - (text_h as f64 - body_h)
        } else {
            body_top
        };
        cr.move_to(16.0, y_offset);
        pangocairo::functions::show_layout(&cr, &layout);
        cr.restore()?;
    }

    surface.flush();
    let data = surface.data()?.to_vec();
    Ok(data)
}

fn draw_spinner(cr: &cairo::Context, cx: f64, cy: f64, radius: f64, elapsed: Duration) {
    let angle = elapsed.as_secs_f64() * 5.2;
    let arc_len = std::f64::consts::FRAC_PI_2 * 1.15;

    cr.set_line_width(2.4);
    cr.set_line_cap(cairo::LineCap::Round);

    // Subtle track ring.
    cr.set_source_rgba(RULE_R, RULE_G, RULE_B, 1.0);
    cr.arc(cx, cy, radius, 0.0, std::f64::consts::TAU);
    let _ = cr.stroke();

    // Rotating accent arc.
    cr.set_source_rgba(LIVE_R, LIVE_G, LIVE_B, 1.0);
    cr.arc(cx, cy, radius, angle, angle + arc_len);
    let _ = cr.stroke();
}

fn draw_level_bars(cr: &cairo::Context, x: f64, cy: f64, level: f32, elapsed: Duration) {
    let lvl = level.clamp(0.0, 1.0) as f64;
    let t = elapsed.as_secs_f64();
    let weights = [
        (0.35 + lvl * 0.65) * (0.75 + 0.25 * (t * 7.0).sin().abs()),
        (0.50 + lvl * 0.50) * (0.80 + 0.20 * (t * 9.3 + 1.1).sin().abs()),
        (0.35 + lvl * 0.65) * (0.75 + 0.25 * (t * 6.4 + 2.3).sin().abs()),
    ];
    for (i, w_factor) in weights.iter().enumerate() {
        let bh = (4.0 + w_factor * 12.0).clamp(4.0, 16.0);
        let bx = x + (i as f64) * 5.0;
        let by = cy - bh / 2.0;
        cr.set_source_rgba(LIVE_R, LIVE_G, LIVE_B, 0.72 + 0.28 * w_factor);
        rounded_rect(cr, bx, by, 2.5, bh, 1.25);
        let _ = cr.fill();
    }
}

fn render_compact_overlay(
    width: u32,
    height: u32,
    state: &OverlayState,
) -> anyhow::Result<Vec<u8>> {
    let mut surface =
        cairo::ImageSurface::create(cairo::Format::ARgb32, width as i32, height as i32)?;
    {
        let cr = cairo::Context::new(&surface)?;
        let w = width as f64;
        let h = height as f64;
        let cy = h / 2.0;

        // Clear transparent.
        cr.set_operator(cairo::Operator::Clear);
        cr.paint()?;
        cr.set_operator(cairo::Operator::Over);

        // Pill background.
        let radius = (h - 1.0) / 2.0;
        rounded_rect(&cr, 0.5, 0.5, w - 1.0, h - 1.0, radius);
        cr.set_source_rgba(BG_R, BG_G, BG_B, 0.96);
        cr.fill_preserve()?;
        cr.set_source_rgba(RULE_R, RULE_G, RULE_B, 1.0);
        cr.set_line_width(1.0);
        cr.stroke()?;

        let elapsed_dur = state.started_at.elapsed();
        let mut x = 22.0;

        // Rotating spinner.
        draw_spinner(&cr, x, cy, 7.0, elapsed_dur);
        x += 18.0;

        // Three subtle mic-level bars while listening so the user can see live mic activity.
        if state.phase == OverlayPhase::Listening {
            draw_level_bars(&cr, x, cy, state.level, elapsed_dur);
            x += 22.0;
        }

        // Elapsed timer.
        let mono_font = pango::FontDescription::from_string("monospace 10");
        let elapsed = state.elapsed_text(Instant::now());
        let elapsed_layout = pangocairo::functions::create_layout(&cr);
        elapsed_layout.set_font_description(Some(&mono_font));
        elapsed_layout.set_text(&elapsed);
        let (elapsed_w, elapsed_h) = elapsed_layout.pixel_size();
        cr.set_source_rgba(FG_R, FG_G, FG_B, 1.0);
        cr.move_to(x, cy - elapsed_h as f64 / 2.0);
        pangocairo::functions::show_layout(&cr, &elapsed_layout);
        x += elapsed_w as f64 + 12.0;

        // Status label.
        let status_layout = pangocairo::functions::create_layout(&cr);
        status_layout.set_font_description(Some(&mono_font));
        status_layout.set_text(&state.status_text());
        let (_, status_h) = status_layout.pixel_size();
        cr.set_source_rgba(LABEL_R, LABEL_G, LABEL_B, 1.0);
        cr.move_to(x, cy - status_h as f64 / 2.0);
        pangocairo::functions::show_layout(&cr, &status_layout);

        // Right-aligned "esc cancels" hint while recording.
        if state.phase == OverlayPhase::Listening {
            let esc_font = pango::FontDescription::from_string("monospace 9");
            let esc_layout = pangocairo::functions::create_layout(&cr);
            esc_layout.set_font_description(Some(&esc_font));
            esc_layout.set_text("esc cancels");
            let (esc_w, esc_h) = esc_layout.pixel_size();
            cr.set_source_rgba(LABEL_R, LABEL_G, LABEL_B, 0.78);
            cr.move_to(w - 18.0 - esc_w as f64, cy - esc_h as f64 / 2.0);
            pangocairo::functions::show_layout(&cr, &esc_layout);
        }
    }

    surface.flush();
    let data = surface.data()?.to_vec();
    Ok(data)
}

fn rounded_rect(cr: &cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let deg = std::f64::consts::PI / 180.0;
    cr.new_sub_path();
    cr.arc(x + w - r, y + r, r, -90.0 * deg, 0.0);
    cr.arc(x + w - r, y + h - r, r, 0.0, 90.0 * deg);
    cr.arc(x + r, y + h - r, r, 90.0 * deg, 180.0 * deg);
    cr.arc(x + r, y + r, r, 180.0 * deg, 270.0 * deg);
    cr.close_path();
}

fn escape_pango(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
