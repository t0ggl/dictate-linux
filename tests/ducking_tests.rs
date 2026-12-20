use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use dictate_linux::audio::pipewire::parse_wpctl_volume;
use dictate_linux::audio::{AudioDucker, VolumeBackend};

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
