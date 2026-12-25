use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use dictate_linux::asr::{AsrError, FinalAsrEngine, LiveAsrEngine, TranscriptCallback};
use dictate_linux::audio::{
    AudioCapture, AudioChunkCallback, AudioDucker, AudioError, LevelCallback, NoopSoundPlayer,
    VolumeBackend,
};
use dictate_linux::config::{Config, FinalModel, IdleAction, InjectMode, TalkKey};
use dictate_linux::controller::{ControllerDeps, DictateController};
use dictate_linux::history::HistoryStore;
use dictate_linux::inject::{InjectError, InjectMethod, InjectResult, Injector};
use dictate_linux::ipc::{IpcRequest, send_request, serve_ipc};
use dictate_linux::overlay::NoopOverlay;
use dictate_linux::vocabulary::Vocabulary;
use tokio::sync::Notify;

struct StubAudio;
#[async_trait]
impl AudioCapture for StubAudio {
    async fn start(&self, _c: AudioChunkCallback, _l: LevelCallback) -> Result<(), AudioError> {
        Ok(())
    }
    async fn stop(&self) -> Vec<f32> {
        vec![0.1f32; 1600]
    }
}

struct StubLive;
#[async_trait]
impl LiveAsrEngine for StubLive {
    async fn is_ready(&self) -> bool {
        true
    }
    async fn begin(&self, _cb: TranscriptCallback) {}
    fn feed(&self, _s: &[f32]) {}
    async fn finish(&self) -> String {
        "hello live".into()
    }
    async fn cancel(&self) {}
    async fn unload(&self) {}
}

struct StubFinal;
#[async_trait]
impl FinalAsrEngine for StubFinal {
    fn engine_id(&self) -> &str {
        "stub-final"
    }
    async fn is_ready(&self) -> bool {
        true
    }
    async fn transcribe(&self, _s: &[f32]) -> Result<String, AsrError> {
        Ok("Hello IPC.".into())
    }
    async fn unload(&self) {}
}

#[derive(Default)]
struct StubInjector(Mutex<Vec<String>>);
#[async_trait]
impl Injector for StubInjector {
    async fn inject(
        &self,
        text: &str,
        _m: InjectMode,
        _r: bool,
        _rc: bool,
    ) -> Result<InjectResult, InjectError> {
        self.0.lock().unwrap().push(text.to_owned());
        Ok(InjectResult {
            method: InjectMethod::Ime,
            clipboard_restored: false,
        })
    }
}

struct StubVol;
#[async_trait]
impl VolumeBackend for StubVol {
    async fn get_volume(&self) -> Option<f32> {
        None
    }
    async fn set_volume(&self, _v: f32) -> Result<(), String> {
        Ok(())
    }
}

#[test]
fn config_defaults_and_example_toml_are_valid() {
    let def = Config::default();
    assert_eq!(def.inject_mode, InjectMode::Auto);
    assert_eq!(def.talk_key, TalkKey::RightAlt);
    assert_eq!(def.hold_threshold_ms, 350);
    assert_eq!(def.idle_timeout, 600);
    assert_eq!(def.idle_action, IdleAction::Unload);
    assert_eq!(FinalModel::default(), FinalModel::CohereTranscribeNano);
    assert_eq!(def.final_model, FinalModel::CohereTranscribeNano);
    assert!(!def.duck_audio);
    assert!(def.validate().is_ok());

    let parsed = Config::parse_toml(Config::example_toml()).unwrap();
    assert_eq!(parsed, def);
}

#[test]
fn config_overrides_and_validation_errors() {
    let raw = r#"
        idle_timeout = 300
        idle_action = "exit"
        inject_mode = "clipboard"
        talk_key = "right-ctrl"
        final_model = "parakeet-v2"
        duck_level = 35
        audio_retention_days = -1
        terminal_classes = ["my-term"]
    "#;
    let cfg = Config::parse_toml(raw).unwrap();
    assert_eq!(cfg.idle_timeout, 300);
    assert_eq!(cfg.idle_action, IdleAction::Exit);
    assert_eq!(cfg.inject_mode, InjectMode::Clipboard);
    assert_eq!(cfg.talk_key, TalkKey::RightCtrl);
    assert_eq!(cfg.final_model, FinalModel::ParakeetV2);
    assert_eq!(cfg.duck_level, 35);
    assert_eq!(cfg.audio_retention_days, -1);
    assert_eq!(cfg.terminal_classes, vec!["my-term"]);

    let parakeet_v3 = Config::parse_toml(r#"final_model = "parakeet-v3""#).unwrap();
    assert_eq!(parakeet_v3.final_model, FinalModel::ParakeetV3);
    assert_eq!(parakeet_v3.final_model.id(), "parakeet-tdt-0.6b-v3");
    let cohere = Config::parse_toml(r#"final_model = "cohere-transcribe-nano""#).unwrap();
    assert_eq!(cohere.final_model, FinalModel::CohereTranscribeNano);
    assert_eq!(cohere.final_model.id(), "cohere-transcribe-2.0-nano");
    let alias = Config::parse_toml(r#"final_model = "cohere-nano""#).unwrap();
    assert_eq!(alias.final_model, FinalModel::CohereTranscribeNano);

    assert!(Config::parse_toml("duck_level = 101").is_err());
    assert!(Config::parse_toml("hold_threshold_ms = 0").is_err());
    assert!(Config::parse_toml("hands_free_limit_minutes = 0").is_err());
    assert!(Config::parse_toml("audio_retention_days = -2").is_err());
    assert!(Config::parse_toml("live_transcription = false\nfinal_pass = false").is_err());

    let no_overlay = Config::parse_toml("overlay_enabled = false\nfinal_pass = true").unwrap();
    assert!(no_overlay.use_live_model());
    let no_live =
        Config::parse_toml("overlay_enabled = true\nlive_transcription = false\nfinal_pass = true")
            .unwrap();
    assert!(!no_live.use_live_model());
    let live_only = Config::parse_toml("live_transcription = true\nfinal_pass = false").unwrap();
    assert!(live_only.use_live_model());
    let both = Config::parse_toml("live_transcription = true\nfinal_pass = true").unwrap();
    assert!(both.use_live_model());
}

#[tokio::test]
async fn unix_socket_ipc_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("dictate.sock");
    let vocab_path = dir.path().join("vocabulary.txt");
    std::fs::write(&vocab_path, "tmux: tumux\n").unwrap();

    let mut cfg = Config::default();
    cfg.sounds = false;
    cfg.duck_audio = false;
    cfg.audio_retention_days = 0;

    let injector = Arc::new(StubInjector::default());
    let ctrl = DictateController::new(ControllerDeps {
        config: cfg,
        live: Arc::new(StubLive),
        final_asr: Arc::new(StubFinal),
        audio: Arc::new(StubAudio),
        ducker: AudioDucker::with_timing(Arc::new(StubVol), Duration::ZERO, 1),
        sounds: Arc::new(NoopSoundPlayer),
        overlay: Arc::new(NoopOverlay),
        injector: injector.clone(),
        history: HistoryStore::new(dir.path().to_path_buf()),
        vocab: Arc::new(RwLock::new(Vocabulary::load(&vocab_path).unwrap())),
        vocab_path: Some(vocab_path.clone()),
        hotkey: None,
        on_ensure_loaded: None,
    });

    let shutdown = Arc::new(Notify::new());
    let sock_srv = sock.clone();
    let stop_srv = shutdown.clone();
    let server = tokio::spawn(async move { serve_ipc(&sock_srv, ctrl, stop_srv).await });

    // Wait for socket creation.
    for _ in 0..40 {
        if sock.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // status
    let st = send_request(&sock, &IpcRequest::Status).await.unwrap();
    assert!(st.ok);
    let status_json = st.status.unwrap();
    assert_eq!(status_json["phase"], "ready");
    #[cfg(target_os = "linux")]
    assert!(
        status_json["memory_rss_bytes"]
            .as_u64()
            .is_some_and(|b| b > 0)
    );

    // start + stop
    assert!(send_request(&sock, &IpcRequest::Start).await.unwrap().ok);
    let stop = send_request(&sock, &IpcRequest::Stop).await.unwrap();
    assert!(stop.ok);
    assert_eq!(stop.text.as_deref(), Some("Hello IPC."));

    // toggle on + cancel
    assert!(send_request(&sock, &IpcRequest::Toggle).await.unwrap().ok);
    assert!(send_request(&sock, &IpcRequest::Cancel).await.unwrap().ok);

    // paste-last
    assert!(
        send_request(&sock, &IpcRequest::PasteLast)
            .await
            .unwrap()
            .ok
    );
    assert_eq!(
        *injector.0.lock().unwrap(),
        vec!["Hello IPC.".to_owned(), "Hello IPC.".to_owned()]
    );

    // reload-vocab
    std::fs::write(&vocab_path, "tmux: tumux\nPostHog: post hog\n").unwrap();
    let rv = send_request(&sock, &IpcRequest::ReloadVocab).await.unwrap();
    assert!(rv.ok);
    assert!(rv.message.unwrap().contains("2"));

    // quit shuts down cleanly and removes socket
    let quit = send_request(&sock, &IpcRequest::Quit).await.unwrap();
    assert!(quit.ok);
    server.await.unwrap().unwrap();
    assert!(!sock.exists());
}

#[test]
fn parse_vm_rss_bytes_extracts_rss() {
    let sample = "\
Name:\tdictate
VmPeak:\t 1234567 kB
VmSize:\t  987654 kB
VmRSS:\t  524288 kB
Threads:\t8
";
    assert_eq!(
        dictate_linux::controller::parse_vm_rss_bytes(sample),
        Some(524_288 * 1024)
    );
    assert_eq!(
        dictate_linux::controller::parse_vm_rss_bytes("Name:\tdictate\n"),
        None
    );
}
