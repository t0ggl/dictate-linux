use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const DEFAULT_HOLD_THRESHOLD_MS: u64 = 350;
pub const DEFAULT_CLIPBOARD_RESTORE_MS: u64 = 600;
pub const SAMPLE_RATE: u32 = 16_000;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to write config file {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse config TOML: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("failed to serialize config TOML: {0}")]
    Serialize(#[from] toml::ser::Error),
    #[error("invalid configuration: {0}")]
    Validation(String),
}

/// How text is inserted into the focused application.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum InjectMode {
    /// Prefer `zwp_input_method_manager_v2` when active; fall back to clipboard + paste.
    #[default]
    Auto,
    /// Only commit via `zwp_input_method_manager_v2` (fail if inactive).
    Ime,
    /// Copy to clipboard only; do not synthesize a paste shortcut.
    Clipboard,
    /// Always use clipboard + virtual-keyboard paste shortcut.
    Paste,
}

/// Action taken when `idle_timeout` elapses while idle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum IdleAction {
    /// Unload ASR models to free RAM while keeping the daemon and hotkey listener alive.
    #[default]
    Unload,
    /// Shut down the daemon cleanly (restarts on next CLI command).
    Exit,
}

/// Modifier key used for push-to-talk / tap-to-lock via `evdev`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum TalkKey {
    #[default]
    RightAlt,
    RightCtrl,
    RightShift,
    RightSuper,
}

impl TalkKey {
    pub fn short_label(self) -> &'static str {
        match self {
            TalkKey::RightAlt => "right alt",
            TalkKey::RightCtrl => "right ctrl",
            TalkKey::RightShift => "right shift",
            TalkKey::RightSuper => "right super",
        }
    }

    pub fn evdev_code(self) -> evdev::KeyCode {
        match self {
            TalkKey::RightAlt => evdev::KeyCode::KEY_RIGHTALT,
            TalkKey::RightCtrl => evdev::KeyCode::KEY_RIGHTCTRL,
            TalkKey::RightShift => evdev::KeyCode::KEY_RIGHTSHIFT,
            TalkKey::RightSuper => evdev::KeyCode::KEY_RIGHTMETA,
        }
    }
}

/// Final-pass ASR model variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum FinalModel {
    ParakeetV2,
    ParakeetV3,
    /// Cohere Transcribe 2.0 Nano (450M, 14 languages with auto-detect).
    #[default]
    #[serde(rename = "cohere-transcribe-nano", alias = "cohere-nano")]
    CohereTranscribeNano,
}

impl FinalModel {
    pub fn id(self) -> &'static str {
        match self {
            FinalModel::ParakeetV2 => "parakeet-tdt-0.6b-v2",
            FinalModel::ParakeetV3 => "parakeet-tdt-0.6b-v3",
            FinalModel::CohereTranscribeNano => "cohere-transcribe-2.0-nano",
        }
    }
}

/// Live streaming model variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum LiveModel {
    #[default]
    #[serde(rename = "nemotron-560ms")]
    Nemotron560ms,
}

impl LiveModel {
    pub fn id(self) -> &'static str {
        match self {
            LiveModel::Nemotron560ms => "nemotron-speech-streaming-en-0.6b-int8",
        }
    }
}

/// Resolved XDG directories for `dictate`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub config_dir: PathBuf,
    pub config_file: PathBuf,
    pub vocabulary_file: PathBuf,
    pub data_dir: PathBuf,
    pub history_file: PathBuf,
    pub audio_dir: PathBuf,
    pub models_dir: PathBuf,
    pub runtime_dir: PathBuf,
    pub socket_path: PathBuf,
}

impl AppPaths {
    pub fn from_env() -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let config_home = env_path("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
        let data_home = env_path("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local/share"));
        let runtime_dir = env_path("XDG_RUNTIME_DIR").unwrap_or_else(|| PathBuf::from("/tmp"));
        Self::from_roots(
            config_home.join("dictate"),
            data_home.join("dictate"),
            runtime_dir,
        )
    }

    pub fn from_roots(config_dir: PathBuf, data_dir: PathBuf, runtime_dir: PathBuf) -> Self {
        let config_file = config_dir.join("config.toml");
        let vocabulary_file = config_dir.join("vocabulary.txt");
        let history_file = data_dir.join("history.jsonl");
        let audio_dir = data_dir.join("audio");
        let models_dir = data_dir.join("models");
        let socket_path = runtime_dir.join("dictate.sock");
        Self {
            config_dir,
            config_file,
            vocabulary_file,
            data_dir,
            history_file,
            audio_dir,
            models_dir,
            runtime_dir,
            socket_path,
        }
    }
}

fn env_path(key: &str) -> Option<PathBuf> {
    let val = std::env::var_os(key)?;
    if val.is_empty() {
        return None;
    }
    let path = PathBuf::from(val);
    if path.is_absolute() { Some(path) } else { None }
}

/// What `AudioDucker` lowers while recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum DuckMode {
    /// Duck individual PipeWire/Pulse playback streams (`pactl`), avoiding desktop volume OSD popups.
    #[default]
    Streams,
    /// Duck the default output sink (`wpctl`). Note: this triggers desktop volume OSDs.
    Sink,
}

/// Top-level configuration loaded from `~/.config/dictate/config.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Seconds of inactivity before unloading models or exiting (`0` = stay warm forever).
    pub idle_timeout: u64,
    /// What to do when `idle_timeout` triggers: `"unload"` or `"exit"`.
    pub idle_action: IdleAction,
    /// How transcripts are inserted into the focused app.
    pub inject_mode: InjectMode,
    /// Restore previous clipboard contents after fallback paste.
    pub restore_clipboard: bool,
    /// Delay before restoring clipboard after paste shortcut (ms).
    pub clipboard_restore_delay_ms: u64,
    /// Press Return/Enter after inserting text.
    pub press_return: bool,
    /// Strip filler words (`um`, `uh`, `erm`, etc.) and mend punctuation.
    pub remove_fillers: bool,
    /// Play subtle PipeWire sound cues on start/stop/cancel.
    pub sounds: bool,
    /// Watch `/dev/input/event*` for the talk key and Esc / Ctrl+Alt+V.
    pub evdev_enabled: bool,
    /// Modifier key tracked by `evdev` for push-to-talk and tap-to-lock.
    pub talk_key: TalkKey,
    /// Hold duration threshold distinguishing tap-to-lock from hold-to-talk (ms).
    pub hold_threshold_ms: u64,
    /// Enable `Ctrl+Alt+V` shortcut to paste the last transcript again.
    pub paste_last_shortcut: bool,
    /// Auto-stop hands-free recordings after this many minutes.
    pub hands_free_limit_minutes: u64,
    /// PipeWire input device node name/serial (empty = default mic).
    pub input_device: String,
    /// PipeWire capture start/stop timeout guard (ms).
    pub audio_timeout_ms: u64,
    /// Fade output audio down while recording.
    pub duck_audio: bool,
    /// Whether to duck per-app playback streams (`"streams"`) or the master output sink (`"sink"`).
    pub duck_mode: DuckMode,
    /// Output volume percentage (0..=100) while ducked.
    pub duck_level: u8,
    /// Re-run the accurate model over the first ~2.5 s so words appear earlier.
    pub early_words: bool,
    /// Run live streaming transcription while recording (Live Preview).
    /// Can be disabled while keeping the overlay visible as a compact spinner pill.
    /// Cannot both be `false` with `final_pass`.
    pub live_transcription: bool,
    /// Run the higher-accuracy ASR model over the full recording on stop (Accurate Transcription).
    /// Cannot both be `false` with `live_transcription`.
    pub final_pass: bool,
    /// Live streaming model.
    pub live_model: LiveModel,
    /// Final-pass model (`"parakeet-v2"`, `"parakeet-v3"`, or `"cohere-transcribe-nano"`).
    pub final_model: FinalModel,
    /// Optional custom models directory (overrides `~/.local/share/dictate/models`).
    pub models_dir: Option<PathBuf>,
    /// Optional custom Unix socket path (overrides `$XDG_RUNTIME_DIR/dictate.sock`).
    pub socket_path: Option<PathBuf>,
    /// Days to keep recorded WAV files (`0` = don't save / delete all, `-1` = keep forever).
    pub audio_retention_days: i32,
    /// Enable the floating `zwlr_layer_shell_v1` overlay.
    /// Independent of `live_transcription`: when `live_transcription` is `false`,
    /// shows a compact animated spinner pill so you know recording is active.
    pub overlay_enabled: bool,
    /// Additional window classes treated as terminals for `Ctrl+Shift+V` paste.
    pub terminal_classes: Vec<String>,
    /// ONNX Runtime intra-op CPU thread count (`0` = auto: `cores / 2`, clamped to `1..=4`).
    pub ort_threads: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            idle_timeout: 600,
            idle_action: IdleAction::Unload,
            inject_mode: InjectMode::Auto,
            restore_clipboard: true,
            clipboard_restore_delay_ms: DEFAULT_CLIPBOARD_RESTORE_MS,
            press_return: false,
            remove_fillers: true,
            sounds: true,
            evdev_enabled: true,
            talk_key: TalkKey::RightAlt,
            hold_threshold_ms: DEFAULT_HOLD_THRESHOLD_MS,
            paste_last_shortcut: true,
            hands_free_limit_minutes: 10,
            input_device: String::new(),
            audio_timeout_ms: 3_000,
            duck_audio: false,
            duck_mode: DuckMode::Streams,
            duck_level: 20,
            early_words: true,
            live_transcription: true,
            final_pass: true,
            live_model: LiveModel::Nemotron560ms,
            final_model: FinalModel::CohereTranscribeNano,
            models_dir: None,
            socket_path: None,
            audio_retention_days: 7,
            overlay_enabled: true,
            terminal_classes: Vec::new(),
            ort_threads: 0,
        }
    }
}

impl Config {
    pub fn load_from(path: &Path) -> Result<Self, ConfigError> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        Self::parse_toml(&raw)
    }

    /// Validates and atomically writes this configuration to `path`.
    pub fn save_to(&self, path: &Path) -> Result<(), ConfigError> {
        self.validate()?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|source| ConfigError::Write {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let mut serialized = toml::to_string_pretty(self)?;
        if !serialized.ends_with('\n') {
            serialized.push('\n');
        }
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, serialized).map_err(|source| ConfigError::Write {
            path: tmp.clone(),
            source,
        })?;
        std::fs::rename(&tmp, path).map_err(|source| ConfigError::Write {
            path: path.to_path_buf(),
            source,
        })?;
        Ok(())
    }

    pub fn parse_toml(raw: &str) -> Result<Self, ConfigError> {
        let cfg: Self = toml::from_str(raw)?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.duck_level > 100 {
            return Err(ConfigError::Validation(format!(
                "duck_level must be 0..=100, got {}",
                self.duck_level
            )));
        }
        if self.hold_threshold_ms == 0 {
            return Err(ConfigError::Validation(
                "hold_threshold_ms must be > 0".into(),
            ));
        }
        if self.hands_free_limit_minutes == 0 {
            return Err(ConfigError::Validation(
                "hands_free_limit_minutes must be > 0".into(),
            ));
        }
        if self.audio_timeout_ms == 0 {
            return Err(ConfigError::Validation(
                "audio_timeout_ms must be > 0".into(),
            ));
        }
        if self.audio_retention_days < -1 {
            return Err(ConfigError::Validation(format!(
                "audio_retention_days must be >= -1, got {}",
                self.audio_retention_days
            )));
        }
        if !self.live_transcription && !self.final_pass {
            return Err(ConfigError::Validation(
                "live_transcription and final_pass cannot both be false (at least one transcription mode must remain enabled)".into(),
            ));
        }
        Ok(())
    }

    /// Returns whether the live streaming ASR model should be downloaded, loaded, and run.
    pub fn use_live_model(&self) -> bool {
        self.live_transcription
    }

    pub fn effective_models_dir(&self, paths: &AppPaths) -> PathBuf {
        self.models_dir
            .clone()
            .unwrap_or_else(|| paths.models_dir.clone())
    }

    pub fn effective_socket_path(&self, paths: &AppPaths) -> PathBuf {
        self.socket_path
            .clone()
            .unwrap_or_else(|| paths.socket_path.clone())
    }

    pub fn example_toml() -> &'static str {
        include_str!("../config/config.example.toml")
    }
}
