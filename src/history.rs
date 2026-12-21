use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::SAMPLE_RATE;

#[derive(Debug, Error)]
pub enum HistoryError {
    #[error("history I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("history JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("WAV encode error: {0}")]
    Wav(#[from] hound::Error),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub at: String,
    pub seconds: f64,
    pub engine: String,
    pub text: String,
    #[serde(default)]
    pub live: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<String>,
}

impl HistoryEntry {
    pub fn new(
        text: impl Into<String>,
        engine: impl Into<String>,
        live: impl Into<String>,
        seconds: f64,
        audio: Option<String>,
    ) -> Self {
        Self::with_timestamp(Utc::now(), text, engine, live, seconds, audio)
    }

    pub fn with_timestamp(
        at: DateTime<Utc>,
        text: impl Into<String>,
        engine: impl Into<String>,
        live: impl Into<String>,
        seconds: f64,
        audio: Option<String>,
    ) -> Self {
        Self {
            at: at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            seconds: (seconds * 10.0).round() / 10.0,
            engine: engine.into(),
            text: text.into(),
            live: live.into(),
            audio,
        }
    }
}

/// Manages `~/.local/share/dictate/history.jsonl` and optional `audio/*.wav`.
#[derive(Debug, Clone)]
pub struct HistoryStore {
    data_dir: PathBuf,
    history_file: PathBuf,
    audio_dir: PathBuf,
}

impl HistoryStore {
    pub fn new(data_dir: PathBuf) -> Self {
        let history_file = data_dir.join("history.jsonl");
        let audio_dir = data_dir.join("audio");
        Self {
            data_dir,
            history_file,
            audio_dir,
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn history_file(&self) -> &Path {
        &self.history_file
    }

    pub fn audio_dir(&self) -> &Path {
        &self.audio_dir
    }

    pub fn audio_path(&self, rel: &str) -> PathBuf {
        self.data_dir.join(rel)
    }

    /// Saves 16 kHz mono f32 samples as a WAV under `audio/` and returns the relative path.
    pub fn save_audio(&self, samples: &[f32]) -> Result<String, HistoryError> {
        self.save_audio_at(samples, Utc::now())
    }

    pub fn save_audio_at(
        &self,
        samples: &[f32],
        at: DateTime<Utc>,
    ) -> Result<String, HistoryError> {
        fs::create_dir_all(&self.audio_dir)?;
        let stem = at.format("%Y%m%dT%H%M%S%.3fZ");
        let rel = format!("audio/{stem}.wav");
        let path = self.data_dir.join(&rel);
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: SAMPLE_RATE,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut writer = hound::WavWriter::create(&path, spec)?;
        for &s in samples {
            writer.write_sample(s)?;
        }
        writer.finalize()?;
        Ok(rel)
    }

    pub fn append(&self, entry: &HistoryEntry) -> Result<(), HistoryError> {
        if let Some(parent) = self.history_file.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut line = serde_json::to_vec(entry)?;
        line.push(b'\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.history_file)?;
        file.write_all(&line)?;
        Ok(())
    }

    /// Loads entries, newest first (matching `History.swift`).
    pub fn load(&self) -> Result<Vec<HistoryEntry>, HistoryError> {
        if !self.history_file.exists() {
            return Ok(Vec::new());
        }
        let content = fs::read_to_string(&self.history_file)?;
        let mut entries: Vec<HistoryEntry> = content
            .lines()
            .filter_map(|line| {
                let line = line.trim();
                if line.is_empty() {
                    return None;
                }
                serde_json::from_str::<HistoryEntry>(line).ok()
            })
            .collect();
        entries.reverse();
        Ok(entries)
    }

    /// Removes entries whose `at` timestamp is in `ids`, and deletes their WAV files.
    pub fn remove(&self, ids: &[String]) -> Result<(), HistoryError> {
        if !self.history_file.exists() || ids.is_empty() {
            return Ok(());
        }
        let content = fs::read_to_string(&self.history_file)?;
        let mut kept: Vec<&str> = Vec::new();
        for line in content.lines() {
            if let Ok(entry) = serde_json::from_str::<HistoryEntry>(line)
                && ids.iter().any(|id| id == &entry.at)
            {
                if let Some(rel) = &entry.audio {
                    let _ = fs::remove_file(self.audio_path(rel));
                }
                continue;
            }
            if !line.trim().is_empty() {
                kept.push(line);
            }
        }
        let mut out = kept.join("\n");
        if !out.is_empty() {
            out.push('\n');
        }
        // Atomic replace via sibling temp file.
        let tmp = self.history_file.with_extension("jsonl.tmp");
        fs::write(&tmp, out)?;
        fs::rename(tmp, &self.history_file)?;
        Ok(())
    }

    /// Prunes WAV recordings older than `keeping_days` (transcripts are preserved).
    /// - `keeping_days < 0` (e.g. `-1`): keep all audio files forever.
    /// - `keeping_days == 0`: remove all audio files.
    /// - `keeping_days > 0`: remove audio files whose modified time is older than `now - days`.
    pub fn prune_audio(&self, keeping_days: i32) -> Result<usize, HistoryError> {
        self.prune_audio_at(keeping_days, SystemTime::now())
    }

    pub fn prune_audio_at(
        &self,
        keeping_days: i32,
        now: SystemTime,
    ) -> Result<usize, HistoryError> {
        if keeping_days < 0 || !self.audio_dir.exists() {
            return Ok(0);
        }
        let cutoff = if keeping_days == 0 {
            None
        } else {
            now.checked_sub(Duration::from_secs(keeping_days as u64 * 86_400))
        };

        let mut removed = 0;
        for entry in fs::read_dir(&self.audio_dir)? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let should_remove = match cutoff {
                None => true,
                Some(cutoff_time) => {
                    let modified = entry
                        .metadata()
                        .and_then(|m| m.modified())
                        .unwrap_or(SystemTime::UNIX_EPOCH);
                    modified < cutoff_time
                }
            };
            if should_remove && fs::remove_file(&path).is_ok() {
                removed += 1;
            }
        }
        Ok(removed)
    }

    pub fn latest_text(&self) -> Option<String> {
        self.load().ok()?.into_iter().next().map(|e| e.text)
    }
}
