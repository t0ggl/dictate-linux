use std::fs::{self, File};
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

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

/// Cohere Transcribe 2.0 Nano (450M, 14 languages, INT8 ONNX export for `parakeet-rs`).
/// Model weights by Cohere Labs (Apache 2.0); ONNX conversion by `altunenes/parakeet-rs`.
pub const COHERE_TRANSCRIBE_NANO_INT8: ModelSpec = ModelSpec {
    id: "cohere-transcribe-2.0-nano",
    repo_url: "https://huggingface.co/altunenes/parakeet-rs/tree/main/cohere-transcribe-2.0-nano",
    files: &[
        ModelFile {
            filename: "encoder_model_quantized.onnx",
            url: "https://huggingface.co/altunenes/parakeet-rs/resolve/main/cohere-transcribe-2.0-nano/encoder_model_quantized.onnx",
        },
        ModelFile {
            filename: "encoder_model_quantized.onnx.data",
            url: "https://huggingface.co/altunenes/parakeet-rs/resolve/main/cohere-transcribe-2.0-nano/encoder_model_quantized.onnx.data",
        },
        ModelFile {
            filename: "decoder_model_merged_quantized.onnx",
            url: "https://huggingface.co/altunenes/parakeet-rs/resolve/main/cohere-transcribe-2.0-nano/decoder_model_merged_quantized.onnx",
        },
        ModelFile {
            filename: "decoder_model_merged_quantized.onnx.data",
            url: "https://huggingface.co/altunenes/parakeet-rs/resolve/main/cohere-transcribe-2.0-nano/decoder_model_merged_quantized.onnx.data",
        },
        ModelFile {
            filename: "tokenizer.json",
            url: "https://huggingface.co/altunenes/parakeet-rs/resolve/main/cohere-transcribe-2.0-nano/tokenizer.json",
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
        FinalModel::CohereTranscribeNano => &COHERE_TRANSCRIBE_NANO_INT8,
    }
}

pub fn model_dir(models_root: &Path, spec: &ModelSpec) -> PathBuf {
    models_root.join(spec.id)
}

pub fn is_model_present(models_root: &Path, spec: &ModelSpec) -> bool {
    let dir = model_dir(models_root, spec);
    spec.files.iter().all(|f| dir.join(f.filename).exists())
}

/// How model download progress is reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadProgress {
    /// Interactive `\r` progress bar on stdout (falls back to `Log` if not a TTY).
    Terminal,
    /// Periodic `tracing::info!` milestone logs (for daemon / journald).
    Log,
}

/// Downloads any missing files for `spec` into `models_root/<spec.id>/` atomically via `.part`,
/// logging periodic progress milestones.
pub fn download_model(models_root: &Path, spec: &ModelSpec) -> anyhow::Result<PathBuf> {
    download_model_with_progress(models_root, spec, DownloadProgress::Log)
}

/// Downloads any missing files for `spec` with the requested progress reporter.
pub fn download_model_with_progress(
    models_root: &Path,
    spec: &ModelSpec,
    progress: DownloadProgress,
) -> anyhow::Result<PathBuf> {
    let dir = model_dir(models_root, spec);
    fs::create_dir_all(&dir)?;

    let use_tty = progress == DownloadProgress::Terminal && io::stdout().is_terminal();

    for file in spec.files {
        let dest = dir.join(file.filename);
        if dest.exists() {
            if use_tty {
                println!("  ✓ {}/{} (already present)", spec.id, file.filename);
            } else {
                info!(
                    model = spec.id,
                    file = file.filename,
                    "model file already present"
                );
            }
            continue;
        }
        let tmp = dir.join(format!("{}.part", file.filename));
        if use_tty {
            println!("  Downloading {}/{} ...", spec.id, file.filename);
        } else {
            info!(
                model = spec.id,
                file = file.filename,
                url = file.url,
                "downloading model file"
            );
        }

        let response = ureq::get(file.url)
            .call()
            .map_err(|e| anyhow::anyhow!("download failed for {}: {e}", file.url))?;
        let total = response
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|&n| n > 0);

        let mut reader = response.into_body().into_reader();
        let mut out = File::create(&tmp)?;
        let mut buf = [0u8; 64 * 1024];
        let mut downloaded: u64 = 0;
        let started = Instant::now();
        let mut last_draw = Instant::now() - Duration::from_secs(1);
        let mut last_logged_pct: u64 = 0;
        let mut last_log_time = started;

        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
            downloaded += n as u64;

            let elapsed = started.elapsed();
            if use_tty {
                if last_draw.elapsed() >= Duration::from_millis(120) {
                    let line = format_progress_line(file.filename, downloaded, total, elapsed);
                    let mut stdout = io::stdout().lock();
                    let _ = write!(stdout, "\r\x1b[2K{line}");
                    let _ = stdout.flush();
                    last_draw = Instant::now();
                }
            } else if let Some(total_bytes) = total {
                let pct = downloaded.saturating_mul(100) / total_bytes;
                let bucket = (pct / 10) * 10;
                if bucket > last_logged_pct && bucket < 100 {
                    last_logged_pct = bucket;
                    let rate = bytes_per_sec(downloaded, elapsed);
                    info!(
                        model = spec.id,
                        file = file.filename,
                        progress = format!("{pct}%"),
                        downloaded = %format_bytes(downloaded),
                        total = %format_bytes(total_bytes),
                        speed = %format!("{}/s", format_bytes(rate as u64)),
                        "downloading model file"
                    );
                }
            } else if last_log_time.elapsed() >= Duration::from_secs(30) {
                last_log_time = Instant::now();
                let rate = bytes_per_sec(downloaded, elapsed);
                info!(
                    model = spec.id,
                    file = file.filename,
                    downloaded = %format_bytes(downloaded),
                    speed = %format!("{}/s", format_bytes(rate as u64)),
                    "downloading model file"
                );
            }
        }

        out.flush()?;
        drop(out);
        fs::rename(&tmp, &dest)?;

        let elapsed = started.elapsed();
        if use_tty {
            let mut stdout = io::stdout().lock();
            let _ = writeln!(
                stdout,
                "\r\x1b[2K  ✓ {} ({} in {})",
                file.filename,
                format_bytes(downloaded),
                format_duration(elapsed)
            );
            let _ = stdout.flush();
        } else {
            info!(
                model = spec.id,
                file = file.filename,
                size = %format_bytes(downloaded),
                elapsed = %format_duration(elapsed),
                "downloaded model file"
            );
        }
    }

    Ok(dir)
}

fn bytes_per_sec(downloaded: u64, elapsed: Duration) -> f64 {
    let secs = elapsed.as_secs_f64();
    if secs > 0.001 {
        downloaded as f64 / secs
    } else {
        0.0
    }
}

/// Renders a single-line terminal progress bar (with ETA when `total` is known).
pub fn format_progress_line(
    filename: &str,
    downloaded: u64,
    total: Option<u64>,
    elapsed: Duration,
) -> String {
    let rate = bytes_per_sec(downloaded, elapsed);
    let speed = format!("{}/s", format_bytes(rate as u64));

    if let Some(total_bytes) = total.filter(|&t| t > 0) {
        let ratio = (downloaded as f64 / total_bytes as f64).clamp(0.0, 1.0);
        let pct = ratio * 100.0;
        let bar_width = 24usize;
        let filled = (ratio * bar_width as f64).round() as usize;
        let empty = bar_width.saturating_sub(filled);
        let bar = format!("{}{}", "█".repeat(filled), "░".repeat(empty));
        let eta = if rate > 1.0 && total_bytes > downloaded {
            let rem = (total_bytes - downloaded) as f64 / rate;
            format_duration(Duration::from_secs_f64(rem))
        } else {
            "0s".to_owned()
        };
        format!(
            "  {filename} [{bar}] {pct:5.1}%  {} / {}  {speed}  ETA {eta}",
            format_bytes(downloaded),
            format_bytes(total_bytes)
        )
    } else {
        format!(
            "  {filename}  {}  {speed}  elapsed {}",
            format_bytes(downloaded),
            format_duration(elapsed)
        )
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

pub fn format_duration(d: Duration) -> String {
    let total_secs = d.as_secs();
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    if hours > 0 {
        format!("{hours}h{mins:02}m{secs:02}s")
    } else if mins > 0 {
        format!("{mins}m{secs:02}s")
    } else {
        format!("{secs}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_bytes_and_durations() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KiB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MiB");
        assert_eq!(format_bytes(2 * 1024 * 1024 * 1024), "2.00 GiB");

        assert_eq!(format_duration(Duration::from_secs(7)), "7s");
        assert_eq!(format_duration(Duration::from_secs(125)), "2m05s");
        assert_eq!(format_duration(Duration::from_secs(3725)), "1h02m05s");
    }

    #[test]
    fn formats_progress_bar_with_and_without_total() {
        let with_total = format_progress_line(
            "encoder.onnx",
            50 * 1024 * 1024,
            Some(100 * 1024 * 1024),
            Duration::from_secs(25),
        );
        assert!(with_total.contains("encoder.onnx"));
        assert!(with_total.contains("50.0%"));
        assert!(with_total.contains("50.0 MiB / 100.0 MiB"));
        assert!(with_total.contains("ETA 25s"));

        let without_total = format_progress_line(
            "encoder.onnx",
            10 * 1024 * 1024,
            None,
            Duration::from_secs(5),
        );
        assert!(without_total.contains("10.0 MiB"));
        assert!(without_total.contains("elapsed 5s"));
        assert!(!without_total.contains("ETA"));
    }
}
