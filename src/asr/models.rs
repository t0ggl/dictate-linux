use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use tracing::info;

use crate::config::{FinalModel, LiveModel};

/// Specification for a downloadable ONNX model bundle.
#[derive(Debug, Clone)]
pub struct ModelSpec {
    pub id: &'static str,
    pub repo_url: &'static str,
    pub files: &'static [ModelFile],
}

#[derive(Debug, Clone)]
pub struct ModelFile {
    pub filename: &'static str,
    pub url: &'static str,
}

/// Nemotron Speech Streaming EN 0.6B (560 ms chunks, INT8 dynamic quantized).
/// Derived from `altunenes/parakeet-rs` (see repo README for license note: PolyForm Shield).
pub const NEMOTRON_560MS_INT8: ModelSpec = ModelSpec {
    id: "nemotron-speech-streaming-en-0.6b-int8",
    repo_url: "https://huggingface.co/lokkju/nemotron-speech-streaming-en-0.6b-int8",
    files: &[
        ModelFile {
            filename: "encoder.onnx",
            url: "https://huggingface.co/lokkju/nemotron-speech-streaming-en-0.6b-int8/resolve/main/encoder.onnx",
        },
        ModelFile {
            filename: "decoder_joint.onnx",
            url: "https://huggingface.co/lokkju/nemotron-speech-streaming-en-0.6b-int8/resolve/main/decoder_joint.onnx",
        },
        ModelFile {
            filename: "tokenizer.model",
            url: "https://huggingface.co/lokkju/nemotron-speech-streaming-en-0.6b-int8/resolve/main/tokenizer.model",
        },
    ],
};

/// Parakeet TDT 0.6B v2 (English, INT8).
pub const PARAKEET_TDT_V2_INT8: ModelSpec = ModelSpec {
    id: "parakeet-tdt-0.6b-v2",
    repo_url: "https://huggingface.co/istupakov/parakeet-tdt-0.6b-v2-onnx",
    files: &[
        ModelFile {
            filename: "encoder-model.int8.onnx",
            url: "https://huggingface.co/istupakov/parakeet-tdt-0.6b-v2-onnx/resolve/main/encoder-model.int8.onnx",
        },
        ModelFile {
            filename: "decoder_joint-model.int8.onnx",
            url: "https://huggingface.co/istupakov/parakeet-tdt-0.6b-v2-onnx/resolve/main/decoder_joint-model.int8.onnx",
        },
        ModelFile {
            filename: "vocab.txt",
            url: "https://huggingface.co/istupakov/parakeet-tdt-0.6b-v2-onnx/resolve/main/vocab.txt",
        },
    ],
};

/// Parakeet TDT 0.6B v3 (25 languages, INT8).
pub const PARAKEET_TDT_V3_INT8: ModelSpec = ModelSpec {
    id: "parakeet-tdt-0.6b-v3",
    repo_url: "https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx",
    files: &[
        ModelFile {
            filename: "encoder-model.int8.onnx",
            url: "https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx/resolve/main/encoder-model.int8.onnx",
        },
        ModelFile {
            filename: "decoder_joint-model.int8.onnx",
            url: "https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx/resolve/main/decoder_joint-model.int8.onnx",
        },
        ModelFile {
            filename: "vocab.txt",
            url: "https://huggingface.co/istupakov/parakeet-tdt-0.6b-v3-onnx/resolve/main/vocab.txt",
        },
    ],
};

pub fn live_model_spec(model: LiveModel) -> &'static ModelSpec {
    match model {
        LiveModel::Nemotron560ms => &NEMOTRON_560MS_INT8,
    }
}

pub fn final_model_spec(model: FinalModel) -> &'static ModelSpec {
    match model {
        FinalModel::ParakeetV2 => &PARAKEET_TDT_V2_INT8,
        FinalModel::ParakeetV3 => &PARAKEET_TDT_V3_INT8,
    }
}

pub fn model_dir(models_root: &Path, spec: &ModelSpec) -> PathBuf {
    models_root.join(spec.id)
}

pub fn is_model_present(models_root: &Path, spec: &ModelSpec) -> bool {
    let dir = model_dir(models_root, spec);
    spec.files.iter().all(|f| dir.join(f.filename).exists())
}

/// Downloads any missing files for `spec` into `models_root/<spec.id>/` atomically via `.part`.
pub fn download_model(models_root: &Path, spec: &ModelSpec) -> anyhow::Result<PathBuf> {
    let dir = model_dir(models_root, spec);
    fs::create_dir_all(&dir)?;

    for file in spec.files {
        let dest = dir.join(file.filename);
        if dest.exists() {
            info!(model = spec.id, file = file.filename, "model file already present");
            continue;
        }
        let tmp = dir.join(format!("{}.part", file.filename));
        info!(model = spec.id, file = file.filename, url = file.url, "downloading model file");

        let response = ureq::get(file.url)
            .call()
            .map_err(|e| anyhow::anyhow!("download failed for {}: {e}", file.url))?;
        let mut reader = response.into_body().into_reader();
        let mut out = File::create(&tmp)?;
        let bytes = io::copy(&mut reader, &mut out)?;
        out.flush()?;
        drop(out);
        fs::rename(&tmp, &dest)?;
        info!(
            model = spec.id,
            file = file.filename,
            mb = bytes / (1024 * 1024),
            "downloaded model file"
        );
    }

    Ok(dir)
}
