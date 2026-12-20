use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use dictate_linux::audio::pipewire::{parse_pactl_sink_inputs, parse_wpctl_volume};
use dictate_linux::audio::{AudioDucker, StreamInfo, StreamVolumeBackend, VolumeBackend};

struct FakeVolume {
    volume: Mutex<Option<f32>>,
    history: Mutex<Vec<f32>>,
}

impl FakeVolume {
    fn new(initial: Option<f32>) -> Self {
        Self {
            volume: Mutex::new(initial),
            history: Mutex::new(Vec::new()),
        }
    }

    fn current(&self) -> Option<f32> {
        *self.volume.lock().unwrap()
    }

    fn set_external(&self, v: f32) {
        *self.volume.lock().unwrap() = Some(v);
    }
}

#[async_trait]
impl VolumeBackend for FakeVolume {
    async fn get_volume(&self) -> Option<f32> {
        *self.volume.lock().unwrap()
    }

    async fn set_volume(&self, volume: f32) -> Result<(), String> {
        *self.volume.lock().unwrap() = Some(volume);
        self.history.lock().unwrap().push(volume);
        Ok(())
    }
}

#[tokio::test]
async fn ducks_down_and_restores_on_stop() {
    let backend = Arc::new(FakeVolume::new(Some(0.8)));
    let ducker = AudioDucker::with_timing(backend.clone(), Duration::ZERO, 4);

    ducker.duck(0.25).await;
    ducker.wait_for_fade().await;
    let ducked = backend.current().unwrap();
    assert!((ducked - 0.2).abs() < 0.001, "expected ~0.2, got {ducked}");

    ducker.restore(false).await;
    let restored = backend.current().unwrap();
    assert!(
        (restored - 0.8).abs() < 0.001,
        "expected ~0.8, got {restored}"
    );
}

#[tokio::test]
async fn respects_manual_volume_change_while_ducked() {
    let backend = Arc::new(FakeVolume::new(Some(0.8)));
    let ducker = AudioDucker::with_timing(backend.clone(), Duration::ZERO, 4);

    ducker.duck(0.2).await;
    ducker.wait_for_fade().await;

    // User manually adjusts volume during recording.
    backend.set_external(0.55);

    ducker.restore(false).await;
    let after = backend.current().unwrap();
    assert!(
        (after - 0.55).abs() < 0.001,
        "expected manual volume 0.55 preserved, got {after}"
    );
}

#[tokio::test]
async fn ignores_near_zero_initial_volume() {
    let backend = Arc::new(FakeVolume::new(Some(0.005)));
    let ducker = AudioDucker::with_timing(backend.clone(), Duration::ZERO, 4);

    ducker.duck(0.2).await;
    ducker.wait_for_fade().await;
    assert!(backend.history.lock().unwrap().is_empty());
    assert!((backend.current().unwrap() - 0.005).abs() < 0.0001);
}

#[test]
fn parses_wpctl_volume_output() {
    assert_eq!(parse_wpctl_volume("Volume: 0.65\n"), Some(0.65));
    assert_eq!(parse_wpctl_volume("Volume: 0.40 [MUTED]\n"), Some(0.40));
    assert_eq!(parse_wpctl_volume("no volume here"), None);
}

struct FakeStreams {
    streams: Mutex<HashMap<u32, f32>>,
}

impl FakeStreams {
    fn new(entries: &[(u32, f32)]) -> Self {
        Self {
            streams: Mutex::new(entries.iter().copied().collect()),
        }
    }

    fn get(&self, id: u32) -> f32 {
        *self.streams.lock().unwrap().get(&id).unwrap()
    }

    fn set_external(&self, id: u32, vol: f32) {
        self.streams.lock().unwrap().insert(id, vol);
    }
}

#[async_trait]
impl StreamVolumeBackend for FakeStreams {
    async fn list_streams(&self) -> Vec<StreamInfo> {
        self.streams
            .lock()
            .unwrap()
            .iter()
            .map(|(&id, &volume)| StreamInfo { id, volume })
            .collect()
    }

    async fn get_stream_volume(&self, id: u32) -> Option<f32> {
        self.streams.lock().unwrap().get(&id).copied()
    }

    async fn set_stream_volume(&self, id: u32, volume: f32) -> Result<(), String> {
        self.streams.lock().unwrap().insert(id, volume);
        Ok(())
    }
}

#[tokio::test]
async fn stream_ducker_ducks_and_restores_independently_respecting_manual_edits() {
    let backend = Arc::new(FakeStreams::new(&[(10, 1.0), (20, 0.5), (30, 0.005)]));
    let ducker = AudioDucker::with_streams_timing(backend.clone(), Duration::ZERO, 2);

    ducker.duck(0.2).await;
    ducker.wait_for_fade().await;

    assert!((backend.get(10) - 0.2).abs() < 0.001);
    assert!((backend.get(20) - 0.1).abs() < 0.001);
    // Near-zero stream untouched.
    assert!((backend.get(30) - 0.005).abs() < 0.0001);

    // User manually adjusts stream 20 while ducked.
    backend.set_external(20, 0.75);

    ducker.restore(false).await;
    assert!((backend.get(10) - 1.0).abs() < 0.001);
    assert!((backend.get(20) - 0.75).abs() < 0.001);
    assert!((backend.get(30) - 0.005).abs() < 0.0001);
}

#[test]
fn parses_pactl_sink_inputs_and_skips_event_and_dictate_cues() {
    let json = r#"[
        {
            "index": 42,
            "volume": {
                "front-left": {"value": 65536},
                "front-right": {"value": 32768}
            },
            "properties": {
                "application.name": "Firefox",
                "media.role": "music"
            }
        },
        {
            "index": 43,
            "volume": {"front-left": {"value": 65536}},
            "properties": {"application.name": "pw-play"}
        },
        {
            "index": 44,
            "volume": {"front-left": {"value": 65536}},
            "properties": {"application.name": "System", "media.role": "event"}
        }
    ]"#;
    let streams = parse_pactl_sink_inputs(json);
    assert_eq!(streams.len(), 1);
    assert_eq!(streams[0].id, 42);
    assert!((streams[0].volume - 0.75).abs() < 0.001);
}
