use std::sync::{Arc, RwLock};
use std::time::Duration;

use tokio::sync::{Notify, mpsc};
use tracing::{error, info, warn};

use crate::asr::cohere::CohereFinalEngine;
use crate::asr::models::{
    download_model, final_model_spec, is_model_present, live_model_spec, model_dir,
};
use crate::asr::parakeet::{NemotronLiveEngine, ParakeetFinalEngine, init_ort_config};
use crate::asr::{BridgedLiveEngine, FinalAsrEngine, LiveAsrEngine, PeekLiveEngine};
use crate::audio::pipewire::{
    PactlStreamVolumeBackend, PipeWireCapture, PwPlaySoundPlayer, WpctlVolumeBackend,
};
use crate::audio::{AudioDucker, SoundPlayer};
use crate::config::{AppPaths, Config, DuckMode, FinalModel, IdleAction};
use crate::controller::{ControllerDeps, ControllerPhase, DictateController, futures_like};
use crate::history::HistoryStore;
use crate::hotkey::{EvdevHotkeyBackend, HotkeyBackend, HotkeyEvent};
use crate::inject::wayland::{
    HyprlandWindowDetector, UnavailableIme, WaylandHandle, WlClipboardBackend, WtypeKeyEmitter,
};
use crate::inject::{ImeBackend, KeyEmitter, RoutingInjector};
use crate::ipc::serve_ipc;
use crate::overlay::layer_shell::LayerShellOverlay;
use crate::overlay::{NoopOverlay, Overlay};
use crate::vocabulary::Vocabulary;

pub async fn run_daemon(paths: AppPaths, config: Config) -> anyhow::Result<()> {
    let models_root = config.effective_models_dir(&paths);
    let socket_path = config.effective_socket_path(&paths);

    std::fs::create_dir_all(&paths.config_dir)?;
    std::fs::create_dir_all(&paths.data_dir)?;
    std::fs::create_dir_all(&models_root)?;

    let history = HistoryStore::new(paths.data_dir.clone());
    if let Err(err) = history.prune_audio(config.audio_retention_days) {
        warn!(error = %err, "initial audio retention prune failed");
    }

    let vocab = Arc::new(RwLock::new(
        Vocabulary::load_or_create(&paths.vocabulary_file).unwrap_or_default(),
    ));

    // Set up Wayland IME + virtual keyboard (gracefully degrades to wtype / clipboard-only).
    let (ime, key_emitter): (Arc<dyn ImeBackend>, Arc<dyn KeyEmitter>) =
        match WaylandHandle::connect() {
            Ok(wl) => {
                let shared = Arc::new(wl);
                (shared.clone(), shared)
            }
            Err(err) => {
                warn!(error = %err, "Wayland IME/virtual-keyboard unavailable; falling back to wtype");
                (Arc::new(UnavailableIme), Arc::new(WtypeKeyEmitter))
            }
        };

    let injector = Arc::new(RoutingInjector::new(
        ime,
        Arc::new(WlClipboardBackend),
        key_emitter,
        Arc::new(HyprlandWindowDetector),
        config.terminal_classes.clone(),
        Duration::from_millis(config.clipboard_restore_delay_ms),
    ));

    let overlay: Arc<dyn Overlay> = if config.overlay_enabled {
        match LayerShellOverlay::start() {
            Ok(o) => Arc::new(o),
            Err(err) => {
                warn!(error = %err, "layer-shell overlay unavailable; running headless");
                Arc::new(NoopOverlay)
            }
        }
    } else {
        Arc::new(NoopOverlay)
    };

    let audio = Arc::new(PipeWireCapture::new(
        config.input_device.clone(),
        Duration::from_millis(config.audio_timeout_ms),
    ));
    let ducker = match config.duck_mode {
        DuckMode::Streams => AudioDucker::new_streams(Arc::new(PactlStreamVolumeBackend)),
        DuckMode::Sink => AudioDucker::new(Arc::new(WpctlVolumeBackend)),
    };
    let sounds: Arc<dyn SoundPlayer> = Arc::new(PwPlaySoundPlayer);

    // Initialize shared ONNX Runtime environment & ASR engines.
    let exec_cfg = init_ort_config(config.ort_threads)?;
    let live_spec = live_model_spec(config.live_model);
    let final_spec = final_model_spec(config.final_model);

    let live_dir = model_dir(&models_root, live_spec);
    let final_dir = model_dir(&models_root, final_spec);

    let nemotron = Arc::new(NemotronLiveEngine::new(live_dir.clone(), exec_cfg.clone()));
    let final_asr: Arc<dyn FinalAsrEngine> = match config.final_model {
        FinalModel::ParakeetV2 | FinalModel::ParakeetV3 => Arc::new(ParakeetFinalEngine::new(
            final_spec.id,
            final_dir.clone(),
            exec_cfg,
        )),
        FinalModel::CohereTranscribeNano => Arc::new(CohereFinalEngine::new(
            final_spec.id,
            final_dir.clone(),
            exec_cfg,
        )),
    };

    let peek_bridge: Arc<dyn LiveAsrEngine> = Arc::new(PeekLiveEngine::new(final_asr.clone()));
    let early_words_flag = Arc::new(std::sync::atomic::AtomicBool::new(config.early_words));
    let early_words_reader = early_words_flag.clone();
    let live_asr: Arc<dyn LiveAsrEngine> = Arc::new(BridgedLiveEngine::new(
        nemotron.clone(),
        peek_bridge,
        Arc::new(move || early_words_reader.load(std::sync::atomic::Ordering::Acquire)),
    ));

    let use_live = config.use_live_model();
    let nemotron_loader = nemotron.clone();
    let final_loader = final_asr.clone();
    let on_ensure_loaded = Arc::new(move || -> futures_like::BoxFuture {
        let n = nemotron_loader.clone();
        let p = final_loader.clone();
        Box::pin(async move {
            if use_live {
                let _ = n.ensure_loaded().await;
            }
            let _ = p.ensure_loaded().await;
        })
    });

    let controller = DictateController::new(ControllerDeps {
        config: config.clone(),
        live: live_asr,
        final_asr: final_asr.clone(),
        audio,
        ducker,
        sounds,
        overlay,
        injector,
        history,
        vocab,
        vocab_path: Some(paths.vocabulary_file.clone()),
        hotkey: None,
        on_ensure_loaded: Some(on_ensure_loaded),
    });
    controller.set_config_path(Some(paths.config_file.clone()));
    controller.set_early_words_flag(early_words_flag);

    let (hk_tx, mut hk_rx) = mpsc::unbounded_channel::<HotkeyEvent>();
    if config.evdev_enabled {
        match EvdevHotkeyBackend::start(config.talk_key, config.paste_last_shortcut, hk_tx) {
            Ok(backend) => {
                controller.set_hotkey_backend(Some(Arc::new(backend) as Arc<dyn HotkeyBackend>));
            }
            Err(err) => {
                warn!(error = %err, "failed to start evdev hotkey listener");
            }
        }
    }

    // Spawn hotkey event dispatch loop.
    let ctrl_for_hk = controller.clone();
    tokio::spawn(async move {
        while let Some(ev) = hk_rx.recv().await {
            ctrl_for_hk.handle_hotkey(ev).await;
        }
    });

    let shutdown = Arc::new(Notify::new());

    // Ensure models exist (downloading if missing) and load them in the background
    // so the IPC socket responds immediately.
    controller
        .set_phase(ControllerPhase::Loading, "Loading ASR models…")
        .await;
    let ctrl_for_models = controller.clone();
    let models_root_bg = models_root.clone();
    let final_for_models = final_asr.clone();
    let talk_key_label = config.talk_key.short_label().to_owned();
    tokio::spawn(async move {
        let mut live_ok = use_live && is_model_present(&models_root_bg, live_spec);
        let mut final_ok = is_model_present(&models_root_bg, final_spec);
        let mut download_err: Option<String> = None;

        if !use_live {
            info!("overlay disabled and final_pass enabled; skipping live ASR model");
        }

        if (use_live && !live_ok) || !final_ok {
            ctrl_for_models
                .set_phase(ControllerPhase::Loading, "Downloading missing ASR models…")
                .await;
            let root = models_root_bg.clone();
            let dl_res = tokio::task::spawn_blocking(move || {
                if use_live && !is_model_present(&root, live_spec) {
                    download_model(&root, live_spec)?;
                }
                if !is_model_present(&root, final_spec) {
                    download_model(&root, final_spec)?;
                }
                Ok::<(), anyhow::Error>(())
            })
            .await;
            match dl_res {
                Ok(Ok(())) => {
                    live_ok = use_live && is_model_present(&models_root_bg, live_spec);
                    final_ok = is_model_present(&models_root_bg, final_spec);
                }
                Ok(Err(e)) => {
                    error!(error = %e, "model download failed");
                    download_err = Some(e.to_string());
                }
                Err(e) => {
                    error!(error = %e, "model download task panicked");
                    download_err = Some(e.to_string());
                }
            }
        }

        if !live_ok && !final_ok {
            let msg = match download_err {
                Some(e) => format!(
                    "Failed to download ASR models into {}: {e}",
                    models_root_bg.display()
                ),
                None => format!("ASR models unavailable in {}", models_root_bg.display()),
            };
            ctrl_for_models
                .set_phase(ControllerPhase::Failed, msg)
                .await;
            return;
        }

        ctrl_for_models
            .set_phase(ControllerPhase::Loading, "Loading ASR models…")
            .await;

        let mut loaded_any = false;
        if live_ok {
            match nemotron.ensure_loaded().await {
                Ok(()) => loaded_any = true,
                Err(e) => error!(error = %e, "failed to load Nemotron streaming model"),
            }
        }
        if final_ok {
            match final_for_models.ensure_loaded().await {
                Ok(()) => loaded_any = true,
                Err(e) => error!(error = %e, "failed to load final ASR model"),
            }
        }

        if loaded_any {
            ctrl_for_models
                .set_phase(
                    ControllerPhase::Ready,
                    format!("Ready · hold {talk_key_label} to talk"),
                )
                .await;
        } else {
            ctrl_for_models
                .set_phase(ControllerPhase::Failed, "Failed to load ASR models")
                .await;
        }
    });

    // Optional idle timeout watcher (reads idle_timeout / idle_action dynamically for live reloads).
    {
        let ctrl_idle = controller.clone();
        let stop_idle = shutdown.clone();
        tokio::spawn(async move {
            let mut unloaded = false;
            loop {
                tokio::select! {
                    _ = stop_idle.notified() => break,
                    _ = tokio::time::sleep(Duration::from_secs(5)) => {
                        let cfg = ctrl_idle.config_snapshot();
                        if cfg.idle_timeout == 0 {
                            unloaded = false;
                            continue;
                        }
                        if !ctrl_idle.is_idle().await {
                            unloaded = false;
                            continue;
                        }
                        let idle_limit = Duration::from_secs(cfg.idle_timeout);
                        if ctrl_idle.last_activity().await.elapsed() >= idle_limit {
                            match cfg.idle_action {
                                IdleAction::Unload => {
                                    if !unloaded {
                                        info!(timeout_s = idle_limit.as_secs(), "idle timeout reached; unloading models");
                                        if ctrl_idle.unload_models().await {
                                            unloaded = true;
                                        }
                                    }
                                }
                                IdleAction::Exit => {
                                    info!(timeout_s = idle_limit.as_secs(), "idle timeout reached; exiting daemon");
                                    stop_idle.notify_waiters();
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        });
    }

    // Signal handler (SIGTERM / SIGINT) ensures ducked volume is always restored immediately.
    let stop_sig = shutdown.clone();
    tokio::spawn(async move {
        let ctrl_c = tokio::signal::ctrl_c();
        #[cfg(unix)]
        {
            let mut sigterm =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .expect("failed to register SIGTERM handler");
            tokio::select! {
                _ = ctrl_c => {}
                _ = sigterm.recv() => {}
            }
        }
        #[cfg(not(unix))]
        {
            let _ = ctrl_c.await;
        }
        info!("shutdown signal received");
        stop_sig.notify_waiters();
    });

    let server_res = serve_ipc(&socket_path, controller.clone(), shutdown).await;
    controller.shutdown().await;
    server_res
}
