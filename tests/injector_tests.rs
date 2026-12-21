use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use dictate_linux::config::InjectMode;
use dictate_linux::inject::{
    ActiveWindowDetector, ClipboardBackend, ClipboardSnapshot, ImeBackend, InjectError,
    InjectMethod, Injector, KeyEmitter, RoutingInjector,
};

struct FakeIme {
    active: bool,
    committed: Mutex<Vec<String>>,
}

impl ImeBackend for FakeIme {
    fn is_active(&self) -> bool {
        self.active
    }
    fn commit_string(&self, text: &str) -> Result<(), InjectError> {
        if !self.active {
            return Err(InjectError::ImeInactive);
        }
        self.committed.lock().unwrap().push(text.to_owned());
        Ok(())
    }
}

struct FakeClipboard {
    current: Mutex<Option<ClipboardSnapshot>>,
    events: Mutex<Vec<String>>,
}

impl FakeClipboard {
    fn new(initial: Option<&str>) -> Self {
        let snap = initial.map(|s| ClipboardSnapshot {
            mime_type: "text/plain;charset=utf-8".into(),
            data: s.as_bytes().to_vec(),
        });
        Self {
            current: Mutex::new(snap),
            events: Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl ClipboardBackend for FakeClipboard {
    async fn save(&self) -> Option<ClipboardSnapshot> {
        self.events.lock().unwrap().push("save".into());
        self.current.lock().unwrap().clone()
    }
    async fn set_text(&self, text: &str) -> Result<(), InjectError> {
        self.events.lock().unwrap().push(format!("set:{text}"));
        *self.current.lock().unwrap() = Some(ClipboardSnapshot {
            mime_type: "text/plain;charset=utf-8".into(),
            data: text.as_bytes().to_vec(),
        });
        Ok(())
    }
    async fn restore(&self, snapshot: Option<ClipboardSnapshot>) -> Result<(), InjectError> {
        self.events.lock().unwrap().push("restore".into());
        *self.current.lock().unwrap() = snapshot;
        Ok(())
    }
}

#[derive(Default)]
struct FakeKeys {
    pastes: Mutex<Vec<bool>>,
    returns: Mutex<usize>,
}

#[async_trait]
impl KeyEmitter for FakeKeys {
    async fn send_paste(&self, terminal: bool) -> Result<(), InjectError> {
        self.pastes.lock().unwrap().push(terminal);
        Ok(())
    }
    async fn send_return(&self) -> Result<(), InjectError> {
        *self.returns.lock().unwrap() += 1;
        Ok(())
    }
}

struct FakeWindow(Option<String>);

impl ActiveWindowDetector for FakeWindow {
    fn active_window_class(&self) -> Option<String> {
        self.0.clone()
    }
}

fn make_injector(
    ime_active: bool,
    window_class: Option<&str>,
    initial_clip: Option<&str>,
    extra_terms: Vec<String>,
) -> (
    RoutingInjector,
    Arc<FakeIme>,
    Arc<FakeClipboard>,
    Arc<FakeKeys>,
) {
    let ime = Arc::new(FakeIme {
        active: ime_active,
        committed: Mutex::new(Vec::new()),
    });
    let clip = Arc::new(FakeClipboard::new(initial_clip));
    let keys = Arc::new(FakeKeys::default());
    let win = Arc::new(FakeWindow(window_class.map(ToOwned::to_owned)));
    let inj = RoutingInjector::new(
        ime.clone(),
        clip.clone(),
        keys.clone(),
        win,
        extra_terms,
        Duration::ZERO,
    );
    (inj, ime, clip, keys)
}

#[tokio::test]
async fn auto_prefers_ime_when_active_without_touching_clipboard() {
    let (inj, ime, clip, keys) = make_injector(true, Some("kitty"), Some("old"), vec![]);
    let res = inj
        .inject("Hello!", InjectMode::Auto, false, true)
        .await
        .unwrap();
    assert_eq!(res.method, InjectMethod::Ime);
    assert!(!res.clipboard_restored);
    assert_eq!(*ime.committed.lock().unwrap(), vec!["Hello!".to_owned()]);
    assert!(clip.events.lock().unwrap().is_empty());
    assert!(keys.pastes.lock().unwrap().is_empty());
}

#[tokio::test]
async fn auto_falls_back_to_clipboard_paste_and_restores_clipboard() {
    let (inj, ime, clip, keys) = make_injector(false, Some("firefox"), Some("original"), vec![]);
    let res = inj
        .inject("Inserted text", InjectMode::Auto, false, true)
        .await
        .unwrap();
    assert_eq!(res.method, InjectMethod::PasteGui);
    assert!(res.clipboard_restored);
    assert!(ime.committed.lock().unwrap().is_empty());
    assert_eq!(*keys.pastes.lock().unwrap(), vec![false]);
    assert_eq!(
        clip.current.lock().unwrap().as_ref().unwrap().data,
        b"original"
    );
}

#[tokio::test]
async fn terminal_windows_use_ctrl_shift_v_paste() {
    let (inj, _ime, _clip, keys) =
        make_injector(false, Some("com.mitchellh.ghostty"), Some("orig"), vec![]);
    let res = inj
        .inject("ls -la", InjectMode::Paste, false, true)
        .await
        .unwrap();
    assert_eq!(res.method, InjectMethod::PasteTerminal);
    assert_eq!(*keys.pastes.lock().unwrap(), vec![true]);

    // Custom extra terminal class.
    let (inj2, _ime2, _clip2, keys2) = make_injector(
        false,
        Some("my-custom-term"),
        None,
        vec!["my-custom-term".into()],
    );
    let res2 = inj2
        .inject("pwd", InjectMode::Paste, false, false)
        .await
        .unwrap();
    assert_eq!(res2.method, InjectMethod::PasteTerminal);
    assert_eq!(*keys2.pastes.lock().unwrap(), vec![true]);
}

#[tokio::test]
async fn explicit_ime_mode_errors_when_inactive() {
    let (inj, _ime, clip, keys) = make_injector(false, Some("firefox"), Some("old"), vec![]);
    let err = inj
        .inject("hi", InjectMode::Ime, false, true)
        .await
        .unwrap_err();
    assert!(matches!(err, InjectError::ImeInactive));
    assert!(clip.events.lock().unwrap().is_empty());
    assert!(keys.pastes.lock().unwrap().is_empty());
}

#[tokio::test]
async fn clipboard_mode_copies_without_pasting() {
    let (inj, ime, clip, keys) = make_injector(true, Some("kitty"), Some("old"), vec![]);
    let res = inj
        .inject("copy only", InjectMode::Clipboard, false, true)
        .await
        .unwrap();
    assert_eq!(res.method, InjectMethod::ClipboardOnly);
    assert!(ime.committed.lock().unwrap().is_empty());
    assert!(keys.pastes.lock().unwrap().is_empty());
    assert_eq!(
        clip.current.lock().unwrap().as_ref().unwrap().data,
        b"copy only"
    );
}
