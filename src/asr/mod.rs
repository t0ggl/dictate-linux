pub mod cohere;
pub mod models;
pub mod parakeet;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use thiserror::Error;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::speech_gate::SpeechGate;

#[derive(Debug, Error)]
pub enum AsrError {
    #[error("model not loaded")]
    NotLoaded,
    #[error("missing model files in {0}")]
    MissingModel(String),
    #[error("ASR engine error: {0}")]
    Engine(String),
}

/// Callback receiving `(settled_text, volatile_text)` for the live overlay.
pub type TranscriptCallback = Arc<dyn Fn(String, String) + Send + Sync>;

/// Streaming live ASR engine trait (e.g. Nemotron 0.6B 560 ms).
#[async_trait]
pub trait LiveAsrEngine: Send + Sync {
    async fn is_ready(&self) -> bool;
    async fn begin(&self, on_change: TranscriptCallback);
    fn feed(&self, samples: &[f32]);
    async fn finish(&self) -> String;
    async fn cancel(&self);
    async fn unload(&self);
}

/// Offline final-pass ASR engine trait (e.g. Parakeet TDT 0.6B v2/v3).
#[async_trait]
pub trait FinalAsrEngine: Send + Sync {
    fn engine_id(&self) -> &str;
    async fn is_ready(&self) -> bool;
    /// Loads the model if it is not already loaded.
    async fn ensure_loaded(&self) -> Result<(), AsrError> {
        Ok(())
    }
    /// Transcribes a complete 16 kHz mono f32 buffer.
    async fn transcribe(&self, samples: &[f32]) -> Result<String, AsrError>;
    /// Optional quick peek over the first ~2.5 s for early words.
    async fn peek(&self, samples: &[f32]) -> Result<String, AsrError> {
        self.transcribe(samples).await
    }
    async fn unload(&self);
}

/// Wraps a main streaming `LiveAsrEngine` with a fast early-word bridge (matching `BridgedLive.swift`).
///
/// The bridge's output is emitted as `volatile` text until the main engine produces at least as
/// many words (and is non-empty), at which point the bridge is cleanly cancelled and silenced so
/// stale text can never leak into this or the next recording.
pub struct BridgedLiveEngine {
    main: Arc<dyn LiveAsrEngine>,
    bridge: Arc<dyn LiveAsrEngine>,
    bridge_enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    state: Arc<Mutex<BridgeState>>,
    bridge_stop: Arc<tokio::sync::Mutex<Option<JoinHandle<()>>>>,
}

struct BridgeState {
    main_text: String,
    bridge_text: String,
    handed_over: bool,
    generation: u64,
}

impl BridgedLiveEngine {
    pub fn new(
        main: Arc<dyn LiveAsrEngine>,
        bridge: Arc<dyn LiveAsrEngine>,
        bridge_enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        Self {
            main,
            bridge,
            bridge_enabled,
            state: Arc::new(Mutex::new(BridgeState {
                main_text: String::new(),
                bridge_text: String::new(),
                handed_over: false,
                generation: 0,
            })),
            bridge_stop: Arc::new(tokio::sync::Mutex::new(None)),
        }
    }

    async fn stop_bridge(&self) {
        let needs_cancel = {
            let mut st = self.state.lock().unwrap();
            if !st.handed_over {
                st.handed_over = true;
                true
            } else {
                false
            }
        };
        if needs_cancel {
            let bridge = self.bridge.clone();
            let mut stop_slot = self.bridge_stop.lock().await;
            *stop_slot = Some(tokio::spawn(async move {
                bridge.cancel().await;
            }));
        }
        let handle = self.bridge_stop.lock().await.take();
        if let Some(h) = handle {
            let _ = h.await;
        }
    }
}

#[async_trait]
impl LiveAsrEngine for BridgedLiveEngine {
    async fn is_ready(&self) -> bool {
        self.main.is_ready().await
    }

    async fn begin(&self, on_change: TranscriptCallback) {
        // Ensure any previous bridge stop finished before beginning a new session.
        let prev = self.bridge_stop.lock().await.take();
        if let Some(h) = prev {
            let _ = h.await;
        }

        let enable_bridge = (self.bridge_enabled)();
        let generation = {
            let mut st = self.state.lock().unwrap();
            st.generation += 1;
            st.main_text.clear();
            st.bridge_text.clear();
            st.handed_over = !enable_bridge;
            st.generation
        };

        let main_state = self.state.clone();
        let main_on_change = on_change.clone();
        let main_bridge = self.bridge.clone();
        let main_stop_slot = self.bridge_stop.clone();

        let main_cb: TranscriptCallback = Arc::new(move |settled: String, volatile: String| {
            let (should_emit, should_hand_over) = {
                let mut st = main_state.lock().unwrap();
                if st.generation != generation {
                    return;
                }
                st.main_text = format!("{settled}{volatile}");
                let mut handover = false;
                if !st.handed_over
                    && !st.main_text.is_empty()
                    && word_count(&st.main_text) >= word_count(&st.bridge_text)
                {
                    st.handed_over = true;
                    handover = true;
                }
                (st.handed_over, handover)
            };

            if should_hand_over {
                let bridge = main_bridge.clone();
                let stop_slot = main_stop_slot.clone();
                tokio::spawn(async move {
                    let h = tokio::spawn(async move {
                        bridge.cancel().await;
                    });
                    if let Ok(mut slot) = stop_slot.try_lock() {
                        *slot = Some(h);
                    }
                });
            }

            if should_emit {
                main_on_change(settled, volatile);
            }
        });

        self.main.begin(main_cb).await;

        if enable_bridge {
            let b_state = self.state.clone();
            let b_on_change = on_change;
            let bridge_cb: TranscriptCallback =
                Arc::new(move |settled: String, volatile: String| {
                    let text = {
                        let mut st = b_state.lock().unwrap();
                        if st.generation != generation || st.handed_over {
                            return;
                        }
                        let combined = format!("{settled}{volatile}");
                        st.bridge_text = combined.clone();
                        combined
                    };
                    // Early peek text always goes into the volatile slot.
                    b_on_change(String::new(), text);
                });
            self.bridge.begin(bridge_cb).await;
        }
    }

    fn feed(&self, samples: &[f32]) {
        self.main.feed(samples);
        let handed_over = self.state.lock().unwrap().handed_over;
        if !handed_over {
            self.bridge.feed(samples);
        }
    }

    async fn finish(&self) -> String {
        self.stop_bridge().await;
        self.main.finish().await
    }

    async fn cancel(&self) {
        self.stop_bridge().await;
        self.main.cancel().await;
    }

    async fn unload(&self) {
        self.stop_bridge().await;
        self.main.unload().await;
    }
}

/// Re-runs the final-pass model periodically over the first `window_secs` of talking,
/// gated by `SpeechGate` (onset detection, filler rejection, Latin-only filter).
pub struct PeekLiveEngine {
    final_engine: Arc<dyn FinalAsrEngine>,
    window_secs: f64,
    interval: Duration,
    samples: Arc<Mutex<Vec<f32>>>,
    cancelled: Arc<AtomicBool>,
    stop_notify: Arc<Notify>,
    loop_task: tokio::sync::Mutex<Option<JoinHandle<()>>>,
}

impl PeekLiveEngine {
    pub fn new(final_engine: Arc<dyn FinalAsrEngine>) -> Self {
        Self::with_timing(final_engine, 2.5, Duration::from_millis(100))
    }

    pub fn with_timing(
        final_engine: Arc<dyn FinalAsrEngine>,
        window_secs: f64,
        interval: Duration,
    ) -> Self {
        Self {
            final_engine,
            window_secs,
            interval,
            samples: Arc::new(Mutex::new(Vec::new())),
            cancelled: Arc::new(AtomicBool::new(false)),
            stop_notify: Arc::new(Notify::new()),
            loop_task: tokio::sync::Mutex::new(None),
        }
    }
}

#[async_trait]
impl LiveAsrEngine for PeekLiveEngine {
    async fn is_ready(&self) -> bool {
        self.final_engine.is_ready().await
    }

    async fn begin(&self, on_change: TranscriptCallback) {
        self.cancel().await;
        self.samples.lock().unwrap().clear();
        self.cancelled.store(false, Ordering::SeqCst);

        let engine = self.final_engine.clone();
        let samples_arc = self.samples.clone();
        let cancelled = self.cancelled.clone();
        let notify = self.stop_notify.clone();
        let window_secs = self.window_secs;
        let interval = self.interval;

        let handle = tokio::spawn(async move {
            let mut seen = 0usize;
            let mut last = String::new();
            while !cancelled.load(Ordering::SeqCst) {
                tokio::select! {
                    _ = tokio::time::sleep(interval) => {}
                    _ = notify.notified() => break,
                }
                if cancelled.load(Ordering::SeqCst) {
                    break;
                }
                let snapshot = samples_arc.lock().unwrap().clone();
                if snapshot.len() == seen {
                    continue;
                }
                let Some(speech) = SpeechGate::onset(&snapshot, SpeechGate::DEFAULT_THRESHOLD)
                else {
                    continue;
                };
                // Wait for at least 150 ms of speech past onset before peeking.
                if snapshot.len() < speech + 16_000 * 15 / 100 {
                    continue;
                }
                seen = snapshot.len();
                let Ok(text) = engine.peek(&snapshot).await else {
                    continue;
                };
                if cancelled.load(Ordering::SeqCst) {
                    break;
                }
                let trimmed = text.trim();
                if trimmed.is_empty()
                    || SpeechGate::only_fillers(trimmed)
                    || !SpeechGate::is_latin(trimmed)
                {
                    continue;
                }
                if trimmed != last {
                    last = trimmed.to_owned();
                    on_change(last.clone(), String::new());
                }
                if (snapshot.len() - speech) as f64 / 16_000.0 >= window_secs {
                    break;
                }
            }
        });

        *self.loop_task.lock().await = Some(handle);
    }

    fn feed(&self, chunk: &[f32]) {
        if !self.cancelled.load(Ordering::Relaxed) {
            self.samples.lock().unwrap().extend_from_slice(chunk);
        }
    }

    async fn finish(&self) -> String {
        self.cancelled.store(true, Ordering::SeqCst);
        self.stop_notify.notify_waiters();
        if let Some(handle) = self.loop_task.lock().await.take() {
            let _ = handle.await;
        }
        String::new()
    }

    async fn cancel(&self) {
        let _ = self.finish().await;
    }

    async fn unload(&self) {
        self.cancel().await;
    }
}

fn word_count(s: &str) -> usize {
    s.split_whitespace().count()
}
