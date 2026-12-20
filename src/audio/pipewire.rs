use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tracing::{debug, warn};

use crate::audio::{
    AudioCapture, AudioChunkCallback, AudioError, LevelCallback, SoundPlayer, StreamInfo,
    StreamVolumeBackend, VolumeBackend,
};
use crate::config::SAMPLE_RATE;

/// Fresh `pw-record` PipeWire stream per recording (16 kHz mono f32 raw PCM).
///
/// Mirrors `Recorder.swift`:
/// - Creates a fresh stream on every `start()` so newly connected/disconnected mics are picked up.
/// - Guards `start()` and `stop()` with a timeout (`timeout`, default 3 s) so a hung audio daemon
///   never wedges the app; if a teardown is overdue, `stuck` prevents queueing more attempts until
///   it exits.
pub struct PipeWireCapture {
    device: String,
    timeout: Duration,
    inner: Arc<Mutex<CaptureState>>,
    stuck: Arc<AtomicBool>,
}

struct CaptureState {
    child: Option<Child>,
    reader: Option<std::thread::JoinHandle<()>>,
    samples: Arc<Mutex<Vec<f32>>>,
    stop_flag: Arc<AtomicBool>,
}

impl PipeWireCapture {
    pub fn new(device: String, timeout: Duration) -> Self {
        Self {
            device,
            timeout,
            inner: Arc::new(Mutex::new(CaptureState {
                child: None,
                reader: None,
                samples: Arc::new(Mutex::new(Vec::new())),
                stop_flag: Arc::new(AtomicBool::new(false)),
            })),
            stuck: Arc::new(AtomicBool::new(false)),
        }
    }
}

#[async_trait]
impl AudioCapture for PipeWireCapture {
    async fn start(
        &self,
        on_chunk: AudioChunkCallback,
        on_level: LevelCallback,
    ) -> Result<(), AudioError> {
        if self.stuck.load(Ordering::SeqCst) {
            return Err(AudioError::StillStuck);
        }

        let device = self.device.clone();
        let inner = self.inner.clone();
        let stuck = self.stuck.clone();
        let timeout = self.timeout;

        let (tx, rx) = tokio::sync::oneshot::channel();
        let gave_up = Arc::new(AtomicBool::new(false));
        let gave_up_worker = gave_up.clone();

        std::thread::Builder::new()
            .name("dictate-pw-start".into())
            .spawn(move || {
                let res = spawn_pw_record(&device, &inner, on_chunk, on_level);
                let late = gave_up_worker.load(Ordering::SeqCst);
                if late {
                    warn!("pw-record start returned after timeout; tearing down");
                    teardown_capture(&inner);
                    stuck.store(false, Ordering::SeqCst);
                } else {
                    let _ = tx.send(res);
                }
            })
            .map_err(|e| AudioError::Failed(e.to_string()))?;

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(()))) => Ok(()),
            Ok(Ok(Err(e))) => Err(e),
            Ok(Err(_)) => Err(AudioError::Failed("capture start worker dropped".into())),
            Err(_) => {
                gave_up.store(true, Ordering::SeqCst);
                self.stuck.store(true, Ordering::SeqCst);
                Err(AudioError::TimedOut)
            }
        }
    }

    async fn stop(&self) -> Vec<f32> {
        let samples_arc = self.inner.lock().unwrap().samples.clone();
        if !self.stuck.load(Ordering::SeqCst) {
            let inner = self.inner.clone();
            let stuck = self.stuck.clone();
            let (tx, rx) = tokio::sync::oneshot::channel();

            let spawned = std::thread::Builder::new()
                .name("dictate-pw-stop".into())
                .spawn(move || {
                    teardown_capture(&inner);
                    stuck.store(false, Ordering::SeqCst);
                    let _ = tx.send(());
                });

            if spawned.is_ok() && tokio::time::timeout(self.timeout, rx).await.is_err() {
                warn!("pw-record stop timed out; marking recorder stuck until teardown finishes");
                self.stuck.store(true, Ordering::SeqCst);
            }
        }
        let out = samples_arc.lock().unwrap().clone();
        out
    }
}

fn spawn_pw_record(
    device: &str,
    inner: &Arc<Mutex<CaptureState>>,
    on_chunk: AudioChunkCallback,
    on_level: LevelCallback,
) -> Result<(), AudioError> {
    teardown_capture(inner);

    let mut cmd = Command::new("pw-record");
    cmd.args([
        "--raw",
        "--format",
        "f32",
        "--rate",
        &SAMPLE_RATE.to_string(),
        "--channels",
        "1",
        "--latency",
        "40ms",
    ]);
    if !device.trim().is_empty() {
        cmd.args(["--target", device.trim()]);
    }
    cmd.arg("-");
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut child = cmd
        .spawn()
        .map_err(|e| AudioError::Failed(format!("failed to spawn pw-record: {e}")))?;

    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| AudioError::Failed("pw-record stdout unavailable".into()))?;

    let samples = Arc::new(Mutex::new(Vec::with_capacity(SAMPLE_RATE as usize * 15)));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let reader_samples = samples.clone();
    let reader_stop = stop_flag.clone();

    let reader = std::thread::Builder::new()
        .name("dictate-pw-reader".into())
        .spawn(move || {
            // 640 f32 samples = 40 ms at 16 kHz = 2560 bytes.
            const FRAMES: usize = 640;
            let mut byte_buf = [0u8; FRAMES * 4];
            let mut carry = Vec::<u8>::new();
            let mut float_buf = Vec::<f32>::with_capacity(FRAMES);
            let mut heard_first = false;

            while !reader_stop.load(Ordering::Relaxed) {
                match stdout.read(&mut byte_buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        carry.extend_from_slice(&byte_buf[..n]);
                        let complete = carry.len() / 4;
                        if complete == 0 {
                            continue;
                        }
                        if !heard_first {
                            heard_first = true;
                            debug!("first PipeWire audio chunk received");
                        }
                        float_buf.clear();
                        for b in carry[..complete * 4].chunks_exact(4) {
                            let s = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                            float_buf.push(s);
                        }
                        carry.drain(..complete * 4);

                        reader_samples.lock().unwrap().extend_from_slice(&float_buf);
                        on_chunk(&float_buf);

                        let peak = float_buf.iter().fold(0.0f32, |m, &s| m.max(s.abs()));
                        on_level((peak * 3.0).min(1.0));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        })
        .map_err(|e| AudioError::Failed(e.to_string()))?;

    let mut st = inner.lock().unwrap();
    st.child = Some(child);
    st.reader = Some(reader);
    st.samples = samples;
    st.stop_flag = stop_flag;
    Ok(())
}

fn teardown_capture(inner: &Arc<Mutex<CaptureState>>) {
    let (mut child, reader, stop_flag) = {
        let mut st = inner.lock().unwrap();
        (st.child.take(), st.reader.take(), st.stop_flag.clone())
    };
    stop_flag.store(true, Ordering::SeqCst);
    if let Some(ref mut c) = child {
        // Send SIGTERM first so PipeWire releases the stream cleanly.
        unsafe {
            libc::kill(c.id() as libc::pid_t, libc::SIGTERM);
        }
        let deadline = std::time::Instant::now() + Duration::from_millis(800);
        loop {
            match c.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => {
                    let _ = c.kill();
                    let _ = c.wait();
                    break;
                }
            }
        }
    }
    if let Some(r) = reader {
        let _ = r.join();
    }
}

/// PipeWire output volume backend via `wpctl`.
#[derive(Debug, Default)]
pub struct WpctlVolumeBackend;

#[async_trait]
impl VolumeBackend for WpctlVolumeBackend {
    async fn get_volume(&self) -> Option<f32> {
        let output = tokio::time::timeout(
            Duration::from_millis(500),
            tokio::process::Command::new("wpctl")
                .args(["get-volume", "@DEFAULT_AUDIO_SINK@"])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .output(),
        )
        .await
        .ok()?
        .ok()?;
        if !output.status.success() {
            return None;
        }
        parse_wpctl_volume(&String::from_utf8_lossy(&output.stdout))
    }

    async fn set_volume(&self, volume: f32) -> Result<(), String> {
        let clamped = volume.clamp(0.0, 1.0);
        let status = tokio::time::timeout(
            Duration::from_millis(500),
            tokio::process::Command::new("wpctl")
                .args([
                    "set-volume",
                    "@DEFAULT_AUDIO_SINK@",
                    &format!("{clamped:.3}"),
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status(),
        )
        .await
        .map_err(|_| "wpctl set-volume timed out".to_owned())?
        .map_err(|e| format!("failed to run wpctl: {e}"))?;
        if !status.success() {
            return Err(format!("wpctl exited with {status}"));
        }
        Ok(())
    }
}

/// Parses output like `"Volume: 0.65"` or `"Volume: 0.65 [MUTED]"`.
pub fn parse_wpctl_volume(output: &str) -> Option<f32> {
    let after = output.split("Volume:").nth(1)?;
    let num = after.split_whitespace().next()?;
    let val: f32 = num.parse().ok()?;
    Some(val.clamp(0.0, 1.5))
}

/// Per-stream output volume backend via `pactl --format=json list sink-inputs`.
///
/// Ducking individual playback streams instead of `@DEFAULT_AUDIO_SINK@` avoids triggering
/// desktop shell volume OSDs (e.g. DMS, SwayOSD, KDE OSD) and leaves event/notification cues
/// and `dictate`'s own start/stop chimes untouched.
#[derive(Debug, Default)]
pub struct PactlStreamVolumeBackend;

#[async_trait]
impl StreamVolumeBackend for PactlStreamVolumeBackend {
    async fn list_streams(&self) -> Vec<StreamInfo> {
        let output = tokio::time::timeout(
            Duration::from_millis(500),
            tokio::process::Command::new("pactl")
                .args(["--format=json", "list", "sink-inputs"])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .output(),
        )
        .await;
        let Ok(Ok(output)) = output else {
            return Vec::new();
        };
        if !output.status.success() {
            return Vec::new();
        }
        parse_pactl_sink_inputs(&String::from_utf8_lossy(&output.stdout))
    }

    async fn get_stream_volume(&self, id: u32) -> Option<f32> {
        self.list_streams()
            .await
            .into_iter()
            .find(|s| s.id == id)
            .map(|s| s.volume)
    }

    async fn set_stream_volume(&self, id: u32, volume: f32) -> Result<(), String> {
        let pct = (volume.clamp(0.0, 1.5) * 100.0).round() as u32;
        let status = tokio::time::timeout(
            Duration::from_millis(500),
            tokio::process::Command::new("pactl")
                .args(["set-sink-input-volume", &id.to_string(), &format!("{pct}%")])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status(),
        )
        .await
        .map_err(|_| "pactl set-sink-input-volume timed out".to_owned())?
        .map_err(|e| format!("failed to run pactl: {e}"))?;
        if !status.success() {
            return Err(format!("pactl exited with {status}"));
        }
        Ok(())
    }
}

/// Parses `pactl --format=json list sink-inputs`, skipping event sounds and `pw-play`/`dictate` cues.
pub fn parse_pactl_sink_inputs(json: &str) -> Vec<StreamInfo> {
    let Ok(items) = serde_json::from_str::<Vec<serde_json::Value>>(json) else {
        return Vec::new();
    };
    items
        .into_iter()
        .filter_map(|item| {
            let id = item.get("index")?.as_u64()? as u32;
            let props = item.get("properties");
            if let Some(p) = props {
                let role = p
                    .get("media.role")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if role == "event" {
                    return None;
                }
                let app = p
                    .get("application.name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let node = p
                    .get("node.name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if app.contains("pw-play")
                    || app.contains("dictate")
                    || node.contains("pw-play")
                    || node.contains("dictate")
                {
                    return None;
                }
            }
            let volume = parse_pactl_volume_map(item.get("volume")?)?;
            Some(StreamInfo { id, volume })
        })
        .collect()
}

fn parse_pactl_volume_map(vol: &serde_json::Value) -> Option<f32> {
    let map = vol.as_object()?;
    let mut sum = 0.0f32;
    let mut count = 0usize;
    for ch in map.values() {
        if let Some(raw) = ch.get("value").and_then(|v| v.as_u64()) {
            // PA_VOLUME_NORM = 65536
            sum += raw as f32 / 65_536.0;
            count += 1;
        }
    }
    if count == 0 {
        return None;
    }
    Some((sum / count as f32).clamp(0.0, 1.5))
}

/// Subtle sound cues played via `pw-play` using freedesktop stereo sounds when present.
#[derive(Debug, Default)]
pub struct PwPlaySoundPlayer;

impl PwPlaySoundPlayer {
    fn play(candidates: &[&str], volume: f32) {
        let Some(path) = candidates
            .iter()
            .find(|p| std::path::Path::new(p).exists())
            .copied()
        else {
            return;
        };
        let path = path.to_owned();
        let vol = format!("{volume:.2}");
        std::thread::spawn(move || {
            let _ = Command::new("pw-play")
                .args(["--volume", &vol, &path])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        });
    }
}

impl SoundPlayer for PwPlaySoundPlayer {
    fn play_start(&self) {
        Self::play(
            &[
                "/usr/share/sounds/freedesktop/stereo/message-new-instant.oga",
                "/usr/share/sounds/freedesktop/stereo/bell.oga",
            ],
            0.30,
        );
    }

    fn play_stop(&self) {
        Self::play(
            &[
                "/usr/share/sounds/freedesktop/stereo/complete.oga",
                "/usr/share/sounds/freedesktop/stereo/message.oga",
            ],
            0.30,
        );
    }

    fn play_cancel(&self) {
        Self::play(
            &[
                "/usr/share/sounds/freedesktop/stereo/dialog-warning.oga",
                "/usr/share/sounds/freedesktop/stereo/bell.oga",
            ],
            0.25,
        );
    }
}
