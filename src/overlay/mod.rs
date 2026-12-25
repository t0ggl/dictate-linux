pub mod layer_shell;

use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OverlayPhase {
    #[default]
    Listening,
    Polishing,
}

#[derive(Debug, Clone)]
pub struct OverlayState {
    pub phase: OverlayPhase,
    pub locked: bool,
    pub compact: bool,
    pub finalized: String,
    pub volatile: String,
    pub level: f32,
    pub started_at: Instant,
    pub talk_key: String,
}

impl Default for OverlayState {
    fn default() -> Self {
        Self {
            phase: OverlayPhase::Listening,
            locked: false,
            compact: false,
            finalized: String::new(),
            volatile: String::new(),
            level: 0.0,
            started_at: Instant::now(),
            talk_key: "right alt".to_owned(),
        }
    }
}

impl OverlayState {
    pub fn status_text(&self) -> String {
        match self.phase {
            OverlayPhase::Polishing if self.compact => "transcribing…".to_owned(),
            OverlayPhase::Polishing => "polishing…".to_owned(),
            OverlayPhase::Listening if self.compact && self.locked => "hands-free".to_owned(),
            OverlayPhase::Listening if self.compact => "recording…".to_owned(),
            OverlayPhase::Listening if self.locked => {
                format!("hands-free · tap {} to finish", self.talk_key)
            }
            OverlayPhase::Listening => "listening · let go to finish".to_owned(),
        }
    }

    pub fn elapsed_text(&self, now: Instant) -> String {
        let secs = now.saturating_duration_since(self.started_at).as_secs();
        format!("{}:{:02}", secs / 60, secs % 60)
    }
}

/// Platform trait for the non-focus-stealing live transcript overlay.
pub trait Overlay: Send + Sync {
    fn show(&self, state: OverlayState);
    fn update(&self, state: OverlayState);
    fn hide(&self);
}

#[derive(Debug, Default)]
pub struct NoopOverlay;

impl Overlay for NoopOverlay {
    fn show(&self, _state: OverlayState) {}
    fn update(&self, _state: OverlayState) {}
    fn hide(&self) {}
}
