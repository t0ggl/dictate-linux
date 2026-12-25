use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use parakeet_rs::{ExecutionConfig, Nemotron, ParakeetTDT, Transcriber};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{debug, error, info, warn};

use crate::asr::{AsrError, FinalAsrEngine, LiveAsrEngine, TranscriptCallback};
use crate::config::SAMPLE_RATE;

/// Computes the default ONNX Runtime intra-op thread count from available cores:
/// `cores / 2`, clamped to `1..=4`.
pub fn default_ort_threads_for(cores: usize) -> usize {
    (cores / 2).clamp(1, 4)
}

/// Resolves the effective ONNX Runtime intra-op thread count.
/// Uses the configured value when `> 0`; otherwise uses `cores / 2` clamped to `1..=4`.
pub fn resolve_ort_threads(configured: usize) -> usize {
    if configured > 0 {
        configured
    } else {
        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        default_ort_threads_for(cores)
    }
}

/// Builds a shared ONNX Runtime environment once per process (required by `parakeet-rs`).
pub fn init_ort_config(intra_threads: usize) -> anyhow::Result<ExecutionConfig> {
    let threads = resolve_ort_threads(intra_threads);
    let env = parakeet_rs::ort::init().build()?;
    let cfg = ExecutionConfig::new()
        .with_environment(env)
        .with_intra_threads(threads);
    info!(
        intra_threads = threads,
        configured = intra_threads,
        "initialized ONNX Runtime execution config"
    );
    Ok(cfg)
}

/// Real Nemotron 0.6B cache-aware streaming live ASR engine via `parakeet-rs`.
pub struct NemotronLiveEngine {
    model_dir: std::path::PathBuf,
    exec_config: ExecutionConfig,
    model: Arc<Mutex<Option<Nemotron>>>,
    session: Mutex<Option<LiveSession>>,
}

struct LiveSession {
    tx: mpsc::UnboundedSender<LiveMsg>,
    task: JoinHandle<String>,
}

enum LiveMsg {
    Audio(Vec<f32>),
    Finish,
    Cancel,
}

impl NemotronLiveEngine {
    pub fn new(model_dir: std::path::PathBuf, exec_config: ExecutionConfig) -> Self {
        Self {
            model_dir,
            exec_config,
            model: Arc::new(Mutex::new(None)),
            session: Mutex::new(None),
        }
    }

    /// Loads the Nemotron model synchronously (call inside `spawn_blocking`).
    pub fn load_blocking(&self) -> Result<(), AsrError> {
        load_nemotron(&self.model_dir, &self.exec_config, &self.model)
    }

    pub async fn ensure_loaded(&self) -> Result<(), AsrError> {
        if self.is_ready().await {
            return Ok(());
        }
        let dir = self.model_dir.clone();
        let cfg = self.exec_config.clone();
        let slot = self.model.clone();
        tokio::task::spawn_blocking(move || load_nemotron(&dir, &cfg, &slot))
            .await
            .map_err(|e| AsrError::Engine(e.to_string()))?
    }
}

fn load_nemotron(
    dir: &Path,
    cfg: &ExecutionConfig,
    slot: &Arc<Mutex<Option<Nemotron>>>,
) -> Result<(), AsrError> {
    if !dir.is_dir() {
        return Err(AsrError::MissingModel(dir.display().to_string()));
    }
    info!(path = %dir.display(), "loading Nemotron streaming model");
    let model = Nemotron::from_pretrained(dir, Some(cfg.clone()))
        .map_err(|e| AsrError::Engine(e.to_string()))?;
    info!(
        chunk_samples = model.chunk_samples(),
        "Nemotron streaming model loaded"
    );
    *slot.lock().unwrap() = Some(model);
    Ok(())
}

#[async_trait]
impl LiveAsrEngine for NemotronLiveEngine {
    async fn is_ready(&self) -> bool {
        self.model.lock().unwrap().is_some()
    }

    async fn begin(&self, on_change: TranscriptCallback) {
        self.cancel().await;
        let (tx, mut rx) = mpsc::unbounded_channel::<LiveMsg>();
        let model_arc = self.model.clone();

        let task = tokio::task::spawn_blocking(move || {
            let mut pending = Vec::<f32>::new();
            let mut last_transcript = String::new();
            let mut initialized = false;
            let mut chunk_size = 1usize;

            while let Some(msg) = rx.blocking_recv() {
                match msg {
                    LiveMsg::Audio(samples) => {
                        pending.extend_from_slice(&samples);
                        let mut guard = model_arc.lock().unwrap();
                        let Some(model) = guard.as_mut() else {
                            // Model is still loading; keep buffering until it becomes ready.
                            continue;
                        };
                        if !initialized {
                            model.reset();
                            chunk_size = model.chunk_samples().max(1);
                            initialized = true;
                        }
                        while pending.len() >= chunk_size {
                            let chunk: Vec<f32> = pending.drain(..chunk_size).collect();
                            match model.transcribe_chunk(&chunk) {
                                Ok(_) => {
                                    let text = model.get_transcript();
                                    if text != last_transcript {
                                        last_transcript = text.clone();
                                        on_change(text, String::new());
                                    }
                                }
                                Err(e) => {
                                    warn!(error = %e, "Nemotron chunk transcription failed");
                                }
                            }
                        }
                    }
                    LiveMsg::Finish => {
                        let mut guard = model_arc.lock().unwrap();
                        let Some(model) = guard.as_mut() else {
                            return String::new();
                        };
                        if !initialized {
                            model.reset();
                            chunk_size = model.chunk_samples().max(1);
                        }
                        while pending.len() >= chunk_size {
                            let chunk: Vec<f32> = pending.drain(..chunk_size).collect();
                            let _ = model.transcribe_chunk(&chunk);
                        }
                        if !pending.is_empty() {
                            pending.resize(chunk_size, 0.0);
                            let _ = model.transcribe_chunk(&pending);
                            pending.clear();
                        }
                        // Flush 3 silent chunks to emit trailing buffered tokens (matches parakeet-rs example).
                        let silence = vec![0.0f32; chunk_size];
                        for _ in 0..3 {
                            let _ = model.transcribe_chunk(&silence);
                        }
                        let final_text = model.get_transcript().trim().to_owned();
                        if final_text != last_transcript {
                            on_change(final_text.clone(), String::new());
                        }
                        return final_text;
                    }
                    LiveMsg::Cancel => {
                        debug!("Nemotron live session cancelled");
                        return String::new();
                    }
                }
            }
            last_transcript.trim().to_owned()
        });

        *self.session.lock().unwrap() = Some(LiveSession { tx, task });
    }

    fn feed(&self, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        if let Some(sess) = self.session.lock().unwrap().as_ref() {
            let _ = sess.tx.send(LiveMsg::Audio(samples.to_vec()));
        }
    }

    async fn finish(&self) -> String {
        let sess = self.session.lock().unwrap().take();
        let Some(sess) = sess else {
            return String::new();
        };
        let _ = sess.tx.send(LiveMsg::Finish);
        match sess.task.await {
            Ok(text) => text,
            Err(e) => {
                error!(error = %e, "Nemotron live task panicked");
                String::new()
            }
        }
    }

    async fn cancel(&self) {
        let sess = self.session.lock().unwrap().take();
        if let Some(sess) = sess {
            let _ = sess.tx.send(LiveMsg::Cancel);
            let _ = sess.task.await;
        }
    }

    async fn unload(&self) {
        self.cancel().await;
        *self.model.lock().unwrap() = None;
        info!("Nemotron streaming model unloaded");
    }
}

/// Real Parakeet TDT 0.6B (v2 or v3) final-pass engine via `parakeet-rs`.
/// Also shared with `PeekLiveEngine` for early words at zero extra RAM cost.
pub struct ParakeetFinalEngine {
    engine_id: String,
    model_dir: std::path::PathBuf,
    exec_config: ExecutionConfig,
    model: Arc<Mutex<Option<ParakeetTDT>>>,
}

impl ParakeetFinalEngine {
    pub fn new(
        engine_id: impl Into<String>,
        model_dir: std::path::PathBuf,
        exec_config: ExecutionConfig,
    ) -> Self {
        Self {
            engine_id: engine_id.into(),
            model_dir,
            exec_config,
            model: Arc::new(Mutex::new(None)),
        }
    }

    pub fn load_blocking(&self) -> Result<(), AsrError> {
        load_parakeet(
            &self.engine_id,
            &self.model_dir,
            &self.exec_config,
            &self.model,
        )
    }
}

fn load_parakeet(
    id: &str,
    dir: &Path,
    cfg: &ExecutionConfig,
    slot: &Arc<Mutex<Option<ParakeetTDT>>>,
) -> Result<(), AsrError> {
    if !dir.is_dir() {
        return Err(AsrError::MissingModel(dir.display().to_string()));
    }
    info!(model = id, path = %dir.display(), "loading Parakeet TDT model");
    let model = ParakeetTDT::from_pretrained(dir, Some(cfg.clone()))
        .map_err(|e| AsrError::Engine(e.to_string()))?;
    info!(model = id, "Parakeet TDT model loaded");
    *slot.lock().unwrap() = Some(model);
    Ok(())
}

#[async_trait]
impl FinalAsrEngine for ParakeetFinalEngine {
    fn engine_id(&self) -> &str {
        &self.engine_id
    }

    async fn is_ready(&self) -> bool {
        self.model.lock().unwrap().is_some()
    }

    async fn ensure_loaded(&self) -> Result<(), AsrError> {
        if self.is_ready().await {
            return Ok(());
        }
        let id = self.engine_id.clone();
        let dir = self.model_dir.clone();
        let cfg = self.exec_config.clone();
        let slot = self.model.clone();
        tokio::task::spawn_blocking(move || load_parakeet(&id, &dir, &cfg, &slot))
            .await
            .map_err(|e| AsrError::Engine(e.to_string()))?
    }

    async fn transcribe(&self, samples: &[f32]) -> Result<String, AsrError> {
        let model_arc = self.model.clone();
        let audio = samples.to_vec();
        tokio::task::spawn_blocking(move || {
            let mut guard = model_arc.lock().unwrap();
            let Some(model) = guard.as_mut() else {
                return Err(AsrError::NotLoaded);
            };
            let result = model
                .transcribe_samples(audio, SAMPLE_RATE, 1, None)
                .map_err(|e| AsrError::Engine(e.to_string()))?;
            Ok(result.text.trim().to_owned())
        })
        .await
        .map_err(|e| AsrError::Engine(e.to_string()))?
    }

    async fn unload(&self) {
        *self.model.lock().unwrap() = None;
        info!(model = %self.engine_id, "Parakeet TDT model unloaded");
    }
}

#[cfg(test)]
mod tests {
    use super::{default_ort_threads_for, resolve_ort_threads};

    #[test]
    fn default_ort_threads_scales_half_cores_clamped_to_one_through_four() {
        assert_eq!(default_ort_threads_for(0), 1);
        assert_eq!(default_ort_threads_for(1), 1);
        assert_eq!(default_ort_threads_for(2), 1);
        assert_eq!(default_ort_threads_for(3), 1);
        assert_eq!(default_ort_threads_for(4), 2);
        assert_eq!(default_ort_threads_for(6), 3);
        assert_eq!(default_ort_threads_for(8), 4);
        assert_eq!(default_ort_threads_for(12), 4);
        assert_eq!(default_ort_threads_for(16), 4);
        assert_eq!(default_ort_threads_for(64), 4);
    }

    #[test]
    fn resolve_ort_threads_respects_explicit_value_and_clamps_auto() {
        assert_eq!(resolve_ort_threads(6), 6);
        assert_eq!(resolve_ort_threads(1), 1);
        let auto = resolve_ort_threads(0);
        assert!((1..=4).contains(&auto));
    }
}
