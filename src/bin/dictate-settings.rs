use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use adw::prelude::*;
use gtk4 as gtk;
use gtk4::{Align, Justification, Orientation, PolicyType, SelectionMode, WrapMode, gdk, glib};
use libadwaita as adw;

use dictate_linux::asr::models::{final_model_spec, is_model_present, live_model_spec};
use dictate_linux::config::{
    AppPaths, Config, DuckMode, FinalModel, IdleAction, InjectMode, TalkKey,
};
use dictate_linux::controller::{ControllerPhase, StatusSnapshot};
use dictate_linux::history::{HistoryEntry, HistoryStore};
use dictate_linux::ipc::{IpcRequest, IpcResponse, send_request_blocking};
use dictate_linux::vocabulary::STARTER_VOCABULARY;

const APP_ID: &str = "io.github.t0ggl.dictate.Settings";

#[derive(Clone)]
struct AppContext {
    paths: AppPaths,
    config: Rc<RefCell<Config>>,
    history: HistoryStore,
    toast_overlay: adw::ToastOverlay,
}

impl AppContext {
    fn toast(&self, message: &str) {
        let toast = adw::Toast::new(message);
        toast.set_use_markup(false);
        toast.set_timeout(3);
        self.toast_overlay.add_toast(toast);
    }

    fn socket_path(&self) -> PathBuf {
        self.config.borrow().effective_socket_path(&self.paths)
    }
}

/// Runs a blocking IPC request on a background thread and invokes `on_done` on the GTK main loop
/// so slow or busy daemon responses never freeze the UI or trigger compositor "not responding" dialogs.
fn send_ipc_async<F>(socket: PathBuf, req: IpcRequest, on_done: F)
where
    F: FnOnce(anyhow::Result<IpcResponse>) + 'static,
{
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(send_request_blocking(&socket, &req));
    });
    let mut on_done = Some(on_done);
    glib::timeout_add_local(Duration::from_millis(25), move || match rx.try_recv() {
        Ok(res) => {
            if let Some(cb) = on_done.take() {
                cb(res);
            }
            glib::ControlFlow::Break
        }
        Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
        Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
    });
}

fn main() -> glib::ExitCode {
    let app = adw::Application::builder().application_id(APP_ID).build();
    app.connect_activate(build_ui);
    app.run()
}

fn build_ui(app: &adw::Application) {
    let paths = AppPaths::from_env();
    let (loaded_cfg, load_err) = match Config::load_from(&paths.config_file) {
        Ok(cfg) => (cfg, None),
        Err(err) => (Config::default(), Some(err.to_string())),
    };
    let history = HistoryStore::new(paths.data_dir.clone());
    let toast_overlay = adw::ToastOverlay::new();

    let ctx = AppContext {
        paths,
        config: Rc::new(RefCell::new(loaded_cfg)),
        history,
        toast_overlay: toast_overlay.clone(),
    };

    let view_stack = adw::ViewStack::new();
    let settings_page = build_settings_page(&ctx);
    let vocab_page = build_vocab_page(&ctx);
    let history_page = build_history_page(&ctx);
    let status_page = build_status_page(&ctx, &view_stack);

    let p_settings = view_stack.add_titled(&settings_page, Some("settings"), "Settings");
    p_settings.set_icon_name(Some("emblem-system-symbolic"));

    let p_vocab = view_stack.add_titled(&vocab_page, Some("vocab"), "Vocabulary");
    p_vocab.set_icon_name(Some("tools-check-spelling-symbolic"));

    let p_history = view_stack.add_titled(&history_page, Some("history"), "History");
    p_history.set_icon_name(Some("document-open-recent-symbolic"));

    let p_status = view_stack.add_titled(&status_page, Some("status"), "Status");
    p_status.set_icon_name(Some("utilities-system-monitor-symbolic"));

    let switcher = adw::ViewSwitcher::builder()
        .stack(&view_stack)
        .policy(adw::ViewSwitcherPolicy::Wide)
        .build();

    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&switcher));

    let switcher_bar = adw::ViewSwitcherBar::builder().stack(&view_stack).build();

    let toolbar_view = adw::ToolbarView::new();
    toolbar_view.add_top_bar(&header);
    toolbar_view.set_content(Some(&view_stack));
    toolbar_view.add_bottom_bar(&switcher_bar);

    toast_overlay.set_child(Some(&toolbar_view));

    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("Dictate Settings")
        .default_width(720)
        .default_height(640)
        .width_request(480)
        .height_request(460)
        .content(&toast_overlay)
        .build();

    let narrow_bp = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
        adw::BreakpointConditionLengthType::MaxWidth,
        550.0,
        adw::LengthUnit::Sp,
    ));
    narrow_bp.add_setter(&switcher_bar, "reveal", Some(&true.to_value()));
    narrow_bp.add_setter(
        &header,
        "title-widget",
        Some(&Option::<gtk::Widget>::None.to_value()),
    );
    window.add_breakpoint(narrow_bp);

    if let Some(err) = load_err {
        ctx.toast(&format!("Config load failed (using defaults): {err}"));
    }

    window.present();
}

// ---------------------------------------------------------------------------
// Settings Tab
// ---------------------------------------------------------------------------

struct SettingsWidgets {
    talk_key: adw::ComboRow,
    hold_threshold_ms: adw::SpinRow,
    inject_mode: adw::ComboRow,
    restore_clipboard: adw::SwitchRow,
    press_return: adw::SwitchRow,
    final_model: adw::ComboRow,
    remove_fillers: adw::SwitchRow,
    early_words: adw::SwitchRow,
    live_transcription: adw::SwitchRow,
    final_pass: adw::SwitchRow,
    duck_audio: adw::SwitchRow,
    duck_mode: adw::ComboRow,
    duck_level: adw::SpinRow,
    sounds: adw::SwitchRow,
    idle_timeout: adw::SpinRow,
    idle_action: adw::ComboRow,
    audio_retention_days: adw::SpinRow,
    overlay_enabled: adw::SwitchRow,
}

impl SettingsWidgets {
    fn apply_from(&self, cfg: &Config) {
        self.talk_key.set_selected(talk_key_to_idx(cfg.talk_key));
        self.hold_threshold_ms
            .set_value(cfg.hold_threshold_ms as f64);
        self.inject_mode
            .set_selected(inject_mode_to_idx(cfg.inject_mode));
        self.restore_clipboard.set_active(cfg.restore_clipboard);
        self.press_return.set_active(cfg.press_return);
        self.final_model
            .set_selected(final_model_to_idx(cfg.final_model));
        self.remove_fillers.set_active(cfg.remove_fillers);
        self.early_words.set_active(cfg.early_words);
        self.live_transcription.set_active(cfg.live_transcription);
        self.final_pass.set_active(cfg.final_pass);
        self.early_words
            .set_sensitive(cfg.live_transcription && cfg.final_pass);
        self.duck_audio.set_active(cfg.duck_audio);
        self.duck_mode.set_selected(duck_mode_to_idx(cfg.duck_mode));
        self.duck_level.set_value(cfg.duck_level as f64);
        self.sounds.set_active(cfg.sounds);
        self.idle_timeout.set_value(cfg.idle_timeout as f64);
        self.idle_action
            .set_selected(idle_action_to_idx(cfg.idle_action));
        self.audio_retention_days
            .set_value(cfg.audio_retention_days as f64);
        self.overlay_enabled.set_active(cfg.overlay_enabled);
    }

    fn write_into(&self, cfg: &mut Config) {
        cfg.talk_key = idx_to_talk_key(self.talk_key.selected());
        cfg.hold_threshold_ms = self.hold_threshold_ms.value().round() as u64;
        cfg.inject_mode = idx_to_inject_mode(self.inject_mode.selected());
        cfg.restore_clipboard = self.restore_clipboard.is_active();
        cfg.press_return = self.press_return.is_active();
        cfg.final_model = idx_to_final_model(self.final_model.selected());
        cfg.remove_fillers = self.remove_fillers.is_active();
        cfg.early_words = self.early_words.is_active();
        cfg.live_transcription = self.live_transcription.is_active();
        cfg.final_pass = self.final_pass.is_active();
        cfg.duck_audio = self.duck_audio.is_active();
        cfg.duck_mode = idx_to_duck_mode(self.duck_mode.selected());
        cfg.duck_level = self.duck_level.value().round().clamp(0.0, 100.0) as u8;
        cfg.sounds = self.sounds.is_active();
        cfg.idle_timeout = self.idle_timeout.value().round().max(0.0) as u64;
        cfg.idle_action = idx_to_idle_action(self.idle_action.selected());
        cfg.audio_retention_days = self.audio_retention_days.value().round().max(-1.0) as i32;
        cfg.overlay_enabled = self.overlay_enabled.is_active();
    }
}

fn combo_row(title: &str, subtitle: &str, options: &[&str]) -> adw::ComboRow {
    let model = gtk::StringList::new(options);
    adw::ComboRow::builder()
        .title(title)
        .subtitle(subtitle)
        .model(&model)
        .build()
}

fn spin_row(
    title: &str,
    subtitle: &str,
    min: f64,
    max: f64,
    step: f64,
    value: f64,
) -> adw::SpinRow {
    let adj = gtk::Adjustment::new(value, min, max, step, step * 5.0, 0.0);
    adw::SpinRow::builder()
        .title(title)
        .subtitle(subtitle)
        .adjustment(&adj)
        .digits(0)
        .build()
}

fn build_settings_page(ctx: &AppContext) -> gtk::Widget {
    let page = adw::PreferencesPage::new();

    // Group: Hotkey & Injection
    let input_group = adw::PreferencesGroup::builder()
        .title("Hotkey & Injection")
        .description("Configure push-to-talk key and how transcripts are inserted.")
        .build();

    let talk_key = combo_row(
        "Talk Key",
        "Modifier key monitored via evdev",
        &["Right Alt", "Right Ctrl", "Right Shift", "Right Super"],
    );
    let hold_threshold_ms = spin_row(
        "Hold Threshold (ms)",
        "Shorter taps lock hands-free recording; longer holds release to finish",
        50.0,
        2000.0,
        25.0,
        350.0,
    );
    let inject_mode = combo_row(
        "Injection Mode",
        "How finalized text reaches the focused app",
        &[
            "Auto (IME, then paste)",
            "IME only",
            "Clipboard only",
            "Paste only",
        ],
    );
    let restore_clipboard = adw::SwitchRow::builder()
        .title("Restore Clipboard")
        .subtitle("Restore previous clipboard contents after fallback paste")
        .build();
    let press_return = adw::SwitchRow::builder()
        .title("Press Return After Insert")
        .subtitle("Send Enter automatically after inserting text")
        .build();

    input_group.add(&talk_key);
    input_group.add(&hold_threshold_ms);
    input_group.add(&inject_mode);
    input_group.add(&restore_clipboard);
    input_group.add(&press_return);
    page.add(&input_group);

    // Group: Speech & Overlay
    let asr_group = adw::PreferencesGroup::builder()
        .title("Speech & Overlay")
        .description("Overlay, transcription modes, model selection, and text cleanup.")
        .build();

    let overlay_enabled = adw::SwitchRow::builder()
        .title("Overlay")
        .subtitle(
            "Show floating indicator while recording (compact spinner pill if Live Preview is off)",
        )
        .build();
    let live_transcription = adw::SwitchRow::builder()
        .title("Live Preview")
        .subtitle("Stream partial text as you speak with the fast streaming model")
        .build();
    let final_pass = adw::SwitchRow::builder()
        .title("Accurate Transcription")
        .subtitle("Re-transcribe the full recording with the higher-accuracy model on stop")
        .build();
    let early_words = adw::SwitchRow::builder()
        .title("Early Preview Words")
        .subtitle(
            "Use the accurate model for the first ~2.5 s while streaming (requires both above)",
        )
        .build();
    let final_model = combo_row(
        "Accurate Model",
        "Model used for Accurate Transcription",
        &[
            "Cohere Transcribe Nano (14 languages)",
            "Parakeet v3 (25 languages)",
            "Parakeet v2 (English)",
        ],
    );
    let remove_fillers = adw::SwitchRow::builder()
        .title("Remove Filler Words")
        .subtitle("Strip um, uh, er, ah, and mend punctuation")
        .build();

    asr_group.add(&overlay_enabled);
    asr_group.add(&live_transcription);
    asr_group.add(&final_pass);
    asr_group.add(&early_words);
    asr_group.add(&final_model);
    asr_group.add(&remove_fillers);
    page.add(&asr_group);

    // Group: Audio & Feedback
    let audio_group = adw::PreferencesGroup::builder()
        .title("Audio & Feedback")
        .description("Sound cues and playback ducking while recording.")
        .build();

    let duck_audio = adw::SwitchRow::builder()
        .title("Duck Audio While Recording")
        .subtitle("Lower playback volume while speaking and restore afterward")
        .build();
    let duck_mode = combo_row(
        "Duck Mode",
        "Streams avoids desktop volume OSD popups",
        &["Streams (per-app)", "Sink (master volume)"],
    );
    let duck_level = spin_row(
        "Duck Level (%)",
        "Volume percentage while ducked (0–100)",
        0.0,
        100.0,
        5.0,
        20.0,
    );
    let sounds = adw::SwitchRow::builder()
        .title("Sound Cues")
        .subtitle("Play subtle PipeWire tones on start, stop, and cancel")
        .build();

    audio_group.add(&duck_audio);
    audio_group.add(&duck_mode);
    audio_group.add(&duck_level);
    audio_group.add(&sounds);
    page.add(&audio_group);

    // Group: Lifecycle & History
    let lifecycle_group = adw::PreferencesGroup::builder()
        .title("Lifecycle & History")
        .description("Daemon idle behavior, overlay, and audio retention.")
        .build();

    let idle_timeout = spin_row(
        "Idle Timeout (seconds)",
        "0 keeps models loaded indefinitely",
        0.0,
        86_400.0,
        30.0,
        600.0,
    );
    let idle_action = combo_row(
        "Idle Action",
        "What to do when idle_timeout elapses",
        &["Unload models", "Exit daemon"],
    );
    let audio_retention_days = spin_row(
        "Audio Retention (days)",
        "-1 keeps forever, 0 disables saving WAV recordings",
        -1.0,
        3650.0,
        1.0,
        7.0,
    );
    lifecycle_group.add(&idle_timeout);
    lifecycle_group.add(&idle_action);
    lifecycle_group.add(&audio_retention_days);
    page.add(&lifecycle_group);

    let root = gtk::Box::builder()
        .orientation(Orientation::Vertical)
        .build();
    page.set_vexpand(true);
    root.append(&page);

    let sep = gtk::Separator::new(Orientation::Horizontal);
    root.append(&sep);

    let buttons_box = gtk::Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(10)
        .halign(Align::End)
        .margin_top(10)
        .margin_bottom(10)
        .margin_start(16)
        .margin_end(16)
        .build();

    let reset_btn = gtk::Button::with_label("Defaults");
    let save_btn = gtk::Button::with_label("Save & Apply");
    save_btn.add_css_class("suggested-action");

    buttons_box.append(&reset_btn);
    buttons_box.append(&save_btn);
    root.append(&buttons_box);

    let widgets = Rc::new(SettingsWidgets {
        talk_key,
        hold_threshold_ms,
        inject_mode,
        restore_clipboard,
        press_return,
        final_model,
        remove_fillers,
        early_words,
        live_transcription,
        final_pass,
        duck_audio,
        duck_mode,
        duck_level,
        sounds,
        idle_timeout,
        idle_action,
        audio_retention_days,
        overlay_enabled,
    });

    widgets.apply_from(&ctx.config.borrow());

    // Enforce that at least one of Live Preview or Accurate Transcription stays enabled,
    // and keep Early Preview Words sensitive only when both are enabled.
    let guarding = Rc::new(Cell::new(false));
    {
        let live_row = widgets.live_transcription.clone();
        let widgets = widgets.clone();
        let ctx = ctx.clone();
        let guarding = guarding.clone();
        live_row.connect_active_notify(move |row| {
            if guarding.get() {
                return;
            }
            if !row.is_active() && !widgets.final_pass.is_active() {
                guarding.set(true);
                row.set_active(true);
                guarding.set(false);
                ctx.toast("At least one of Live Preview or Accurate Transcription must stay on");
                return;
            }
            widgets
                .early_words
                .set_sensitive(row.is_active() && widgets.final_pass.is_active());
        });
    }
    {
        let final_row = widgets.final_pass.clone();
        let widgets = widgets.clone();
        let ctx = ctx.clone();
        let guarding = guarding.clone();
        final_row.connect_active_notify(move |row| {
            if guarding.get() {
                return;
            }
            if !row.is_active() && !widgets.live_transcription.is_active() {
                guarding.set(true);
                row.set_active(true);
                guarding.set(false);
                ctx.toast("At least one of Live Preview or Accurate Transcription must stay on");
                return;
            }
            widgets
                .early_words
                .set_sensitive(widgets.live_transcription.is_active() && row.is_active());
        });
    }

    {
        let widgets = widgets.clone();
        let ctx = ctx.clone();
        reset_btn.connect_clicked(move |_| {
            widgets.apply_from(&Config::default());
            ctx.toast("Loaded default values (not saved yet)");
        });
    }

    {
        let widgets = widgets.clone();
        let ctx = ctx.clone();
        save_btn.connect_clicked(move |_| {
            let mut next = ctx.config.borrow().clone();
            widgets.write_into(&mut next);
            match next.save_to(&ctx.paths.config_file) {
                Ok(()) => {
                    let socket = next.effective_socket_path(&ctx.paths);
                    *ctx.config.borrow_mut() = next;
                    let ctx = ctx.clone();
                    send_ipc_async(socket, IpcRequest::ReloadConfig, move |res| match res {
                        Ok(resp) if resp.ok => {
                            let msg = resp.message.as_deref().unwrap_or("applied settings");
                            ctx.toast(&format!("Saved — {msg}"));
                        }
                        Ok(resp) => {
                            let msg = resp.message.as_deref().unwrap_or("unknown error");
                            ctx.toast(&format!("Saved, but apply failed: {msg}"));
                        }
                        Err(_) => {
                            ctx.toast("Saved config.toml (daemon not running)");
                        }
                    });
                }
                Err(err) => ctx.toast(&format!("Save failed: {err}")),
            }
        });
    }

    root.upcast()
}

fn talk_key_to_idx(k: TalkKey) -> u32 {
    match k {
        TalkKey::RightAlt => 0,
        TalkKey::RightCtrl => 1,
        TalkKey::RightShift => 2,
        TalkKey::RightSuper => 3,
    }
}

fn idx_to_talk_key(idx: u32) -> TalkKey {
    match idx {
        1 => TalkKey::RightCtrl,
        2 => TalkKey::RightShift,
        3 => TalkKey::RightSuper,
        _ => TalkKey::RightAlt,
    }
}

fn inject_mode_to_idx(m: InjectMode) -> u32 {
    match m {
        InjectMode::Auto => 0,
        InjectMode::Ime => 1,
        InjectMode::Clipboard => 2,
        InjectMode::Paste => 3,
    }
}

fn idx_to_inject_mode(idx: u32) -> InjectMode {
    match idx {
        1 => InjectMode::Ime,
        2 => InjectMode::Clipboard,
        3 => InjectMode::Paste,
        _ => InjectMode::Auto,
    }
}

fn final_model_to_idx(m: FinalModel) -> u32 {
    match m {
        FinalModel::CohereTranscribeNano => 0,
        FinalModel::ParakeetV3 => 1,
        FinalModel::ParakeetV2 => 2,
    }
}

fn idx_to_final_model(idx: u32) -> FinalModel {
    match idx {
        1 => FinalModel::ParakeetV3,
        2 => FinalModel::ParakeetV2,
        _ => FinalModel::CohereTranscribeNano,
    }
}

fn duck_mode_to_idx(m: DuckMode) -> u32 {
    match m {
        DuckMode::Streams => 0,
        DuckMode::Sink => 1,
    }
}

fn idx_to_duck_mode(idx: u32) -> DuckMode {
    match idx {
        1 => DuckMode::Sink,
        _ => DuckMode::Streams,
    }
}

fn idle_action_to_idx(a: IdleAction) -> u32 {
    match a {
        IdleAction::Unload => 0,
        IdleAction::Exit => 1,
    }
}

fn idx_to_idle_action(idx: u32) -> IdleAction {
    match idx {
        1 => IdleAction::Exit,
        _ => IdleAction::Unload,
    }
}

// ---------------------------------------------------------------------------
// Vocabulary Tab
// ---------------------------------------------------------------------------

fn build_vocab_page(ctx: &AppContext) -> gtk::Widget {
    let root = gtk::Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(12)
        .margin_top(16)
        .margin_bottom(16)
        .margin_start(16)
        .margin_end(16)
        .build();

    let desc = gtk::Label::builder()
        .label(format!(
            "Editing {}\nFormat: Term: misheard alias, another alias  (lines starting with # are comments)",
            ctx.paths.vocabulary_file.display()
        ))
        .xalign(0.0)
        .wrap(true)
        .build();
    desc.add_css_class("dim-label");
    root.append(&desc);

    let buffer = gtk::TextBuffer::new(None);
    let initial = std::fs::read_to_string(&ctx.paths.vocabulary_file)
        .unwrap_or_else(|_| STARTER_VOCABULARY.to_owned());
    buffer.set_text(&initial);

    let text_view = gtk::TextView::builder()
        .buffer(&buffer)
        .monospace(true)
        .wrap_mode(WrapMode::WordChar)
        .left_margin(10)
        .right_margin(10)
        .top_margin(10)
        .bottom_margin(10)
        .build();

    let frame = gtk::Frame::new(None);
    let scroller = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .hexpand(true)
        .hscrollbar_policy(PolicyType::Automatic)
        .vscrollbar_policy(PolicyType::Automatic)
        .child(&text_view)
        .build();
    frame.set_child(Some(&scroller));
    root.append(&frame);

    let bar = gtk::Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(10)
        .halign(Align::End)
        .build();

    let save_reload_btn = gtk::Button::with_label("Save & Apply");
    save_reload_btn.add_css_class("suggested-action");

    bar.append(&save_reload_btn);
    root.append(&bar);

    let save_vocab = {
        let buffer = buffer.clone();
        let ctx = ctx.clone();
        move || -> Result<(), String> {
            let start = buffer.start_iter();
            let end = buffer.end_iter();
            let text = buffer.text(&start, &end, false).to_string();
            if let Some(parent) = ctx.paths.vocabulary_file.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let tmp = ctx.paths.vocabulary_file.with_extension("txt.tmp");
            std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
            std::fs::rename(&tmp, &ctx.paths.vocabulary_file).map_err(|e| e.to_string())?;
            Ok(())
        }
    };

    {
        let ctx = ctx.clone();
        save_reload_btn.connect_clicked(move |_| {
            if let Err(err) = save_vocab() {
                ctx.toast(&format!("Save failed: {err}"));
                return;
            }
            let socket = ctx.socket_path();
            let ctx = ctx.clone();
            send_ipc_async(socket, IpcRequest::ReloadVocab, move |res| match res {
                Ok(resp) if resp.ok => {
                    let msg = resp
                        .message
                        .unwrap_or_else(|| "vocabulary reloaded".to_owned());
                    ctx.toast(&format!("Saved — {msg}"));
                }
                Ok(resp) => {
                    let msg = resp.message.unwrap_or_else(|| "unknown error".to_owned());
                    ctx.toast(&format!("Saved, but reload failed: {msg}"));
                }
                Err(_) => {
                    ctx.toast("Saved vocabulary.txt (daemon not running)");
                }
            });
        });
    }

    root.upcast()
}

// ---------------------------------------------------------------------------
// History Tab
// ---------------------------------------------------------------------------

fn build_history_page(ctx: &AppContext) -> gtk::Widget {
    let root = gtk::Box::builder()
        .orientation(Orientation::Vertical)
        .spacing(12)
        .margin_top(16)
        .margin_bottom(16)
        .margin_start(16)
        .margin_end(16)
        .build();

    let top_bar = gtk::Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(8)
        .build();

    let search = gtk::SearchEntry::builder()
        .placeholder_text("Filter transcripts…")
        .hexpand(true)
        .build();
    let refresh_btn = gtk::Button::builder()
        .icon_name("view-refresh-symbolic")
        .tooltip_text("Refresh history")
        .build();
    top_bar.append(&search);
    top_bar.append(&refresh_btn);
    root.append(&top_bar);

    let list_box = gtk::ListBox::builder()
        .selection_mode(SelectionMode::None)
        .build();
    list_box.add_css_class("boxed-list");

    let scroller = gtk::ScrolledWindow::builder()
        .vexpand(true)
        .hexpand(true)
        .hscrollbar_policy(PolicyType::Never)
        .child(&list_box)
        .build();

    let empty = adw::StatusPage::builder()
        .icon_name("document-open-recent-symbolic")
        .title("No Transcripts")
        .description("Completed dictations will appear here.")
        .build();

    let content_stack = gtk::Stack::new();
    content_stack.add_named(&scroller, Some("list"));
    content_stack.add_named(&empty, Some("empty"));
    content_stack.set_vexpand(true);
    root.append(&content_stack);

    let entries_cache: Rc<RefCell<Vec<HistoryEntry>>> = Rc::new(RefCell::new(Vec::new()));

    let render_list = {
        let list_box = list_box.clone();
        let content_stack = content_stack.clone();
        let entries_cache = entries_cache.clone();
        let search = search.clone();
        let ctx = ctx.clone();

        Rc::new(move || {
            while let Some(child) = list_box.first_child() {
                list_box.remove(&child);
            }
            let query = search.text().to_string().to_lowercase();
            let filtered: Vec<HistoryEntry> = entries_cache
                .borrow()
                .iter()
                .filter(|e| {
                    query.is_empty()
                        || e.text.to_lowercase().contains(&query)
                        || e.engine.to_lowercase().contains(&query)
                })
                .cloned()
                .collect();

            if filtered.is_empty() {
                content_stack.set_visible_child_name("empty");
                return;
            }
            content_stack.set_visible_child_name("list");

            for entry in filtered {
                let row_box = gtk::Box::builder()
                    .orientation(Orientation::Horizontal)
                    .spacing(12)
                    .margin_top(10)
                    .margin_bottom(10)
                    .margin_start(12)
                    .margin_end(12)
                    .build();

                let text_col = gtk::Box::builder()
                    .orientation(Orientation::Vertical)
                    .spacing(4)
                    .hexpand(true)
                    .build();

                let text_label = gtk::Label::builder()
                    .label(&entry.text)
                    .xalign(0.0)
                    .wrap(true)
                    .wrap_mode(gtk::pango::WrapMode::WordChar)
                    .selectable(true)
                    .justify(Justification::Left)
                    .build();

                let meta = format!(
                    "{}  ·  {:.1}s  ·  {}",
                    entry.at, entry.seconds, entry.engine
                );
                let meta_label = gtk::Label::builder()
                    .label(&meta)
                    .xalign(0.0)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .build();
                meta_label.add_css_class("caption");
                meta_label.add_css_class("dim-label");

                text_col.append(&text_label);
                text_col.append(&meta_label);

                let actions = gtk::Box::builder()
                    .orientation(Orientation::Horizontal)
                    .spacing(6)
                    .valign(Align::Start)
                    .build();

                let copy_btn = gtk::Button::builder()
                    .icon_name("edit-copy-symbolic")
                    .tooltip_text("Copy transcript")
                    .build();
                copy_btn.add_css_class("flat");

                let delete_btn = gtk::Button::builder()
                    .icon_name("user-trash-symbolic")
                    .tooltip_text("Delete entry")
                    .build();
                delete_btn.add_css_class("flat");
                delete_btn.add_css_class("destructive-action");

                {
                    let text = entry.text.clone();
                    let ctx = ctx.clone();
                    copy_btn.connect_clicked(move |_| {
                        if let Some(display) = gdk::Display::default() {
                            display.clipboard().set_text(&text);
                            ctx.toast("Copied transcript to clipboard");
                        } else {
                            ctx.toast("Clipboard unavailable");
                        }
                    });
                }

                {
                    let id = entry.at.clone();
                    let ctx = ctx.clone();
                    let entries_cache = entries_cache.clone();
                    let list_box_inner = list_box.clone();
                    let row_widget_ref: Rc<RefCell<Option<gtk::ListBoxRow>>> =
                        Rc::new(RefCell::new(None));
                    let row_widget_ref_click = row_widget_ref.clone();
                    let content_stack = content_stack.clone();

                    let row = gtk::ListBoxRow::builder()
                        .activatable(false)
                        .child(&row_box)
                        .build();
                    *row_widget_ref.borrow_mut() = Some(row.clone());

                    delete_btn.connect_clicked(move |_| {
                        match ctx.history.remove(std::slice::from_ref(&id)) {
                            Ok(()) => {
                                entries_cache.borrow_mut().retain(|e| e.at != id);
                                if let Some(r) = row_widget_ref_click.borrow().as_ref() {
                                    list_box_inner.remove(r);
                                }
                                if list_box_inner.first_child().is_none() {
                                    content_stack.set_visible_child_name("empty");
                                }
                                ctx.toast("Deleted transcript");
                            }
                            Err(err) => ctx.toast(&format!("Delete failed: {err}")),
                        }
                    });

                    actions.append(&copy_btn);
                    actions.append(&delete_btn);
                    row_box.append(&text_col);
                    row_box.append(&actions);
                    list_box.append(&row);
                    continue;
                }
            }
        })
    };

    let reload_history = {
        let ctx = ctx.clone();
        let entries_cache = entries_cache.clone();
        let render_list = render_list.clone();
        move || {
            match ctx.history.load() {
                Ok(list) => *entries_cache.borrow_mut() = list,
                Err(err) => ctx.toast(&format!("Failed to load history: {err}")),
            }
            render_list();
        }
    };

    reload_history();

    {
        let reload_history = reload_history.clone();
        refresh_btn.connect_clicked(move |_| reload_history());
    }

    {
        let render_list = render_list.clone();
        search.connect_search_changed(move |_| render_list());
    }

    root.upcast()
}

// ---------------------------------------------------------------------------
// Status Tab
// ---------------------------------------------------------------------------

fn build_status_page(ctx: &AppContext, view_stack: &adw::ViewStack) -> gtk::Widget {
    let page = adw::PreferencesPage::new();

    let daemon_group = adw::PreferencesGroup::builder()
        .title("Daemon")
        .description("Live status from the background dictate process.")
        .build();

    let daemon_row = adw::ActionRow::builder()
        .title("Status")
        .subtitle("Checking…")
        .build();

    let phase_row = adw::ActionRow::builder()
        .title("Phase")
        .subtitle("—")
        .build();
    let memory_row = adw::ActionRow::builder()
        .title("Memory Usage")
        .subtitle("—")
        .build();
    let ime_row = adw::ActionRow::builder()
        .title("Wayland IME")
        .subtitle("—")
        .build();
    let vocab_row = adw::ActionRow::builder()
        .title("Loaded Vocabulary Entries")
        .subtitle("—")
        .build();

    daemon_group.add(&daemon_row);
    daemon_group.add(&phase_row);
    daemon_group.add(&memory_row);
    daemon_group.add(&ime_row);
    daemon_group.add(&vocab_row);
    page.add(&daemon_group);

    let models_group = adw::PreferencesGroup::builder()
        .title("Models")
        .description("On-disk presence and daemon runtime load state.")
        .build();
    let live_model_row = adw::ActionRow::builder()
        .title("Live Streaming Model")
        .subtitle("—")
        .build();
    let final_model_row = adw::ActionRow::builder()
        .title("Final Pass Model")
        .subtitle("—")
        .build();
    models_group.add(&live_model_row);
    models_group.add(&final_model_row);
    page.add(&models_group);

    let last_group = adw::PreferencesGroup::builder()
        .title("Last Transcript")
        .build();
    let last_row = adw::ActionRow::builder().title("—").build();
    last_group.add(&last_row);
    page.add(&last_group);

    let root = gtk::Box::builder()
        .orientation(Orientation::Vertical)
        .build();
    page.set_vexpand(true);
    root.append(&page);

    root.append(&gtk::Separator::new(Orientation::Horizontal));

    let btn_box = gtk::Box::builder()
        .orientation(Orientation::Horizontal)
        .spacing(10)
        .halign(Align::End)
        .margin_top(10)
        .margin_bottom(10)
        .margin_start(16)
        .margin_end(16)
        .build();

    let restart_btn = gtk::Button::with_label("Restart Daemon");
    let quit_btn = gtk::Button::with_label("Stop Daemon");
    quit_btn.add_css_class("destructive-action");

    btn_box.append(&quit_btn);
    btn_box.append(&restart_btn);
    root.append(&btn_box);

    let in_flight = Rc::new(Cell::new(false));
    let refresh_status = {
        let ctx = ctx.clone();
        let daemon_row = daemon_row.clone();
        let phase_row = phase_row.clone();
        let memory_row = memory_row.clone();
        let ime_row = ime_row.clone();
        let vocab_row = vocab_row.clone();
        let live_model_row = live_model_row.clone();
        let final_model_row = final_model_row.clone();
        let last_row = last_row.clone();
        let in_flight = in_flight.clone();

        Rc::new(move || {
            if in_flight.replace(true) {
                return;
            }
            let cfg = ctx.config.borrow().clone();
            let models_root = cfg.effective_models_dir(&ctx.paths);
            let live_spec = live_model_spec(cfg.live_model);
            let final_spec = final_model_spec(cfg.final_model);
            let live_on_disk = is_model_present(&models_root, live_spec);
            let final_on_disk = is_model_present(&models_root, final_spec);
            let socket = cfg.effective_socket_path(&ctx.paths);

            let ctx = ctx.clone();
            let daemon_row = daemon_row.clone();
            let phase_row = phase_row.clone();
            let memory_row = memory_row.clone();
            let ime_row = ime_row.clone();
            let vocab_row = vocab_row.clone();
            let live_model_row = live_model_row.clone();
            let final_model_row = final_model_row.clone();
            let last_row = last_row.clone();
            let in_flight = in_flight.clone();

            send_ipc_async(socket, IpcRequest::Status, move |res| {
                in_flight.set(false);
                let disk_label = |present: bool| if present { "downloaded" } else { "missing" };
                match res {
                    Ok(resp) if resp.ok => {
                        if let Some(raw) = resp.status
                            && let Ok(st) = serde_json::from_value::<StatusSnapshot>(raw)
                        {
                            daemon_row.set_subtitle("Running");
                            let phase_name = format_phase(&st.phase);
                            phase_row.set_subtitle(&format!("{phase_name} — {}", st.message));
                            memory_row.set_subtitle(&match st.memory_rss_bytes {
                                Some(bytes) => format_memory_bytes(bytes),
                                None => "Unavailable".to_owned(),
                            });
                            ime_row.set_subtitle(if st.ime_available {
                                "Available (zwp_input_method_manager_v2)"
                            } else {
                                "Unavailable (using clipboard + paste fallback)"
                            });
                            vocab_row.set_subtitle(&st.vocab_entries.to_string());
                            live_model_row.set_subtitle(&format!(
                                "{}  ·  {}  ·  {}",
                                live_spec.id,
                                disk_label(live_on_disk),
                                if st.live_ready { "loaded" } else { "unloaded" }
                            ));
                            final_model_row.set_subtitle(&format!(
                                "{}  ·  {}  ·  {}",
                                st.final_model,
                                disk_label(final_on_disk),
                                if st.final_ready { "loaded" } else { "unloaded" }
                            ));
                            let last_text = if st.last_transcript.is_empty() {
                                "(none yet)"
                            } else {
                                st.last_transcript.as_str()
                            };
                            last_row.set_title(last_text);
                            return;
                        }
                        daemon_row.set_subtitle("Running (unexpected status payload)");
                    }
                    _ => {
                        daemon_row.set_subtitle("Not running");
                        phase_row.set_subtitle("Idle");
                        memory_row.set_subtitle("—");
                        ime_row.set_subtitle("Unknown (daemon not running)");
                        vocab_row.set_subtitle("—");
                        live_model_row.set_subtitle(&format!(
                            "{}  ·  {}  ·  daemon stopped",
                            live_spec.id,
                            disk_label(live_on_disk)
                        ));
                        final_model_row.set_subtitle(&format!(
                            "{}  ·  {}  ·  daemon stopped",
                            final_spec.id,
                            disk_label(final_on_disk)
                        ));
                        let latest = ctx.history.latest_text().unwrap_or_default();
                        last_row.set_title(if latest.is_empty() {
                            "(none yet)"
                        } else {
                            &latest
                        });
                    }
                }
            });
        })
    };

    refresh_status();

    {
        let refresh_status = refresh_status.clone();
        view_stack.connect_visible_child_name_notify(move |stack| {
            if stack.visible_child_name().as_deref() == Some("status") {
                refresh_status();
            }
        });
    }

    {
        let refresh_status = refresh_status.clone();
        let view_stack = view_stack.clone();
        glib::timeout_add_local(Duration::from_millis(100), move || {
            if view_stack.visible_child_name().as_deref() == Some("status") {
                refresh_status();
            }
            glib::ControlFlow::Continue
        });
    }

    let send_action =
        |ctx: AppContext, refresh: Rc<dyn Fn()>, req: IpcRequest, ok_fallback: &'static str| {
            let socket = ctx.socket_path();
            send_ipc_async(socket, req, move |res| {
                match res {
                    Ok(resp) if resp.ok => {
                        ctx.toast(resp.message.as_deref().unwrap_or(ok_fallback));
                    }
                    Ok(resp) => {
                        ctx.toast(resp.message.as_deref().unwrap_or("Command failed"));
                    }
                    Err(_) => {
                        ctx.toast("Daemon is not running");
                    }
                }
                refresh();
            });
        };

    {
        let ctx = ctx.clone();
        let refresh_status = refresh_status.clone();
        restart_btn.connect_clicked(move |_| {
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let res = std::process::Command::new("systemctl")
                    .args(["--user", "restart", "dictate.service"])
                    .status();
                let _ = tx.send(res);
            });
            let ctx = ctx.clone();
            let refresh_status = refresh_status.clone();
            glib::timeout_add_local(Duration::from_millis(50), move || match rx.try_recv() {
                Ok(Ok(status)) if status.success() => {
                    ctx.toast("Daemon restarted");
                    refresh_status();
                    glib::ControlFlow::Break
                }
                Ok(Ok(status)) => {
                    ctx.toast(&format!("Restart failed (exit {status})"));
                    refresh_status();
                    glib::ControlFlow::Break
                }
                Ok(Err(err)) => {
                    ctx.toast(&format!("Restart failed: {err}"));
                    refresh_status();
                    glib::ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
            });
        });
    }

    {
        let ctx = ctx.clone();
        let refresh_status = refresh_status.clone();
        quit_btn.connect_clicked(move |_| {
            send_action(
                ctx.clone(),
                refresh_status.clone(),
                IpcRequest::Quit,
                "Daemon stopping",
            );
        });
    }

    root.upcast()
}

fn format_memory_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.0} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn format_phase(phase: &ControllerPhase) -> &'static str {
    match phase {
        ControllerPhase::Starting => "Starting",
        ControllerPhase::Loading => "Loading models",
        ControllerPhase::Ready => "Ready",
        ControllerPhase::Unloaded => "Unloaded",
        ControllerPhase::Recording => "Recording",
        ControllerPhase::Finishing => "Finishing",
        ControllerPhase::Failed => "Failed",
    }
}
