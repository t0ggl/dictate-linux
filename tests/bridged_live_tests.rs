use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use dictate_linux::asr::{
    AsrError, BridgedLiveEngine, FinalAsrEngine, LiveAsrEngine, PeekLiveEngine, TranscriptCallback,
};
use dictate_linux::speech_gate::SpeechGate;

fn frame_with_rms(rms: f32) -> Vec<f32> {
    vec![rms; SpeechGate::FRAME_SAMPLES]
}

#[test]
fn speech_gate_ignores_silence_and_single_clicks() {
    let mut audio = Vec::new();
    audio.extend(frame_with_rms(0.005));
    audio.extend(frame_with_rms(0.008));
    // Lone loud click surrounded by quiet frames.
    audio.extend(frame_with_rms(0.08));
    audio.extend(frame_with_rms(0.004));
    audio.extend(frame_with_rms(0.004));
    assert_eq!(SpeechGate::onset(&audio, SpeechGate::DEFAULT_THRESHOLD), None);

    // Two loud frames out of three -> onset at the first loud frame.
    let onset_expected = audio.len();
    audio.extend(frame_with_rms(0.05));
    audio.extend(frame_with_rms(0.004));
    audio.extend(frame_with_rms(0.04));
    assert_eq!(
        SpeechGate::onset(&audio, SpeechGate::DEFAULT_THRESHOLD),
        Some(onset_expected)
    );
}

#[test]
fn speech_gate_filters_fillers_and_non_latin() {
    assert!(SpeechGate::only_fillers("Mm-hmm."));
    assert!(SpeechGate::only_fillers("uh, um... hmm"));
    assert!(!SpeechGate::only_fillers("um hello"));
    assert!(!SpeechGate::only_fillers("deploy now"));

    assert!(SpeechGate::is_latin("Hello café — naïve!"));
    assert!(!SpeechGate::is_latin("Гела."));
    assert!(!SpeechGate::is_latin("hello 世界"));
}

#[derive(Default)]
struct FakeLive {
    cb: Mutex<Option<TranscriptCallback>>,
    cancelled: Mutex<usize>,
    finished: Mutex<usize>,
    final_text: Mutex<String>,
}

impl FakeLive {
    fn emit(&self, settled: &str, volatile: &str) {
        if let Some(cb) = self.cb.lock().unwrap().as_ref() {
            cb(settled.to_owned(), volatile.to_owned());
        }
    }
}

#[async_trait]
impl LiveAsrEngine for FakeLive {
    async fn is_ready(&self) -> bool {
        true
    }
    async fn begin(&self, on_change: TranscriptCallback) {
        *self.cb.lock().unwrap() = Some(on_change);
    }
    fn feed(&self, _samples: &[f32]) {}
    async fn finish(&self) -> String {
        *self.finished.lock().unwrap() += 1;
        self.final_text.lock().unwrap().clone()
    }
    async fn cancel(&self) {
        *self.cancelled.lock().unwrap() += 1;
    }
    async fn unload(&self) {}
}

struct FakePeekModel {
    responses: Mutex<Vec<String>>,
}

#[async_trait]
impl FinalAsrEngine for FakePeekModel {
    fn engine_id(&self) -> &str {
        "fake-peek"
    }
    async fn is_ready(&self) -> bool {
        true
    }
    async fn transcribe(&self, _samples: &[f32]) -> Result<String, AsrError> {
        let mut r = self.responses.lock().unwrap();
        if r.len() > 1 {
            Ok(r.remove(0))
        } else {
            Ok(r.first().cloned().unwrap_or_default())
        }
    }
    async fn unload(&self) {}
}

#[tokio::test]
async fn bridged_live_shows_bridge_as_volatile_and_hands_over_when_main_catches_up() {
    let main = Arc::new(FakeLive::default());
    let bridge = Arc::new(FakeLive::default());
    let bridged = BridgedLiveEngine::new(main.clone(), bridge.clone(), Arc::new(|| true));

    let updates = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let u = updates.clone();
    bridged
        .begin(Arc::new(move |s, v| {
            u.lock().unwrap().push((s, v));
        }))
        .await;

    // Bridge emits early words -> shown in volatile slot.
    bridge.emit("hello world", "");
    assert_eq!(
        *updates.lock().unwrap(),
        vec![("".to_owned(), "hello world".to_owned())]
    );

    // Main emits fewer words than bridge -> still suppressed (bridge holds lead).
    main.emit("hello", "");
    assert_eq!(updates.lock().unwrap().len(), 1);

    // Main catches up (2 words >= 2 words) -> hands over and emits main text.
    main.emit("hello world", "");
    assert_eq!(
        updates.lock().unwrap().last().cloned(),
        Some(("hello world".to_owned(), "".to_owned()))
    );

    // Late bridge emissions after handover must not leak.
    bridge.emit("stale bridge text", "");
    assert_eq!(
        updates.lock().unwrap().last().cloned(),
        Some(("hello world".to_owned(), "".to_owned()))
    );

    *main.final_text.lock().unwrap() = "hello world.".into();
    let final_out = bridged.finish().await;
    assert_eq!(final_out, "hello world.");
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(*bridge.cancelled.lock().unwrap() >= 1);
}

#[tokio::test]
async fn bridged_live_disabled_goes_straight_to_main() {
    let main = Arc::new(FakeLive::default());
    let bridge = Arc::new(FakeLive::default());
    let bridged = BridgedLiveEngine::new(main.clone(), bridge.clone(), Arc::new(|| false));

    let updates = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let u = updates.clone();
    bridged
        .begin(Arc::new(move |s, v| u.lock().unwrap().push((s, v))))
        .await;

    bridge.emit("should never show", "");
    main.emit("direct main", "");
    assert_eq!(
        *updates.lock().unwrap(),
        vec![("direct main".to_owned(), "".to_owned())]
    );
    bridged.cancel().await;
}

#[tokio::test]
async fn peek_engine_rejects_fillers_and_non_latin_then_emits_real_words() {
    let model = Arc::new(FakePeekModel {
        responses: Mutex::new(vec![
            "Mm-hmm.".into(),
            "Гела.".into(),
            "Ship it now".into(),
        ]),
    });
    let peek = PeekLiveEngine::with_timing(model, 2.5, Duration::from_millis(15));
    let emitted = Arc::new(Mutex::new(Vec::<String>::new()));
    let e = emitted.clone();
    peek.begin(Arc::new(move |s, _v| e.lock().unwrap().push(s)))
        .await;

    // 400 ms of speech above onset threshold.
    let speech = vec![0.08f32; 6_400];
    peek.feed(&speech);
    tokio::time::sleep(Duration::from_millis(35)).await;
    // Feed slightly more samples for each poll cycle so `seen` advances.
    peek.feed(&vec![0.08f32; 640]);
    tokio::time::sleep(Duration::from_millis(35)).await;
    peek.feed(&vec![0.08f32; 640]);
    tokio::time::sleep(Duration::from_millis(50)).await;

    peek.cancel().await;
    assert_eq!(*emitted.lock().unwrap(), vec!["Ship it now".to_owned()]);
}
