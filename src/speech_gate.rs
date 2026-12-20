/// Distinguishes real speech from leading silence and clicks, and filters out
/// unhelpful early-word peek guesses (mirroring `SpeechGate` in `BridgedLive.swift`).
pub struct SpeechGate;

impl SpeechGate {
    /// Default RMS threshold (~ -34 dBFS), matching the macOS reference.
    pub const DEFAULT_THRESHOLD: f32 = 0.02;
    /// 40 ms frame at 16 kHz.
    pub const FRAME_SAMPLES: usize = 640;

    /// Returns the sample index where speech starts: the first of two 40 ms frames
    /// out of any three consecutive frames whose RMS exceeds `threshold`.
    /// This ignores silence and isolated single-frame clicks.
    pub fn onset(samples: &[f32], threshold: f32) -> Option<usize> {
        let frame = Self::FRAME_SAMPLES;
        let mut loud: Vec<bool> = Vec::with_capacity(samples.len() / frame);
        let mut i = 0;
        while i + frame <= samples.len() {
            let mut sum = 0.0f32;
            for &s in &samples[i..i + frame] {
                sum += s * s;
            }
            let rms = (sum / frame as f32).sqrt();
            loud.push(rms > threshold);
            if loud.len() >= 3 {
                let start = loud.len() - 3;
                let window = &loud[start..];
                let loud_count = window.iter().filter(|&&b| b).count();
                if loud_count >= 2 {
                    let first_loud = window.iter().position(|&b| b).unwrap();
                    return Some((start + first_loud) * frame);
                }
            }
            i += frame;
        }
        None
    }

    /// Rejects alphabetic characters outside Latin blocks (e.g. Cyrillic hallucination on a fragment).
    pub fn is_latin(text: &str) -> bool {
        !text.chars().any(|ch| {
            if !ch.is_alphabetic() {
                return false;
            }
            let cp = ch as u32;
            !(cp <= 0x024F || (0x1E00..=0x1EFF).contains(&cp))
        })
    }

    /// Returns true if every whitespace-separated word (after trimming punctuation)
    /// is empty or a filler vocalization (e.g. `"Mm-hmm."`, `"uh, um"`).
    pub fn only_fillers(text: &str) -> bool {
        const FILLERS: &[&str] = &[
            "mm-hmm", "mhm", "mm", "hmm", "uh-huh", "um", "uh", "ah", "er", "erm",
        ];
        text.split_whitespace().all(|word| {
            let cleaned = word
                .trim_matches(|c: char| !c.is_alphanumeric() && c != '-')
                .to_lowercase();
            cleaned.is_empty() || FILLERS.contains(&cleaned.as_str())
        })
    }
}
