pub mod wayland;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use thiserror::Error;

use crate::config::InjectMode;

#[derive(Debug, Error)]
pub enum InjectError {
    #[error("input method is not active on the focused surface")]
    ImeInactive,
    #[error("clipboard operation failed: {0}")]
    Clipboard(String),
    #[error("paste key synthesis failed: {0}")]
    Paste(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InjectMethod {
    Ime,
    ClipboardOnly,
    PasteGui,
    PasteTerminal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InjectResult {
    pub method: InjectMethod,
    pub clipboard_restored: bool,
}

/// Platform trait for inserting finalized transcripts into the focused application.
#[async_trait]
pub trait Injector: Send + Sync {
    async fn inject(
        &self,
        text: &str,
        mode: InjectMode,
        press_return: bool,
        restore_clipboard: bool,
    ) -> Result<InjectResult, InjectError>;

    /// Returns true if the compositor provides `zwp_input_method_manager_v2` for direct IME commit.
    fn ime_available(&self) -> bool {
        false
    }
}

/// Input-method backend (`zwp_input_method_manager_v2` on wlroots/Hyprland/KWin).
pub trait ImeBackend: Send + Sync {
    /// Returns true when the compositor exposes `zwp_input_method_manager_v2` to this daemon.
    fn is_available(&self) -> bool {
        self.is_active()
    }
    /// Returns true when the focused surface currently has an active text input.
    fn is_active(&self) -> bool;
    /// Commits text directly via `commit_string` + `commit`.
    fn commit_string(&self, text: &str) -> Result<(), InjectError>;
}

/// Saved clipboard entry supporting arbitrary MIME types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardSnapshot {
    pub mime_type: String,
    pub data: Vec<u8>,
}

/// Clipboard backend (`ext_data_control_manager_v1` / `zwlr_data_control_manager_v1` or `wl-copy`).
#[async_trait]
pub trait ClipboardBackend: Send + Sync {
    async fn save(&self) -> Option<ClipboardSnapshot>;
    async fn set_text(&self, text: &str) -> Result<(), InjectError>;
    async fn restore(&self, snapshot: Option<ClipboardSnapshot>) -> Result<(), InjectError>;
}

/// Virtual keyboard backend (`zwp_virtual_keyboard_manager_v1` or `wtype`).
#[async_trait]
pub trait KeyEmitter: Send + Sync {
    async fn send_paste(&self, terminal: bool) -> Result<(), InjectError>;
    async fn send_return(&self) -> Result<(), InjectError>;
}

/// Detects the currently focused window class (e.g. via `hyprctl activewindow -j`).
pub trait ActiveWindowDetector: Send + Sync {
    fn active_window_class(&self) -> Option<String>;
}

/// Built-in terminal window classes for `Ctrl+Shift+V` paste selection.
pub const DEFAULT_TERMINAL_CLASSES: &[&str] = &[
    "alacritty",
    "kitty",
    "foot",
    "footclient",
    "wezterm",
    "org.wezfurlong.wezterm",
    "ghostty",
    "com.mitchellh.ghostty",
    "konsole",
    "org.kde.konsole",
    "gnome-terminal",
    "gnome-terminal-server",
    "xterm",
    "uxterm",
    "urxvt",
    "rxvt",
    "st",
    "st-256color",
    "rio",
    "warp",
    "dev.warp.warp",
    "terminator",
    "tilix",
    "xfce4-terminal",
    "zellij",
    "tmux",
    "tabby",
    "hyper",
];

pub fn is_terminal_class(class: &str, extra: &[String]) -> bool {
    let lower = class.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    if DEFAULT_TERMINAL_CLASSES
        .iter()
        .any(|t| lower == *t || lower.ends_with(&format!(".{t}")))
    {
        return true;
    }
    extra.iter().any(|e| {
        let el = e.trim().to_ascii_lowercase();
        !el.is_empty() && (lower == el || lower.ends_with(&format!(".{el}")))
    })
}

/// Composes `ImeBackend`, `ClipboardBackend`, `KeyEmitter`, and `ActiveWindowDetector`
/// according to `InjectMode`.
pub struct RoutingInjector {
    ime: Arc<dyn ImeBackend>,
    clipboard: Arc<dyn ClipboardBackend>,
    keys: Arc<dyn KeyEmitter>,
    window: Arc<dyn ActiveWindowDetector>,
    extra_terminals: Vec<String>,
    restore_delay: Duration,
}

impl RoutingInjector {
    pub fn new(
        ime: Arc<dyn ImeBackend>,
        clipboard: Arc<dyn ClipboardBackend>,
        keys: Arc<dyn KeyEmitter>,
        window: Arc<dyn ActiveWindowDetector>,
        extra_terminals: Vec<String>,
        restore_delay: Duration,
    ) -> Self {
        Self {
            ime,
            clipboard,
            keys,
            window,
            extra_terminals,
            restore_delay,
        }
    }

    async fn paste_via_clipboard(
        &self,
        text: &str,
        press_return: bool,
        restore_clipboard: bool,
    ) -> Result<InjectResult, InjectError> {
        let saved = if restore_clipboard {
            self.clipboard.save().await
        } else {
            None
        };

        self.clipboard.set_text(text).await?;

        let terminal = self
            .window
            .active_window_class()
            .is_some_and(|c| is_terminal_class(&c, &self.extra_terminals));

        self.keys.send_paste(terminal).await?;

        if press_return {
            tokio::time::sleep(Duration::from_millis(80)).await;
            let _ = self.keys.send_return().await;
        }

        let mut clipboard_restored = false;
        if restore_clipboard {
            if !self.restore_delay.is_zero() {
                tokio::time::sleep(self.restore_delay).await;
            }
            if self.clipboard.restore(saved).await.is_ok() {
                clipboard_restored = true;
            }
        }

        Ok(InjectResult {
            method: if terminal {
                InjectMethod::PasteTerminal
            } else {
                InjectMethod::PasteGui
            },
            clipboard_restored,
        })
    }
}

#[async_trait]
impl Injector for RoutingInjector {
    async fn inject(
        &self,
        text: &str,
        mode: InjectMode,
        press_return: bool,
        restore_clipboard: bool,
    ) -> Result<InjectResult, InjectError> {
        match mode {
            InjectMode::Ime => {
                if !self.ime.is_active() {
                    return Err(InjectError::ImeInactive);
                }
                self.ime.commit_string(text)?;
                if press_return {
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    let _ = self.keys.send_return().await;
                }
                Ok(InjectResult {
                    method: InjectMethod::Ime,
                    clipboard_restored: false,
                })
            }
            InjectMode::Auto => {
                if self.ime.is_active() && self.ime.commit_string(text).is_ok() {
                    if press_return {
                        tokio::time::sleep(Duration::from_millis(40)).await;
                        let _ = self.keys.send_return().await;
                    }
                    return Ok(InjectResult {
                        method: InjectMethod::Ime,
                        clipboard_restored: false,
                    });
                }
                self.paste_via_clipboard(text, press_return, restore_clipboard)
                    .await
            }
            InjectMode::Clipboard => {
                self.clipboard.set_text(text).await?;
                Ok(InjectResult {
                    method: InjectMethod::ClipboardOnly,
                    clipboard_restored: false,
                })
            }
            InjectMode::Paste => {
                self.paste_via_clipboard(text, press_return, restore_clipboard)
                    .await
            }
        }
    }

    fn ime_available(&self) -> bool {
        self.ime.is_available()
    }
}
