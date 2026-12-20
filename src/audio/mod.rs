pub mod pipewire;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use thiserror::Error;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

#[derive(Debug, Error)]
pub enum AudioError {
    #[error("the mic didn't start in time")]
    TimedOut,
    #[error("the mic is still stuck from the last try")]
    StillStuck,
    #[error("audio capture failed: {0}")]
    Failed(String),
}

/// Callback receiving 16 kHz mono f32 chunks while recording.
pub type AudioChunkCallback = Arc<dyn Fn(&[f32]) + Send + Sync>;
/// Callback receiving normalized mic level `0.0..=1.0`.
pub type LevelCallback = Arc<dyn Fn(f32) + Send + Sync>;

/// Audio capture backend trait.
/// Implementations must create a fresh stream per recording so device swaps work seamlessly.
#[async_trait]
pub trait AudioCapture: Send + Sync {
    async fn start(
        &self,
        on_chunk: AudioChunkCallback,
        on_level: LevelCallback,
    ) -> Result<(), AudioError>;

    /// Stops capture and returns all recorded 16 kHz mono f32 samples.
    async fn stop(&self) -> Vec<f32>;
}

/// Optional start/stop/cancel sound cues.
pub trait SoundPlayer: Send + Sync {
    fn play_start(&self);
    fn play_stop(&self);
    fn play_cancel(&self);
}

#[derive(Debug, Default)]
pub struct NoopSoundPlayer;

impl SoundPlayer for NoopSoundPlayer {
    fn play_start(&self) {}
    fn play_stop(&self) {}
    fn play_cancel(&self) {}
}

/// Output volume backend used by `AudioDucker` (implemented via `wpctl` on PipeWire).
#[async_trait]
pub trait VolumeBackend: Send + Sync {
    /// Returns the default output sink volume in `0.0..=1.0`, or `None` if unavailable.
    async fn get_volume(&self) -> Option<f32>;
    /// Sets the default output sink volume in `0.0..=1.0`.
    async fn set_volume(&self, volume: f32) -> Result<(), String>;
}

/// Active playback stream (sink-input) entry returned by `StreamVolumeBackend`.
#[derive(Debug, Clone, PartialEq)]
pub struct StreamInfo {
    pub id: u32,
    /// Linear volume in `0.0..=1.5` (1.0 = 100%).
    pub volume: f32,
}

/// Per-stream output volume backend (implemented via `pactl` on PipeWire/Pulse).
/// Adjusting playback streams instead of the master sink avoids triggering desktop volume OSDs.
#[async_trait]
pub trait StreamVolumeBackend: Send + Sync {
    async fn list_streams(&self) -> Vec<StreamInfo>;
    async fn get_stream_volume(&self, id: u32) -> Option<f32>;
    async fn set_stream_volume(&self, id: u32, volume: f32) -> Result<(), String>;
}

enum DuckBackend {
    Sink(Arc<dyn VolumeBackend>),
    Streams(Arc<dyn StreamVolumeBackend>),
}

struct DuckState {
    /// Master-sink state when using `DuckBackend::Sink`.
    original: Option<f32>,
    last_set: Option<f32>,
    /// Per-stream state (`id -> (original, last_set)`) when using `DuckBackend::Streams`.
    streams: HashMap<u32, (f32, f32)>,
    fade_task: Option<JoinHandle<()>>,
}

/// Lowers output volume while recording and fades it back when finished,
/// mirroring `AudioDucker` in `AudioDevices.swift`:
/// - In `Streams` mode (default), ducks active playback streams so desktop volume OSDs stay silent.
/// - In `Sink` mode, ducks the default output sink via `wpctl`.
/// - Ignores near-zero initial volumes (`<= 0.01`).
/// - Leaves volume alone if the user changed it manually while ducked (`|now - last_set| >= 0.02`).
/// - Supports immediate restore on daemon exit/signal.
#[derive(Clone)]
pub struct AudioDucker {
    backend: Arc<DuckBackend>,
    state: Arc<Mutex<DuckState>>,
    step_delay: Duration,
    steps: usize,
}

impl AudioDucker {
    pub fn new(backend: Arc<dyn VolumeBackend>) -> Self {
        Self::with_timing(backend, Duration::from_millis(25), 8)
    }

    pub fn with_timing(
        backend: Arc<dyn VolumeBackend>,
        step_delay: Duration,
        steps: usize,
    ) -> Self {
        Self {
            backend: Arc::new(DuckBackend::Sink(backend)),
            state: Arc::new(Mutex::new(DuckState {
                original: None,
                last_set: None,
                streams: HashMap::new(),
                fade_task: None,
            })),
            step_delay,
            steps: steps.max(1),
        }
    }

    pub fn new_streams(backend: Arc<dyn StreamVolumeBackend>) -> Self {
        Self::with_streams_timing(backend, Duration::from_millis(25), 4)
    }

    pub fn with_streams_timing(
        backend: Arc<dyn StreamVolumeBackend>,
        step_delay: Duration,
        steps: usize,
    ) -> Self {
        Self {
            backend: Arc::new(DuckBackend::Streams(backend)),
            state: Arc::new(Mutex::new(DuckState {
                original: None,
                last_set: None,
                streams: HashMap::new(),
                fade_task: None,
            })),
            step_delay,
            steps: steps.max(1),
        }
    }

    /// Fades output volume to `fraction` (e.g. `0.2` for 20%) of its current level.
    pub async fn duck(&self, fraction: f32) {
        let fraction = fraction.clamp(0.0, 1.0);
        match self.backend.as_ref() {
            DuckBackend::Sink(backend) => self.duck_sink(backend.clone(), fraction).await,
            DuckBackend::Streams(backend) => self.duck_streams(backend.clone(), fraction).await,
        }
    }

    async fn duck_sink(&self, backend: Arc<dyn VolumeBackend>, fraction: f32) {
        let now = match backend.get_volume().await {
            Some(v) if v > 0.01 => v,
            _ => return,
        };

        let mut st = self.state.lock().await;
        if st.original.is_some() {
            return;
        }
        if let Some(task) = st.fade_task.take() {
            task.abort();
        }
        st.original = Some(now);
        st.last_set = Some(now);

        let target = (now * fraction).clamp(0.0, 1.0);
        let state = self.state.clone();
        let steps = self.steps;
        let step_delay = self.step_delay;

        st.fade_task = Some(tokio::spawn(async move {
            for i in 1..=steps {
                let v = now + (target - now) * (i as f32 / steps as f32);
                if backend.set_volume(v).await.is_ok() {
                    let actual = backend.get_volume().await.unwrap_or(v);
                    let mut guard = state.lock().await;
                    if guard.original.is_none() {
                        return;
                    }
                    guard.last_set = Some(actual);
                }
                if i < steps && !step_delay.is_zero() {
                    tokio::time::sleep(step_delay).await;
                }
            }
        }));
    }

    async fn duck_streams(&self, backend: Arc<dyn StreamVolumeBackend>, fraction: f32) {
        {
            let st = self.state.lock().await;
            if !st.streams.is_empty() {
                return;
            }
        }
        let candidates: Vec<StreamInfo> = backend
            .list_streams()
            .await
            .into_iter()
            .filter(|s| s.volume > 0.01)
            .collect();
        if candidates.is_empty() {
            return;
        }

        let mut st = self.state.lock().await;
        if !st.streams.is_empty() {
            return;
        }
        if let Some(task) = st.fade_task.take() {
            task.abort();
        }
        for s in &candidates {
            st.streams.insert(s.id, (s.volume, s.volume));
        }

        let state = self.state.clone();
        let steps = self.steps;
        let step_delay = self.step_delay;

        st.fade_task = Some(tokio::spawn(async move {
            for i in 1..=steps {
                let t = i as f32 / steps as f32;
                for s in &candidates {
                    let target = (s.volume * fraction).clamp(0.0, 1.5);
                    let v = s.volume + (target - s.volume) * t;
                    if backend.set_stream_volume(s.id, v).await.is_ok() {
                        let actual = backend.get_stream_volume(s.id).await.unwrap_or(v);
                        let mut guard = state.lock().await;
                        if let Some(entry) = guard.streams.get_mut(&s.id) {
                            entry.1 = actual;
                        } else {
                            return;
                        }
                    }
                }
                if i < steps && !step_delay.is_zero() {
                    tokio::time::sleep(step_delay).await;
                }
            }
        }));
    }

    /// Waits for any active fade step to settle (useful in deterministic tests).
    pub async fn wait_for_fade(&self) {
        let handle = {
            let mut st = self.state.lock().await;
            st.fade_task.take()
        };
        if let Some(h) = handle {
            let _ = h.await;
        }
    }

    /// Restores the original volume(s) unless adjusted manually while ducked.
    pub async fn restore(&self, immediately: bool) {
        match self.backend.as_ref() {
            DuckBackend::Sink(backend) => self.restore_sink(backend.clone(), immediately).await,
            DuckBackend::Streams(backend) => {
                self.restore_streams(backend.clone(), immediately).await
            }
        }
    }

    async fn restore_sink(&self, backend: Arc<dyn VolumeBackend>, immediately: bool) {
        let (original, last_set, prev_task) = {
            let mut st = self.state.lock().await;
            let orig = st.original.take();
            let last = st.last_set.take();
            let task = st.fade_task.take();
            (orig, last, task)
        };

        if let Some(task) = prev_task {
            task.abort();
        }

        let (Some(original), Some(last_set)) = (original, last_set) else {
            return;
        };

        let Some(now) = backend.get_volume().await else {
            return;
        };
        if (now - last_set).abs() >= 0.02 {
            // User changed the volume manually while ducked — respect their change.
            return;
        }

        if immediately || self.step_delay.is_zero() {
            let _ = backend.set_volume(original).await;
            return;
        }

        let steps = self.steps;
        let step_delay = self.step_delay;
        let handle = tokio::spawn(async move {
            for i in 1..=steps {
                let v = now + (original - now) * (i as f32 / steps as f32);
                let _ = backend.set_volume(v).await;
                if i < steps && !step_delay.is_zero() {
                    tokio::time::sleep(step_delay).await;
                }
            }
        });

        let mut st = self.state.lock().await;
        st.fade_task = Some(handle);
    }

    async fn restore_streams(&self, backend: Arc<dyn StreamVolumeBackend>, immediately: bool) {
        let (saved, prev_task) = {
            let mut st = self.state.lock().await;
            let saved = std::mem::take(&mut st.streams);
            let task = st.fade_task.take();
            (saved, task)
        };

        if let Some(task) = prev_task {
            task.abort();
        }
        if saved.is_empty() {
            return;
        }

        let mut to_restore = Vec::with_capacity(saved.len());
        for (id, (original, last_set)) in saved {
            let Some(now) = backend.get_stream_volume(id).await else {
                continue;
            };
            if (now - last_set).abs() >= 0.02 {
                // User changed this stream's volume manually while ducked — leave it alone.
                continue;
            }
            to_restore.push((id, now, original));
        }
        if to_restore.is_empty() {
            return;
        }

        if immediately || self.step_delay.is_zero() {
            for (id, _, original) in to_restore {
                let _ = backend.set_stream_volume(id, original).await;
            }
            return;
        }

        let steps = self.steps;
        let step_delay = self.step_delay;
        let handle = tokio::spawn(async move {
            for i in 1..=steps {
                let t = i as f32 / steps as f32;
                for &(id, now, original) in &to_restore {
                    let v = now + (original - now) * t;
                    let _ = backend.set_stream_volume(id, v).await;
                }
                if i < steps && !step_delay.is_zero() {
                    tokio::time::sleep(step_delay).await;
                }
            }
        });

        let mut st = self.state.lock().await;
        st.fade_task = Some(handle);
    }
}
