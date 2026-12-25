use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use dictate_linux::asr::{AsrError, FinalAsrEngine, LiveAsrEngine, TranscriptCallback};
use dictate_linux::audio::{
    AudioCapture, AudioChunkCallback, AudioDucker, AudioError, LevelCallback, SoundPlayer,
    VolumeBackend,
};
use dictate_linux::config::{Config, InjectMode};
use dictate_linux::controller::{ControllerDeps, ControllerPhase, DictateController};
use dictate_linux::history::HistoryStore;
use dictate_linux::hotkey::HotkeyEvent;
use dictate_linux::inject::{InjectError, InjectMethod, InjectResult, Injector};
use dictate_linux::overlay::{Overlay, OverlayState};
use dictate_linux::vocabulary::Vocabulary;

struct FakeAudio {
    samples: Vec<f32>,
    fail_start: Mutex<Option<AudioError>>,
    starts: Mutex<usize>,
    stops: Mutex<usize>,
}

impl FakeAudio {
    fn new(samples: Vec<f32>) -> Self {
        Self {
            samples,
            fail_start: Mutex::new(None),
            starts: Mutex::new(0),
            stops: Mutex::new(0),
        }
    }
}

#[async_trait]
impl AudioCapture for FakeAudio {
    async fn start(
        &self,
        on_chunk: AudioChunkCallback,
        on_level: LevelCallback,
    ) -> Result<(), AudioError> {
        *self.starts.lock().unwrap() += 1;
        if let Some(err) = self.fail_start.lock().unwrap().take() {
            return Err(err);
        }
        on_chunk(&self.samples);
        on_level(0.5);
        Ok(())
    }

    async fn stop(&self) -> Vec<f32> {
        *self.stops.lock().unwrap() += 1;
        self.samples.clone()
    }
}

struct FakeLiveAsr {
    ready: Mutex<bool>,
    text: Mutex<String>,
    begins: Mutex<usize>,
    feeds: Mutex<usize>,
    finishes: Mutex<usize>,
    cancelled: Mutex<usize>,
}

#[async_trait]
impl LiveAsrEngine for FakeLiveAsr {
    async fn is_ready(&self) -> bool {
        *self.ready.lock().unwrap()
    }
    async fn begin(&self, on_change: TranscriptCallback) {
        *self.begins.lock().unwrap() += 1;
        let t = self.text.lock().unwrap().clone();
        if !t.is_empty() {
            on_change(t, String::new());
        }
    }
    fn feed(&self, _samples: &[f32]) {
        *self.feeds.lock().unwrap() += 1;
    }
    async fn finish(&self) -> String {
        *self.finishes.lock().unwrap() += 1;
        self.text.lock().unwrap().clone()
    }
    async fn cancel(&self) {
        *self.cancelled.lock().unwrap() += 1;
    }
    async fn unload(&self) {
        *self.ready.lock().unwrap() = false;
    }
}

struct FakeFinalAsr {
    ready: Mutex<bool>,
    result: Mutex<Result<String, AsrError>>,
}

#[async_trait]
impl FinalAsrEngine for FakeFinalAsr {
    fn engine_id(&self) -> &str {
        "fake-final"
    }
    async fn is_ready(&self) -> bool {
        *self.ready.lock().unwrap()
    }
    async fn transcribe(&self, _samples: &[f32]) -> Result<String, AsrError> {
        match &*self.result.lock().unwrap() {
            Ok(s) => Ok(s.clone()),
            Err(e) => Err(AsrError::Engine(e.to_string())),
        }
    }
    async fn unload(&self) {
        *self.ready.lock().unwrap() = false;
    }
}

#[derive(Default)]
struct FakeInjector {
    inserted: Mutex<Vec<String>>,
}

#[async_trait]
impl Injector for FakeInjector {
    async fn inject(
        &self,
        text: &str,
        _mode: InjectMode,
        _press_return: bool,
        _restore_clipboard: bool,
    ) -> Result<InjectResult, InjectError> {
        self.inserted.lock().unwrap().push(text.to_owned());
        Ok(InjectResult {
            method: InjectMethod::Ime,
            clipboard_restored: false,
        })
    }
}

#[derive(Default)]
struct FakeOverlay {
    shown: Mutex<usize>,
    hidden: Mutex<usize>,
}

impl Overlay for FakeOverlay {
    fn show(&self, _state: OverlayState) {
        *self.shown.lock().unwrap() += 1;
    }
    fn update(&self, _state: OverlayState) {}
    fn hide(&self) {
        *self.hidden.lock().unwrap() += 1;
    }
}

#[derive(Default)]
struct FakeSounds {
    events: Mutex<Vec<&'static str>>,
}

impl SoundPlayer for FakeSounds {
    fn play_start(&self) {
        self.events.lock().unwrap().push("start");
    }
    fn play_stop(&self) {
        self.events.lock().unwrap().push("stop");
    }
    fn play_cancel(&self) {
        self.events.lock().unwrap().push("cancel");
    }
}

struct FakeVol(Mutex<f32>);

#[async_trait]
impl VolumeBackend for FakeVol {
    async fn get_volume(&self) -> Option<f32> {
        Some(*self.0.lock().unwrap())
    }
    async fn set_volume(&self, v: f32) -> Result<(), String> {
        *self.0.lock().unwrap() = v;
        Ok(())
    }
}

struct Harness {
    ctrl: DictateController,
    audio: Arc<FakeAudio>,
    live: Arc<FakeLiveAsr>,
    final_asr: Arc<FakeFinalAsr>,
    injector: Arc<FakeInjector>,
    overlay: Arc<FakeOverlay>,
    sounds: Arc<FakeSounds>,
    history: HistoryStore,
    _dir: tempfile::TempDir,
}

fn build_harness(mut cfg: Config) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    cfg.audio_retention_days = 0; // keep tests clean unless overridden
    let audio = Arc::new(FakeAudio::new(vec![0.1f32; 3200]));
    let live = Arc::new(FakeLiveAsr {
        ready: Mutex::new(true),
        text: Mutex::new("um live text".into()),
        begins: Mutex::new(0),
        feeds: Mutex::new(0),
        finishes: Mutex::new(0),
        cancelled: Mutex::new(0),
    });
    let final_asr = Arc::new(FakeFinalAsr {
        ready: Mutex::new(true),
        result: Mutex::new(Ok("Um, final polished text.".into())),
    });
    let injector = Arc::new(FakeInjector::default());
    let overlay = Arc::new(FakeOverlay::default());
    let sounds = Arc::new(FakeSounds::default());
    let ducker = AudioDucker::with_timing(Arc::new(FakeVol(Mutex::new(0.8))), Duration::ZERO, 2);
    let history = HistoryStore::new(dir.path().to_path_buf());
    let vocab_path = dir.path().join("vocabulary.txt");
    std::fs::write(&vocab_path, "tmux: tumux\n").unwrap();
    let vocab = Arc::new(RwLock::new(Vocabulary::load(&vocab_path).unwrap()));

    let ctrl = DictateController::new(ControllerDeps {
        config: cfg,
        live: live.clone(),
        final_asr: final_asr.clone(),
        audio: audio.clone(),
        ducker,
        sounds: sounds.clone(),
        overlay: overlay.clone(),
        injector: injector.clone(),
        history: history.clone(),
        vocab,
        vocab_path: Some(vocab_path),
        hotkey: None,
        on_ensure_loaded: None,
    });

    Harness {
        ctrl,
        audio,
        live,
        final_asr,
        injector,
        overlay,
        sounds,
        history,
        _dir: dir,
    }
}

#[tokio::test]
async fn hold_to_talk_records_polishes_cleans_and_inserts() {
    let h = build_harness(Config::default());

    h.ctrl.handle_hotkey(HotkeyEvent::Pressed).await;
    assert_eq!(h.ctrl.status().await.phase, ControllerPhase::Recording);
    assert_eq!(*h.overlay.shown.lock().unwrap(), 1);

    h.ctrl
        .handle_hotkey(HotkeyEvent::Released {
            held_for: Duration::from_millis(500),
        })
        .await;

    assert_eq!(h.ctrl.status().await.phase, ControllerPhase::Ready);
    assert_eq!(
        *h.injector.inserted.lock().unwrap(),
        vec!["Final polished text.".to_owned()]
    );
    assert_eq!(*h.overlay.hidden.lock().unwrap(), 1);
    assert_eq!(h.history.load().unwrap().len(), 1);
    assert_eq!(*h.sounds.events.lock().unwrap(), vec!["start", "stop"]);
}

#[tokio::test]
async fn tap_locks_hands_free_and_second_press_finishes() {
    let h = build_harness(Config::default());

    // Tap (< 350 ms) locks hands-free.
    h.ctrl.handle_hotkey(HotkeyEvent::Pressed).await;
    h.ctrl
        .handle_hotkey(HotkeyEvent::Released {
            held_for: Duration::from_millis(120),
        })
        .await;
    let st = h.ctrl.status().await;
    assert_eq!(st.phase, ControllerPhase::Recording);
    assert!(st.locked);

    // Second press finishes hands-free recording.
    h.ctrl.handle_hotkey(HotkeyEvent::Pressed).await;
    assert_eq!(h.ctrl.status().await.phase, ControllerPhase::Ready);
    assert_eq!(h.injector.inserted.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn modifier_interrupt_cancels_quietly_without_inserting() {
    let h = build_harness(Config::default());

    h.ctrl.handle_hotkey(HotkeyEvent::Pressed).await;
    h.ctrl.handle_hotkey(HotkeyEvent::Interrupted).await;

    assert_eq!(h.ctrl.status().await.phase, ControllerPhase::Ready);
    assert!(h.injector.inserted.lock().unwrap().is_empty());
    assert_eq!(*h.live.cancelled.lock().unwrap(), 1);
    assert_eq!(*h.sounds.events.lock().unwrap(), vec!["start"]);
}

#[tokio::test]
async fn escape_cancels_with_cue_while_recording_and_noop_when_idle() {
    let h = build_harness(Config::default());

    // Idle escape is ignored.
    h.ctrl.handle_hotkey(HotkeyEvent::Escape).await;
    assert!(h.sounds.events.lock().unwrap().is_empty());

    // Recording escape cancels and plays cancel cue.
    h.ctrl.handle_hotkey(HotkeyEvent::Pressed).await;
    h.ctrl.handle_hotkey(HotkeyEvent::Escape).await;
    assert_eq!(h.ctrl.status().await.phase, ControllerPhase::Ready);
    assert!(h.injector.inserted.lock().unwrap().is_empty());
    assert_eq!(*h.sounds.events.lock().unwrap(), vec!["start", "cancel"]);
}

#[tokio::test]
async fn final_pass_failure_falls_back_to_live_text_with_vocab_and_cleanup() {
    let h = build_harness(Config::default());
    *h.live.text.lock().unwrap() = "uh open tumux".into();
    *h.final_asr.result.lock().unwrap() = Err(AsrError::Engine("boom".into()));

    h.ctrl.start_command().await.unwrap();
    let out = h.ctrl.stop_recording().await.unwrap();
    assert_eq!(out, "Open tmux");
    assert_eq!(
        *h.injector.inserted.lock().unwrap(),
        vec!["Open tmux".to_owned()]
    );
}

#[tokio::test]
async fn empty_transcript_inserts_nothing_and_skips_history() {
    let h = build_harness(Config::default());
    *h.live.text.lock().unwrap() = "um, uh".into();
    *h.final_asr.result.lock().unwrap() = Ok("um, uh.".into());

    h.ctrl.start_command().await.unwrap();
    let out = h.ctrl.stop_recording().await;
    assert_eq!(out, None);
    assert!(h.injector.inserted.lock().unwrap().is_empty());
    assert!(h.history.load().unwrap().is_empty());
}

#[tokio::test]
async fn mic_failure_recovers_to_failed_status_and_allows_retry() {
    let h = build_harness(Config::default());
    *h.audio.fail_start.lock().unwrap() = Some(AudioError::TimedOut);

    let err = h.ctrl.start_command().await.unwrap_err();
    assert!(err.contains("didn't start"));
    assert_eq!(h.ctrl.status().await.phase, ControllerPhase::Failed);
    assert_eq!(*h.overlay.shown.lock().unwrap(), 0);

    // Retry succeeds cleanly.
    h.ctrl.start_command().await.unwrap();
    assert_eq!(h.ctrl.status().await.phase, ControllerPhase::Recording);
    h.ctrl.cancel_recording(true).await;
    assert_eq!(h.ctrl.status().await.phase, ControllerPhase::Ready);
}

#[tokio::test]
async fn disabling_live_transcription_keeps_compact_overlay_and_skips_live_model() {
    let mut cfg = Config::default();
    cfg.overlay_enabled = true;
    cfg.live_transcription = false;
    cfg.final_pass = true;
    let h = build_harness(cfg);

    h.ctrl.start_command().await.unwrap();
    let out = h.ctrl.stop_recording().await.unwrap();
    assert_eq!(out, "Final polished text.");
    assert_eq!(*h.live.begins.lock().unwrap(), 0);
    assert_eq!(*h.live.feeds.lock().unwrap(), 0);
    assert_eq!(*h.live.finishes.lock().unwrap(), 0);
    assert_eq!(
        *h.injector.inserted.lock().unwrap(),
        vec!["Final polished text.".to_owned()]
    );
}

#[tokio::test]
async fn idle_unload_clears_ready_flags_and_updates_phase() {
    let h = build_harness(Config::default());
    assert!(h.ctrl.unload_models().await);
    let st = h.ctrl.status().await;
    assert_eq!(st.phase, ControllerPhase::Unloaded);
    assert!(!st.live_ready);
    assert!(!st.final_ready);
}

#[tokio::test]
async fn hands_free_timeout_auto_finishes_recording() {
    let h = build_harness(Config::default());
    h.ctrl.set_hands_free_limit(Duration::from_millis(40)).await;

    h.ctrl.handle_hotkey(HotkeyEvent::Pressed).await;
    h.ctrl
        .handle_hotkey(HotkeyEvent::Released {
            held_for: Duration::from_millis(100),
        })
        .await;
    assert!(h.ctrl.status().await.locked);

    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(h.ctrl.status().await.phase, ControllerPhase::Ready);
    assert_eq!(
        *h.injector.inserted.lock().unwrap(),
        vec!["Final polished text.".to_owned()]
    );
}

fn build_harness_with_loader(
    mut cfg: Config,
    loader: Arc<dyn Fn() -> dictate_linux::controller::futures_like::BoxFuture + Send + Sync>,
) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    cfg.audio_retention_days = 0;
    let audio = Arc::new(FakeAudio::new(vec![0.1f32; 3200]));
    let live = Arc::new(FakeLiveAsr {
        ready: Mutex::new(false),
        text: Mutex::new("um live text".into()),
        begins: Mutex::new(0),
        feeds: Mutex::new(0),
        finishes: Mutex::new(0),
        cancelled: Mutex::new(0),
    });
    let final_asr = Arc::new(FakeFinalAsr {
        ready: Mutex::new(false),
        result: Mutex::new(Ok("Um, final polished text.".into())),
    });
    let injector = Arc::new(FakeInjector::default());
    let overlay = Arc::new(FakeOverlay::default());
    let sounds = Arc::new(FakeSounds::default());
    let ducker = AudioDucker::with_timing(Arc::new(FakeVol(Mutex::new(0.8))), Duration::ZERO, 2);
    let history = HistoryStore::new(dir.path().to_path_buf());
    let vocab_path = dir.path().join("vocabulary.txt");
    std::fs::write(&vocab_path, "tmux: tumux\n").unwrap();
    let vocab = Arc::new(RwLock::new(Vocabulary::load(&vocab_path).unwrap()));

    let ctrl = DictateController::new(ControllerDeps {
        config: cfg,
        live: live.clone(),
        final_asr: final_asr.clone(),
        audio: audio.clone(),
        ducker,
        sounds: sounds.clone(),
        overlay: overlay.clone(),
        injector: injector.clone(),
        history: history.clone(),
        vocab,
        vocab_path: Some(vocab_path),
        hotkey: None,
        on_ensure_loaded: Some(loader),
    });

    Harness {
        ctrl,
        audio,
        live,
        final_asr,
        injector,
        overlay,
        sounds,
        history,
        _dir: dir,
    }
}

#[tokio::test]
async fn unloaded_starts_recording_immediately_and_waits_for_load_on_stop() {
    let release_load = Arc::new(tokio::sync::Notify::new());
    let load_started = Arc::new(tokio::sync::Notify::new());
    let load_calls = Arc::new(Mutex::new(0usize));

    let live_slot: Arc<Mutex<Option<Arc<FakeLiveAsr>>>> = Arc::new(Mutex::new(None));
    let final_slot: Arc<Mutex<Option<Arc<FakeFinalAsr>>>> = Arc::new(Mutex::new(None));

    let loader = {
        let release_load = release_load.clone();
        let load_started = load_started.clone();
        let load_calls = load_calls.clone();
        let live_slot = live_slot.clone();
        let final_slot = final_slot.clone();
        Arc::new(
            move || -> dictate_linux::controller::futures_like::BoxFuture {
                let release_load = release_load.clone();
                let load_started = load_started.clone();
                let load_calls = load_calls.clone();
                let live_slot = live_slot.clone();
                let final_slot = final_slot.clone();
                Box::pin(async move {
                    *load_calls.lock().unwrap() += 1;
                    load_started.notify_one();
                    release_load.notified().await;
                    if let Some(live) = live_slot.lock().unwrap().as_ref() {
                        *live.ready.lock().unwrap() = true;
                    }
                    if let Some(final_asr) = final_slot.lock().unwrap().as_ref() {
                        *final_asr.ready.lock().unwrap() = true;
                    }
                })
            },
        )
    };

    let h = build_harness_with_loader(Config::default(), loader);
    *live_slot.lock().unwrap() = Some(h.live.clone());
    *final_slot.lock().unwrap() = Some(h.final_asr.clone());

    assert!(h.ctrl.unload_models().await);
    assert_eq!(h.ctrl.status().await.phase, ControllerPhase::Unloaded);

    // Must return immediately without waiting on release_load.
    tokio::time::timeout(Duration::from_millis(100), h.ctrl.start_command())
        .await
        .expect("start_command blocked waiting for model load")
        .unwrap();

    assert_eq!(h.ctrl.status().await.phase, ControllerPhase::Recording);
    assert_eq!(*h.overlay.shown.lock().unwrap(), 1);
    assert_eq!(*h.audio.starts.lock().unwrap(), 1);

    // Wait until the background loader has actually started.
    tokio::time::timeout(Duration::from_millis(100), load_started.notified())
        .await
        .expect("background loader did not start");
    assert_eq!(*load_calls.lock().unwrap(), 1);

    // Stop while load is still in flight; then release the loader.
    let ctrl_stop = h.ctrl.clone();
    let stop_task = tokio::spawn(async move { ctrl_stop.stop_recording().await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!stop_task.is_finished());

    release_load.notify_one();
    let out = stop_task.await.unwrap();
    assert_eq!(out, Some("Final polished text.".to_owned()));
    assert_eq!(h.ctrl.status().await.phase, ControllerPhase::Ready);
    assert_eq!(
        *h.injector.inserted.lock().unwrap(),
        vec!["Final polished text.".to_owned()]
    );
}

#[tokio::test]
async fn cancel_while_loading_transitions_to_ready_when_load_finishes() {
    let release_load = Arc::new(tokio::sync::Notify::new());
    let load_started = Arc::new(tokio::sync::Notify::new());
    let final_slot: Arc<Mutex<Option<Arc<FakeFinalAsr>>>> = Arc::new(Mutex::new(None));

    let loader = {
        let release_load = release_load.clone();
        let load_started = load_started.clone();
        let final_slot = final_slot.clone();
        Arc::new(
            move || -> dictate_linux::controller::futures_like::BoxFuture {
                let release_load = release_load.clone();
                let load_started = load_started.clone();
                let final_slot = final_slot.clone();
                Box::pin(async move {
                    load_started.notify_one();
                    release_load.notified().await;
                    if let Some(final_asr) = final_slot.lock().unwrap().as_ref() {
                        *final_asr.ready.lock().unwrap() = true;
                    }
                })
            },
        )
    };

    let h = build_harness_with_loader(Config::default(), loader);
    *final_slot.lock().unwrap() = Some(h.final_asr.clone());

    assert!(h.ctrl.unload_models().await);
    h.ctrl.start_command().await.unwrap();
    tokio::time::timeout(Duration::from_millis(100), load_started.notified())
        .await
        .expect("background loader did not start");

    h.ctrl.cancel_recording(true).await;
    assert_eq!(h.ctrl.status().await.phase, ControllerPhase::Unloaded);

    release_load.notify_one();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(h.ctrl.status().await.phase, ControllerPhase::Ready);
}

#[tokio::test]
async fn unload_models_refuses_while_recording() {
    let h = build_harness(Config::default());
    h.ctrl.start_command().await.unwrap();

    assert!(!h.ctrl.is_idle().await);
    assert!(!h.ctrl.unload_models().await);
    let st = h.ctrl.status().await;
    assert_eq!(st.phase, ControllerPhase::Recording);
    assert!(st.live_ready);
    assert!(st.final_ready);

    let out = h.ctrl.stop_recording().await.unwrap();
    assert_eq!(out, "Final polished text.");
    assert!(h.ctrl.is_idle().await);
    assert!(h.ctrl.unload_models().await);
}

#[tokio::test]
async fn unload_models_refuses_during_startup_loading() {
    let h = build_harness(Config::default());
    h.ctrl
        .set_phase(ControllerPhase::Loading, "Loading ASR models…")
        .await;

    assert!(!h.ctrl.is_idle().await);
    assert!(!h.ctrl.unload_models().await);
    assert!(h.live.is_ready().await);
    assert!(h.final_asr.is_ready().await);
}

#[tokio::test]
async fn unload_models_refuses_while_on_demand_load_in_progress() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config {
        audio_retention_days: 0,
        ..Config::default()
    };
    let audio = Arc::new(FakeAudio::new(vec![0.1f32; 3200]));
    let live = Arc::new(FakeLiveAsr {
        ready: Mutex::new(false),
        text: Mutex::new("live".into()),
        begins: Mutex::new(0),
        feeds: Mutex::new(0),
        finishes: Mutex::new(0),
        cancelled: Mutex::new(0),
    });
    let final_asr = Arc::new(FakeFinalAsr {
        ready: Mutex::new(false),
        result: Mutex::new(Ok("Polished after reload.".into())),
    });
    let injector = Arc::new(FakeInjector::default());
    let overlay = Arc::new(FakeOverlay::default());
    let sounds = Arc::new(FakeSounds::default());
    let ducker = AudioDucker::with_timing(Arc::new(FakeVol(Mutex::new(0.8))), Duration::ZERO, 2);
    let history = HistoryStore::new(dir.path().to_path_buf());
    let vocab = Arc::new(RwLock::new(Vocabulary::default()));

    let load_started = Arc::new(tokio::sync::Notify::new());
    let allow_load_finish = Arc::new(tokio::sync::Notify::new());
    let live_for_loader = live.clone();
    let final_for_loader = final_asr.clone();
    let started_for_loader = load_started.clone();
    let allow_for_loader = allow_load_finish.clone();
    let loads = Arc::new(Mutex::new(0usize));
    let loads_for_loader = loads.clone();

    let ctrl = DictateController::new(ControllerDeps {
        config: cfg,
        live: live.clone(),
        final_asr: final_asr.clone(),
        audio,
        ducker,
        sounds,
        overlay,
        injector,
        history,
        vocab,
        vocab_path: None,
        hotkey: None,
        on_ensure_loaded: Some(Arc::new(move || {
            let live = live_for_loader.clone();
            let final_asr = final_for_loader.clone();
            let started = started_for_loader.clone();
            let allow = allow_for_loader.clone();
            let loads = loads_for_loader.clone();
            Box::pin(async move {
                *loads.lock().unwrap() += 1;
                started.notify_one();
                allow.notified().await;
                *live.ready.lock().unwrap() = true;
                *final_asr.ready.lock().unwrap() = true;
            })
        })),
    });

    ctrl.set_phase(ControllerPhase::Unloaded, "Idle (models unloaded)")
        .await;

    let ctrl_start = ctrl.clone();
    // start_recording returns immediately while background load is in flight.
    ctrl_start.start_recording(false).await.unwrap();

    load_started.notified().await;

    // While on-demand load and recording are in progress, the controller must not be idle or unloadable.
    assert!(!ctrl.is_idle().await);
    assert!(!ctrl.unload_models().await);
    assert_eq!(ctrl.status().await.phase, ControllerPhase::Recording);

    // Cancelling while load is still in flight leaves controller busy until load finishes.
    ctrl.cancel_recording(true).await;
    assert!(!ctrl.is_idle().await);
    assert!(!ctrl.unload_models().await);

    allow_load_finish.notify_one();
    tokio::time::sleep(Duration::from_millis(30)).await;

    assert!(ctrl.is_idle().await);
    assert_eq!(ctrl.status().await.phase, ControllerPhase::Ready);
    assert!(live.is_ready().await);
    assert!(final_asr.is_ready().await);
    assert_eq!(*loads.lock().unwrap(), 1);
}

#[tokio::test]
async fn start_recording_waits_for_in_flight_unload_then_reloads() {
    struct BlockingUnloadLive {
        ready: Mutex<bool>,
        unload_started: Arc<tokio::sync::Notify>,
        allow_unload_finish: Arc<tokio::sync::Notify>,
    }

    #[async_trait]
    impl LiveAsrEngine for BlockingUnloadLive {
        async fn is_ready(&self) -> bool {
            *self.ready.lock().unwrap()
        }
        async fn begin(&self, _on_change: TranscriptCallback) {}
        fn feed(&self, _samples: &[f32]) {}
        async fn finish(&self) -> String {
            "live".into()
        }
        async fn cancel(&self) {}
        async fn unload(&self) {
            self.unload_started.notify_one();
            self.allow_unload_finish.notified().await;
            *self.ready.lock().unwrap() = false;
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let cfg = Config {
        audio_retention_days: 0,
        ..Config::default()
    };
    let unload_started = Arc::new(tokio::sync::Notify::new());
    let allow_unload_finish = Arc::new(tokio::sync::Notify::new());
    let live = Arc::new(BlockingUnloadLive {
        ready: Mutex::new(true),
        unload_started: unload_started.clone(),
        allow_unload_finish: allow_unload_finish.clone(),
    });
    let final_asr = Arc::new(FakeFinalAsr {
        ready: Mutex::new(true),
        result: Mutex::new(Ok("Reloaded cleanly.".into())),
    });
    let loads = Arc::new(Mutex::new(0usize));
    let loads_for_loader = loads.clone();
    let live_for_loader = live.clone();
    let final_for_loader = final_asr.clone();

    let ctrl = DictateController::new(ControllerDeps {
        config: cfg,
        live: live.clone(),
        final_asr: final_asr.clone(),
        audio: Arc::new(FakeAudio::new(vec![0.1f32; 3200])),
        ducker: AudioDucker::with_timing(Arc::new(FakeVol(Mutex::new(0.8))), Duration::ZERO, 2),
        sounds: Arc::new(FakeSounds::default()),
        overlay: Arc::new(FakeOverlay::default()),
        injector: Arc::new(FakeInjector::default()),
        history: HistoryStore::new(dir.path().to_path_buf()),
        vocab: Arc::new(RwLock::new(Vocabulary::default())),
        vocab_path: None,
        hotkey: None,
        on_ensure_loaded: Some(Arc::new(move || {
            let loads = loads_for_loader.clone();
            let live = live_for_loader.clone();
            let final_asr = final_for_loader.clone();
            Box::pin(async move {
                *loads.lock().unwrap() += 1;
                *live.ready.lock().unwrap() = true;
                *final_asr.ready.lock().unwrap() = true;
            })
        })),
    });

    let ctrl_unload = ctrl.clone();
    let unload_task = tokio::spawn(async move { ctrl_unload.unload_models().await });
    unload_started.notified().await;

    let ctrl_start = ctrl.clone();
    let start_task = tokio::spawn(async move { ctrl_start.start_recording(false).await });
    // Give start_task a chance to block on model_lock.
    tokio::task::yield_now().await;
    allow_unload_finish.notify_one();

    assert!(unload_task.await.unwrap());
    start_task.await.unwrap().unwrap();

    // Models were reloaded after unload completed, and phase is Recording (not overwritten to Unloaded).
    assert_eq!(ctrl.status().await.phase, ControllerPhase::Recording);
    let out = ctrl.stop_recording().await.unwrap();
    assert_eq!(out, "Reloaded cleanly.");
    assert!(live.is_ready().await);
    assert!(final_asr.is_ready().await);
    assert_eq!(*loads.lock().unwrap(), 1);
}
