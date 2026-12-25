use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tracing::{error, info, warn};

use crate::asr::{FinalAsrEngine, LiveAsrEngine, TranscriptCallback};
use crate::audio::{AudioCapture, AudioDucker, LevelCallback, SoundPlayer};
use crate::config::{Config, SAMPLE_RATE};
use crate::history::{HistoryEntry, HistoryStore};
use crate::hotkey::{HotkeyBackend, HotkeyEvent};
use crate::inject::Injector;
use crate::overlay::{Overlay, OverlayPhase, OverlayState};
use crate::text_cleanup::remove_fillers;
use crate::vocabulary::Vocabulary;

/// Public phase reported by `dictate status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ControllerPhase {
    Starting,
    Loading,
    Ready,
    Unloaded,
    Recording,
    Finishing,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusSnapshot {
    pub phase: ControllerPhase,
    pub message: String,
    pub locked: bool,
    pub live_ready: bool,
    pub final_ready: bool,
    pub final_model: String,
    #[serde(default)]
    pub ime_available: bool,
    #[serde(default)]
    pub memory_rss_bytes: Option<u64>,
    pub last_transcript: String,
    pub vocab_entries: usize,
}

/// Parses `VmRSS:` (in kB) from Linux `/proc/<pid>/status` contents into bytes.
pub fn parse_vm_rss_bytes(proc_status: &str) -> Option<u64> {
    proc_status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|kb| kb.parse::<u64>().ok())
        .map(|kb| kb.saturating_mul(1024))
}

fn read_process_rss_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    parse_vm_rss_bytes(&status)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecState {
    Idle,
    Recording { locked: bool },
    Finishing,
}

struct InnerState {
    rec: RecState,
    phase: ControllerPhase,
    phase_message: String,
    this_press_started: bool,
    recording_id: u64,
    last_transcript: String,
    last_activity: Instant,
    overlay_state: OverlayState,
    hands_free_timer: Option<JoinHandle<()>>,
    hands_free_limit_override: Option<Duration>,
    load_task: Option<JoinHandle<()>>,
    loading_models: bool,
    unloading_models: bool,
}

/// Dependencies injected into `DictateController` (real backends in daemon, fakes in tests).
pub struct ControllerDeps {
    pub config: Config,
    pub live: Arc<dyn LiveAsrEngine>,
    pub final_asr: Arc<dyn FinalAsrEngine>,
    pub audio: Arc<dyn AudioCapture>,
    pub ducker: AudioDucker,
    pub sounds: Arc<dyn SoundPlayer>,
    pub overlay: Arc<dyn Overlay>,
    pub injector: Arc<dyn Injector>,
    pub history: HistoryStore,
    pub vocab: Arc<RwLock<Vocabulary>>,
    pub vocab_path: Option<std::path::PathBuf>,
    pub hotkey: Option<Arc<dyn HotkeyBackend>>,
    /// Optional hook to reload models on demand after idle unload.
    pub on_ensure_loaded: Option<Arc<dyn Fn() -> futures_like::BoxFuture + Send + Sync>>,
}

pub mod futures_like {
    use std::future::Future;
    use std::pin::Pin;
    pub type BoxFuture = Pin<Box<dyn Future<Output = ()> + Send>>;
}

/// Core dictation state machine decoupled from Linux/Wayland/ONNX specifics.
#[derive(Clone)]
pub struct DictateController {
    inner: Arc<Mutex<InnerState>>,
    config: Arc<RwLock<Config>>,
    live: Arc<dyn LiveAsrEngine>,
    final_asr: Arc<dyn FinalAsrEngine>,
    audio: Arc<dyn AudioCapture>,
    ducker: AudioDucker,
    sounds: Arc<dyn SoundPlayer>,
    overlay: Arc<dyn Overlay>,
    injector: Arc<dyn Injector>,
    history: HistoryStore,
    vocab: Arc<RwLock<Vocabulary>>,
    vocab_path: Option<std::path::PathBuf>,
    config_path: Arc<RwLock<Option<std::path::PathBuf>>>,
    early_words_flag: Arc<RwLock<Option<Arc<std::sync::atomic::AtomicBool>>>>,
    hotkey: Arc<RwLock<Option<Arc<dyn HotkeyBackend>>>>,
    ensure_loaded: Option<Arc<dyn Fn() -> futures_like::BoxFuture + Send + Sync>>,
    /// Serializes on-demand model loading and idle unloading so models cannot be unloaded mid-load
    /// or while transitioning into a recording.
    model_lock: Arc<Mutex<()>>,
}

impl DictateController {
    pub fn new(deps: ControllerDeps) -> Self {
        let last_transcript = deps.history.latest_text().unwrap_or_default();
        let initial_talk_key = deps.config.talk_key.short_label().to_owned();
        let initial_state = InnerState {
            rec: RecState::Idle,
            phase: ControllerPhase::Ready,
            phase_message: format!("Ready · hold {} to talk", initial_talk_key),
            this_press_started: false,
            recording_id: 0,
            last_transcript,
            last_activity: Instant::now(),
            overlay_state: OverlayState {
                talk_key: initial_talk_key,
                ..OverlayState::default()
            },
            hands_free_timer: None,
            hands_free_limit_override: None,
            load_task: None,
            loading_models: false,
            unloading_models: false,
        };

        Self {
            inner: Arc::new(Mutex::new(initial_state)),
            config: Arc::new(RwLock::new(deps.config)),
            live: deps.live,
            final_asr: deps.final_asr,
            audio: deps.audio,
            ducker: deps.ducker,
            sounds: deps.sounds,
            overlay: deps.overlay,
            injector: deps.injector,
            history: deps.history,
            vocab: deps.vocab,
            vocab_path: deps.vocab_path,
            config_path: Arc::new(RwLock::new(None)),
            early_words_flag: Arc::new(RwLock::new(None)),
            hotkey: Arc::new(RwLock::new(deps.hotkey)),
            ensure_loaded: deps.on_ensure_loaded,
            model_lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn set_config_path(&self, path: Option<std::path::PathBuf>) {
        *self.config_path.write().unwrap() = path;
    }

    pub fn set_early_words_flag(&self, flag: Arc<std::sync::atomic::AtomicBool>) {
        *self.early_words_flag.write().unwrap() = Some(flag);
    }

    pub fn config_snapshot(&self) -> Config {
        self.config.read().unwrap().clone()
    }

    pub fn set_hotkey_backend(&self, hotkey: Option<Arc<dyn HotkeyBackend>>) {
        *self.hotkey.write().unwrap() = hotkey;
    }

    /// Overrides the configured hands-free timeout duration.
    pub async fn set_hands_free_limit(&self, limit: Duration) {
        self.inner.lock().await.hands_free_limit_override = Some(limit);
    }

    pub async fn set_phase(&self, phase: ControllerPhase, message: impl Into<String>) {
        let mut st = self.inner.lock().await;
        st.phase = phase;
        st.phase_message = message.into();
    }

    pub async fn status(&self) -> StatusSnapshot {
        let (phase, message, locked, last_transcript) = {
            let st = self.inner.lock().await;
            let locked = matches!(st.rec, RecState::Recording { locked: true });
            (
                st.phase.clone(),
                st.phase_message.clone(),
                locked,
                st.last_transcript.clone(),
            )
        };
        let vocab_entries = self.vocab.read().unwrap().entries.len();
        StatusSnapshot {
            phase,
            message,
            locked,
            live_ready: self.live.is_ready().await,
            final_ready: self.final_asr.is_ready().await,
            final_model: self.final_asr.engine_id().to_owned(),
            ime_available: self.injector.ime_available(),
            memory_rss_bytes: read_process_rss_bytes(),
            last_transcript,
            vocab_entries,
        }
    }

    pub async fn last_activity(&self) -> Instant {
        self.inner.lock().await.last_activity
    }

    pub async fn is_idle(&self) -> bool {
        let st = self.inner.lock().await;
        let load_in_flight = st.load_task.as_ref().is_some_and(|h| !h.is_finished());
        matches!(st.rec, RecState::Idle)
            && !st.loading_models
            && !st.unloading_models
            && !load_in_flight
            && !matches!(
                st.phase,
                ControllerPhase::Starting | ControllerPhase::Loading
            )
    }

    pub async fn touch_activity(&self) {
        self.inner.lock().await.last_activity = Instant::now();
    }

    /// Handles a decoded hotkey gesture event (hold-to-talk, tap-to-lock, interrupt, Esc, Ctrl+Alt+V).
    pub async fn handle_hotkey(&self, event: HotkeyEvent) {
        let hold_threshold = Duration::from_millis(self.config.read().unwrap().hold_threshold_ms);
        enum Action {
            None,
            Start,
            Finish,
            LockHandsFree,
            Cancel { quietly: bool },
            PasteLast,
        }

        let action = {
            let mut st = self.inner.lock().await;
            match (event, st.rec) {
                (HotkeyEvent::Pressed, RecState::Idle) => {
                    st.this_press_started = true;
                    Action::Start
                }
                (HotkeyEvent::Pressed, RecState::Recording { locked: true }) => {
                    st.this_press_started = false;
                    Action::Finish
                }
                (HotkeyEvent::Released { held_for }, RecState::Recording { locked: false })
                    if st.this_press_started =>
                {
                    if held_for < hold_threshold {
                        Action::LockHandsFree
                    } else {
                        Action::Finish
                    }
                }
                (HotkeyEvent::Interrupted, RecState::Recording { locked: false })
                    if st.this_press_started =>
                {
                    Action::Cancel { quietly: true }
                }
                (HotkeyEvent::Escape, RecState::Recording { .. }) => {
                    Action::Cancel { quietly: false }
                }
                (HotkeyEvent::PasteLast, RecState::Idle) => Action::PasteLast,
                _ => Action::None,
            }
        };

        match action {
            Action::None => {}
            Action::Start => {
                let _ = self.start_recording(false).await;
            }
            Action::Finish => {
                let _ = self.stop_recording().await;
            }
            Action::LockHandsFree => self.lock_hands_free().await,
            Action::Cancel { quietly } => self.cancel_recording(quietly).await,
            Action::PasteLast => {
                let _ = self.paste_last().await;
            }
        }
    }

    /// CLI/IPC `start` command: starts a hands-free recording if idle.
    pub async fn start_command(&self) -> Result<(), String> {
        self.start_recording(true).await
    }

    /// CLI/IPC `toggle` command: starts hands-free if idle, finishes if recording.
    pub async fn toggle_command(&self) -> Result<String, String> {
        let rec = self.inner.lock().await.rec;
        match rec {
            RecState::Idle => {
                self.start_recording(true).await?;
                Ok("recording".into())
            }
            RecState::Recording { .. } => {
                let text = self.stop_recording().await;
                Ok(text.unwrap_or_default())
            }
            RecState::Finishing => Err("still finishing previous recording".into()),
        }
    }

    /// Starts recording (locked = hands-free).
    pub async fn start_recording(&self, locked: bool) -> Result<(), String> {
        let _model_guard = self.model_lock.lock().await;

        let cfg = self.config.read().unwrap().clone();
        let (rec_id, needs_load) = {
            let mut st = self.inner.lock().await;
            if st.rec != RecState::Idle {
                return Err("already recording".into());
            }
            let load_in_flight =
                st.loading_models || st.load_task.as_ref().is_some_and(|h| !h.is_finished());
            let needs_load = self.ensure_loaded.is_some()
                && matches!(st.phase, ControllerPhase::Unloaded)
                && !load_in_flight;
            if needs_load {
                st.loading_models = true;
            }
            st.rec = RecState::Recording { locked };
            st.recording_id += 1;
            st.phase = ControllerPhase::Recording;
            st.phase_message = "Listening…".into();
            st.last_activity = Instant::now();
            st.overlay_state = OverlayState {
                phase: OverlayPhase::Listening,
                locked,
                compact: !cfg.live_transcription,
                finalized: String::new(),
                volatile: String::new(),
                level: 0.0,
                started_at: Instant::now(),
                talk_key: cfg.talk_key.short_label().to_owned(),
            };
            (st.recording_id, needs_load)
        };

        if needs_load && let Some(loader) = self.ensure_loaded.clone() {
            let ctrl = self.clone();
            let handle = tokio::spawn(async move {
                loader().await;
                ctrl.on_load_complete().await;
            });
            self.inner.lock().await.load_task = Some(handle);
        }

        if let Some(hk) = self.hotkey.read().unwrap().as_ref() {
            hk.set_recording(true);
        }

        let use_live = cfg.use_live_model();
        if use_live {
            // Wire live transcript updates into overlay.
            let inner_for_live = self.inner.clone();
            let overlay_for_live = self.overlay.clone();
            let live_cb: TranscriptCallback = Arc::new(move |finalized, volatile| {
                if let Ok(mut st) = inner_for_live.try_lock()
                    && matches!(st.rec, RecState::Recording { .. })
                    && st.recording_id == rec_id
                {
                    st.overlay_state.finalized = finalized;
                    st.overlay_state.volatile = volatile;
                    overlay_for_live.update(st.overlay_state.clone());
                }
            });
            self.live.begin(live_cb).await;
        }

        let live_for_audio = self.live.clone();
        let on_chunk = Arc::new(move |chunk: &[f32]| {
            if use_live {
                live_for_audio.feed(chunk);
            }
        });

        let inner_for_level = self.inner.clone();
        let overlay_for_level = self.overlay.clone();
        let overlay_enabled = cfg.overlay_enabled;
        let on_level: LevelCallback = Arc::new(move |level| {
            if let Ok(mut st) = inner_for_level.try_lock()
                && matches!(st.rec, RecState::Recording { .. })
                && st.recording_id == rec_id
            {
                st.overlay_state.level = level;
                if overlay_enabled {
                    overlay_for_level.update(st.overlay_state.clone());
                }
            }
        });

        if let Err(err) = self.audio.start(on_chunk, on_level).await {
            let msg = err.to_string();
            warn!(error = %msg, "mic capture failed to start");
            self.cancel_recording(false).await;
            self.set_phase(ControllerPhase::Failed, msg.clone()).await;
            return Err(msg);
        }

        if cfg.overlay_enabled {
            let st = self.inner.lock().await;
            if st.recording_id == rec_id && matches!(st.rec, RecState::Recording { .. }) {
                self.overlay.show(st.overlay_state.clone());
            }
        }

        if cfg.sounds {
            self.sounds.play_start();
        }
        if cfg.duck_audio {
            self.ducker.duck(cfg.duck_level as f32 / 100.0).await;
        }
        if locked {
            let limit = self
                .inner
                .lock()
                .await
                .hands_free_limit_override
                .unwrap_or_else(|| Duration::from_secs(cfg.hands_free_limit_minutes * 60));
            self.spawn_hands_free_timer(rec_id, limit).await;
        }

        Ok(())
    }

    async fn on_load_complete(&self) {
        let ready = self.live.is_ready().await || self.final_asr.is_ready().await;
        let talk_key = self
            .config
            .read()
            .unwrap()
            .talk_key
            .short_label()
            .to_owned();
        let mut st = self.inner.lock().await;
        st.loading_models = false;
        if ready && st.rec == RecState::Idle && matches!(st.phase, ControllerPhase::Unloaded) {
            st.phase = ControllerPhase::Ready;
            st.phase_message = format!("Ready · hold {} to talk", talk_key);
        }
    }

    async fn lock_hands_free(&self) {
        let cfg = self.config.read().unwrap().clone();
        let (rec_id, limit) = {
            let mut st = self.inner.lock().await;
            if !matches!(st.rec, RecState::Recording { locked: false }) {
                return;
            }
            st.rec = RecState::Recording { locked: true };
            st.overlay_state.locked = true;
            if cfg.overlay_enabled {
                self.overlay.update(st.overlay_state.clone());
            }
            let limit = st
                .hands_free_limit_override
                .unwrap_or_else(|| Duration::from_secs(cfg.hands_free_limit_minutes * 60));
            (st.recording_id, limit)
        };
        self.spawn_hands_free_timer(rec_id, limit).await;
    }

    async fn spawn_hands_free_timer(&self, rec_id: u64, limit: Duration) {
        let ctrl = self.clone();
        let handle = tokio::spawn(async move {
            tokio::time::sleep(limit).await;
            let should_finish = {
                let st = ctrl.inner.lock().await;
                st.recording_id == rec_id && matches!(st.rec, RecState::Recording { .. })
            };
            if should_finish {
                info!("hands-free recording limit reached; auto-finishing");
                let _ = ctrl.stop_recording().await;
            }
        });
        let mut st = self.inner.lock().await;
        if let Some(old) = st.hands_free_timer.replace(handle) {
            old.abort();
        }
    }

    /// Stops recording, runs final pass (falling back to live text on failure), cleans text,
    /// inserts into focused app, and saves history/WAV.
    pub async fn stop_recording(&self) -> Option<String> {
        let (timer, load_task) = {
            let mut st = self.inner.lock().await;
            if !matches!(st.rec, RecState::Recording { .. }) {
                return None;
            }
            st.rec = RecState::Finishing;
            st.phase = ControllerPhase::Finishing;
            st.phase_message = "Polishing…".into();
            st.last_activity = Instant::now();
            st.overlay_state.phase = OverlayPhase::Polishing;
            if self.config.read().unwrap().overlay_enabled {
                self.overlay.update(st.overlay_state.clone());
            }
            (st.hands_free_timer.take(), st.load_task.take())
        };
        if let Some(t) = timer {
            t.abort();
        }

        let cfg = self.config.read().unwrap().clone();
        self.ducker.restore(false).await;
        if cfg.sounds {
            self.sounds.play_stop();
        }

        let samples = self.audio.stop().await;
        if let Some(load_task) = load_task {
            let _ = load_task.await;
        }
        let live_text = if cfg.use_live_model() {
            self.live.finish().await
        } else {
            String::new()
        };

        let vocab = self.vocab.read().unwrap().clone();
        let mut text = vocab.apply_aliases(&live_text);
        let mut engine = cfg.live_model.id().to_owned();

        if cfg.final_pass && self.final_asr.is_ready().await && !samples.is_empty() {
            match self.final_asr.transcribe(&samples).await {
                Ok(final_text) if !final_text.trim().is_empty() => {
                    text = vocab.apply_aliases(final_text.trim());
                    engine = self.final_asr.engine_id().to_owned();
                }
                Ok(_) => {
                    // Empty final result — keep live text if any.
                }
                Err(err) => {
                    warn!(error = %err, "final pass failed; falling back to live transcript");
                }
            }
        }

        if cfg.remove_fillers {
            text = remove_fillers(&text);
        }
        let text = text.trim().to_owned();

        self.reset_to_idle().await;

        if text.is_empty() {
            return None;
        }

        {
            let mut st = self.inner.lock().await;
            st.last_transcript = text.clone();
            st.last_activity = Instant::now();
        }

        if let Err(err) = self
            .injector
            .inject(
                &text,
                cfg.inject_mode,
                cfg.press_return,
                cfg.restore_clipboard,
            )
            .await
        {
            error!(error = %err, "failed to insert transcript");
        }

        let audio_rel = if cfg.audio_retention_days != 0 {
            self.history.save_audio(&samples).ok()
        } else {
            None
        };
        let seconds = samples.len() as f64 / SAMPLE_RATE as f64;
        let entry = HistoryEntry::new(text.clone(), engine, live_text, seconds, audio_rel);
        if let Err(err) = self.history.append(&entry) {
            warn!(error = %err, "failed to append history entry");
        }

        Some(text)
    }

    /// Cancels an active recording cleanly (restores volume, hides overlay, discards audio).
    pub async fn cancel_recording(&self, quietly: bool) {
        let timer = {
            let mut st = self.inner.lock().await;
            if !matches!(st.rec, RecState::Recording { .. }) {
                return;
            }
            st.rec = RecState::Finishing;
            st.hands_free_timer.take()
        };
        if let Some(t) = timer {
            t.abort();
        }

        let _ = self.audio.stop().await;
        self.ducker.restore(false).await;
        if self.config.read().unwrap().use_live_model() {
            self.live.cancel().await;
        }

        let sounds_on = self.config.read().unwrap().sounds;
        if !quietly && sounds_on {
            self.sounds.play_cancel();
        }

        self.reset_to_idle().await;
    }

    async fn reset_to_idle(&self) {
        let talk_key = self
            .config
            .read()
            .unwrap()
            .talk_key
            .short_label()
            .to_owned();
        let ready = self.live.is_ready().await || self.final_asr.is_ready().await;
        {
            let mut st = self.inner.lock().await;
            st.rec = RecState::Idle;
            st.this_press_started = false;
            st.last_activity = Instant::now();
            st.phase = if ready {
                ControllerPhase::Ready
            } else {
                ControllerPhase::Unloaded
            };
            st.phase_message = if ready {
                format!("Ready · hold {} to talk", talk_key)
            } else {
                "Idle (models unloaded)".into()
            };
        }
        if let Some(hk) = self.hotkey.read().unwrap().as_ref() {
            hk.set_recording(false);
        }
        self.overlay.hide();
    }

    /// Re-inserts the last recorded transcript.
    pub async fn paste_last(&self) -> Result<(), String> {
        let last = self.inner.lock().await.last_transcript.clone();
        if last.is_empty() {
            return Err("no previous transcript".into());
        }
        let cfg = self.config.read().unwrap().clone();
        self.injector
            .inject(&last, cfg.inject_mode, false, cfg.restore_clipboard)
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    /// Reloads `config.toml` from disk and applies live-reloadable settings.
    ///
    /// Returns `Ok(true)` if any changed setting requires a daemon restart
    /// (models, hotkey listener, backend/device selection, socket/overlay setup).
    pub fn reload_config(&self) -> Result<bool, String> {
        let Some(path) = self.config_path.read().unwrap().clone() else {
            return Ok(false);
        };
        let next = Config::load_from(&path).map_err(|e| e.to_string())?;
        let restart_required = {
            let mut cur = self.config.write().unwrap();
            let needs_restart = cur.final_model != next.final_model
                || cur.live_model != next.live_model
                || cur.live_transcription != next.live_transcription
                || cur.ort_threads != next.ort_threads
                || cur.models_dir != next.models_dir
                || cur.socket_path != next.socket_path
                || cur.evdev_enabled != next.evdev_enabled
                || cur.talk_key != next.talk_key
                || cur.paste_last_shortcut != next.paste_last_shortcut
                || cur.input_device != next.input_device
                || cur.audio_timeout_ms != next.audio_timeout_ms
                || cur.duck_mode != next.duck_mode
                || cur.overlay_enabled != next.overlay_enabled
                || cur.terminal_classes != next.terminal_classes
                || cur.clipboard_restore_delay_ms != next.clipboard_restore_delay_ms;
            *cur = next.clone();
            needs_restart
        };
        if let Some(flag) = self.early_words_flag.read().unwrap().as_ref() {
            flag.store(next.early_words, std::sync::atomic::Ordering::Release);
        }
        Ok(restart_required)
    }

    /// Reloads `vocabulary.txt` from disk.
    pub fn reload_vocab(&self) -> Result<usize, String> {
        let Some(path) = &self.vocab_path else {
            return Ok(self.vocab.read().unwrap().entries.len());
        };
        let vocab = Vocabulary::load(path).map_err(|e| e.to_string())?;
        let count = vocab.entries.len();
        *self.vocab.write().unwrap() = vocab;
        Ok(count)
    }

    /// Unloads ASR models when idle (used by `idle_timeout` with `idle_action = "unload"`).
    pub async fn unload_models(&self) -> bool {
        let Ok(_model_guard) = self.model_lock.try_lock() else {
            return false;
        };
        {
            let mut st = self.inner.lock().await;
            let load_in_flight = st.load_task.as_ref().is_some_and(|h| !h.is_finished());
            if !matches!(st.rec, RecState::Idle)
                || st.loading_models
                || st.unloading_models
                || load_in_flight
                || matches!(
                    st.phase,
                    ControllerPhase::Starting | ControllerPhase::Loading
                )
            {
                return false;
            }
            st.unloading_models = true;
        }
        self.live.unload().await;
        self.final_asr.unload().await;
        release_heap_memory();
        let mut st = self.inner.lock().await;
        st.unloading_models = false;
        if matches!(st.rec, RecState::Idle) {
            st.phase = ControllerPhase::Unloaded;
            st.phase_message = "Idle (models unloaded)".into();
        }
        true
    }

    /// Immediate cleanup on daemon exit / signal.
    pub async fn shutdown(&self) {
        if let Some(hk) = self.hotkey.read().unwrap().as_ref() {
            hk.shutdown();
        }
        self.ducker.restore(true).await;
        self.overlay.hide();
    }
}

/// Ask glibc to return freed arena pages to the OS after dropping large ASR models.
fn release_heap_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        let trimmed = unsafe { libc::malloc_trim(0) };
        info!(trimmed, "called malloc_trim(0) after unloading models");
    }
}
