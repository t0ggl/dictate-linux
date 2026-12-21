use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use parakeet_rs::{CohereASR, ExecutionConfig, TranscriptMode};
use tracing::info;

use crate::asr::{AsrError, FinalAsrEngine};

/// Cohere Transcribe 2.0 Nano final-pass engine via `parakeet-rs`.
/// Also shared with `PeekLiveEngine` for early words at zero extra RAM cost.
pub struct CohereFinalEngine {
    engine_id: String,
    model_dir: PathBuf,
    exec_config: ExecutionConfig,
    model: Arc<Mutex<Option<CohereASR>>>,
}

impl CohereFinalEngine {
    pub fn new(
        engine_id: impl Into<String>,
        model_dir: PathBuf,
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
        load_cohere(
            &self.engine_id,
            &self.model_dir,
            &self.exec_config,
            &self.model,
        )
    }
}

fn load_cohere(
    id: &str,
    dir: &Path,
    cfg: &ExecutionConfig,
    slot: &Arc<Mutex<Option<CohereASR>>>,
) -> Result<(), AsrError> {
    if !dir.is_dir() {
        return Err(AsrError::MissingModel(dir.display().to_string()));
    }
    info!(model = id, path = %dir.display(), "loading Cohere Transcribe model");
    let model = CohereASR::from_pretrained(dir, Some(cfg.clone()))
        .map_err(|e| AsrError::Engine(e.to_string()))?;
    info!(model = id, "Cohere Transcribe model loaded");
    *slot.lock().unwrap() = Some(model);
    Ok(())
}

#[async_trait]
impl FinalAsrEngine for CohereFinalEngine {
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
        tokio::task::spawn_blocking(move || load_cohere(&id, &dir, &cfg, &slot))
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
            // Auto-detect the language; keep fillers verbatim so `remove_fillers`
            // in text cleanup remains the single place deciding whether to strip them.
            let result = model
                .transcribe(&audio, None, TranscriptMode::Verbatim, None)
                .map_err(|e| AsrError::Engine(e.to_string()))?;
            Ok(result.text.trim().to_owned())
        })
        .await
        .map_err(|e| AsrError::Engine(e.to_string()))?
    }

    async fn unload(&self) {
        *self.model.lock().unwrap() = None;
        info!(model = %self.engine_id, "Cohere Transcribe model unloaded");
    }
}
