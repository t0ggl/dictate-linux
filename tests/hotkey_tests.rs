use std::time::{Duration, Instant};

use dictate_linux::config::TalkKey;
use dictate_linux::hotkey::{GrabDecision, HotkeyEvent, HotkeyGestureDecoder};
use evdev::KeyCode;

#[test]
fn right_alt_tracked_independently_of_left_alt() {
    let mut d = HotkeyGestureDecoder::new(TalkKey::RightAlt, true);
    let t0 = Instant::now();

    // Pressing left Alt must not start dictation.
    assert_eq!(d.handle_key(KeyCode::KEY_LEFTALT, 1, t0), (None, false));
    assert!(!d.is_down());

    // Pressing right Alt while left Alt is held starts dictation.
    assert_eq!(
        d.handle_key(KeyCode::KEY_RIGHTALT, 1, t0 + Duration::from_millis(20)),
        (Some(HotkeyEvent::Pressed), false)
    );
    assert!(d.is_down());

    // Releasing left Alt while right Alt is still held must not end dictation.
    assert_eq!(
        d.handle_key(KeyCode::KEY_LEFTALT, 0, t0 + Duration::from_millis(100)),
        (None, false)
    );
    assert!(d.is_down());

    // Releasing right Alt ends it with accurate held duration.
    assert_eq!(
        d.handle_key(KeyCode::KEY_RIGHTALT, 0, t0 + Duration::from_millis(520)),
        (
            Some(HotkeyEvent::Released {
                held_for: Duration::from_millis(500)
            }),
            false
        )
    );
    assert!(!d.is_down());
}

#[test]
fn key_repeat_is_ignored_and_does_not_interrupt() {
    let mut d = HotkeyGestureDecoder::new(TalkKey::RightAlt, true);
    let t0 = Instant::now();

    assert_eq!(
        d.handle_key(KeyCode::KEY_RIGHTALT, 1, t0),
        (Some(HotkeyEvent::Pressed), false)
    );
    // Repeated key-down events (value = 2) are ignored.
    assert_eq!(
        d.handle_key(KeyCode::KEY_RIGHTALT, 2, t0 + Duration::from_millis(200)),
        (None, false)
    );
    assert_eq!(
        d.handle_key(KeyCode::KEY_A, 2, t0 + Duration::from_millis(250)),
        (None, false)
    );
    assert_eq!(
        d.handle_key(KeyCode::KEY_RIGHTALT, 0, t0 + Duration::from_millis(400)),
        (
            Some(HotkeyEvent::Released {
                held_for: Duration::from_millis(400)
            }),
            false
        )
    );
}

#[test]
fn modifier_interrupt_cancels_release_event() {
    let mut d = HotkeyGestureDecoder::new(TalkKey::RightAlt, true);
    let t0 = Instant::now();

    assert_eq!(
        d.handle_key(KeyCode::KEY_RIGHTALT, 1, t0),
        (Some(HotkeyEvent::Pressed), false)
    );
    // Pressing another key while holding right Alt marks it as modifier use.
    assert_eq!(
        d.handle_key(KeyCode::KEY_TAB, 1, t0 + Duration::from_millis(80)),
        (Some(HotkeyEvent::Interrupted), false)
    );
    // A second key emits nothing further.
    assert_eq!(
        d.handle_key(KeyCode::KEY_A, 1, t0 + Duration::from_millis(120)),
        (None, false)
    );
    // Releasing right Alt after interruption emits no Released event.
    assert_eq!(
        d.handle_key(KeyCode::KEY_RIGHTALT, 0, t0 + Duration::from_millis(500)),
        (None, false)
    );
}

#[test]
fn escape_only_emitted_and_consumed_while_recording() {
    let mut d = HotkeyGestureDecoder::new(TalkKey::RightAlt, true);
    let t0 = Instant::now();

    // Not recording: Esc passes through untouched.
    assert_eq!(d.handle_key(KeyCode::KEY_ESC, 1, t0), (None, false));

    // Recording: Esc emits Escape and marks consumed.
    d.set_swallow_escape(true);
    assert_eq!(
        d.handle_key(KeyCode::KEY_ESC, 1, t0 + Duration::from_millis(10)),
        (Some(HotkeyEvent::Escape), true)
    );

    // Back to idle: passes through again.
    d.set_swallow_escape(false);
    assert_eq!(
        d.handle_key(KeyCode::KEY_ESC, 1, t0 + Duration::from_millis(20)),
        (None, false)
    );
}

#[test]
fn ctrl_alt_v_emits_paste_last_when_enabled() {
    let mut d = HotkeyGestureDecoder::new(TalkKey::RightAlt, true);
    let t0 = Instant::now();

    d.handle_key(KeyCode::KEY_LEFTCTRL, 1, t0);
    d.handle_key(KeyCode::KEY_LEFTALT, 1, t0);
    assert_eq!(
        d.handle_key(KeyCode::KEY_V, 1, t0),
        (Some(HotkeyEvent::PasteLast), true)
    );

    // Shift held breaks exact Ctrl+Alt+V match.
    d.handle_key(KeyCode::KEY_LEFTSHIFT, 1, t0);
    assert_eq!(d.handle_key(KeyCode::KEY_V, 1, t0), (None, false));
    d.handle_key(KeyCode::KEY_LEFTSHIFT, 0, t0);

    // Disabled shortcut emits nothing.
    d.set_paste_last_enabled(false);
    assert_eq!(d.handle_key(KeyCode::KEY_V, 1, t0), (None, false));
}

#[test]
fn right_ctrl_shift_super_all_distinguish_sides() {
    for (tk, left, right) in [
        (
            TalkKey::RightCtrl,
            KeyCode::KEY_LEFTCTRL,
            KeyCode::KEY_RIGHTCTRL,
        ),
        (
            TalkKey::RightShift,
            KeyCode::KEY_LEFTSHIFT,
            KeyCode::KEY_RIGHTSHIFT,
        ),
        (
            TalkKey::RightSuper,
            KeyCode::KEY_LEFTMETA,
            KeyCode::KEY_RIGHTMETA,
        ),
    ] {
        let mut d = HotkeyGestureDecoder::new(tk, false);
        let t0 = Instant::now();
        assert_eq!(d.handle_key(left, 1, t0), (None, false));
        assert_eq!(
            d.handle_key(right, 1, t0),
            (Some(HotkeyEvent::Pressed), false)
        );
        assert_eq!(d.handle_key(left, 0, t0), (None, false));
        assert_eq!(
            d.handle_key(right, 0, t0 + Duration::from_millis(100)),
            (
                Some(HotkeyEvent::Released {
                    held_for: Duration::from_millis(100)
                }),
                false
            )
        );
    }
}

#[test]
fn grab_mode_swallows_solo_talk_key_press_repeat_and_release() {
    let mut d = HotkeyGestureDecoder::new(TalkKey::RightAlt, true);
    let t0 = Instant::now();

    assert_eq!(
        d.handle_key_grab(KeyCode::KEY_RIGHTALT, 1, t0),
        GrabDecision {
            event: Some(HotkeyEvent::Pressed),
            forward: vec![],
        }
    );
    assert_eq!(
        d.handle_key_grab(KeyCode::KEY_RIGHTALT, 2, t0 + Duration::from_millis(150)),
        GrabDecision {
            event: None,
            forward: vec![],
        }
    );
    assert_eq!(
        d.handle_key_grab(KeyCode::KEY_RIGHTALT, 0, t0 + Duration::from_millis(200)),
        GrabDecision {
            event: Some(HotkeyEvent::Released {
                held_for: Duration::from_millis(200)
            }),
            forward: vec![],
        }
    );
}

#[test]
fn grab_mode_replays_talk_key_before_combo_key() {
    let mut d = HotkeyGestureDecoder::new(TalkKey::RightAlt, true);
    let t0 = Instant::now();

    assert_eq!(
        d.handle_key_grab(KeyCode::KEY_RIGHTALT, 1, t0),
        GrabDecision {
            event: Some(HotkeyEvent::Pressed),
            forward: vec![],
        }
    );
    assert_eq!(
        d.handle_key_grab(KeyCode::KEY_TAB, 1, t0 + Duration::from_millis(60)),
        GrabDecision {
            event: Some(HotkeyEvent::Interrupted),
            forward: vec![(KeyCode::KEY_RIGHTALT, 1), (KeyCode::KEY_TAB, 1)],
        }
    );
    // Subsequent repeat of the forwarded talk key passes through.
    assert_eq!(
        d.handle_key_grab(KeyCode::KEY_RIGHTALT, 2, t0 + Duration::from_millis(120)),
        GrabDecision {
            event: None,
            forward: vec![(KeyCode::KEY_RIGHTALT, 2)],
        }
    );
    assert_eq!(
        d.handle_key_grab(KeyCode::KEY_TAB, 0, t0 + Duration::from_millis(150)),
        GrabDecision {
            event: None,
            forward: vec![(KeyCode::KEY_TAB, 0)],
        }
    );
    assert_eq!(
        d.handle_key_grab(KeyCode::KEY_RIGHTALT, 0, t0 + Duration::from_millis(200)),
        GrabDecision {
            event: None,
            forward: vec![(KeyCode::KEY_RIGHTALT, 0)],
        }
    );
}

#[test]
fn grab_mode_swallows_esc_press_repeat_and_release_while_recording() {
    let mut d = HotkeyGestureDecoder::new(TalkKey::RightAlt, true);
    let t0 = Instant::now();

    // Outside recording, Esc passes through.
    assert_eq!(
        d.handle_key_grab(KeyCode::KEY_ESC, 1, t0),
        GrabDecision {
            event: None,
            forward: vec![(KeyCode::KEY_ESC, 1)],
        }
    );
    assert_eq!(
        d.handle_key_grab(KeyCode::KEY_ESC, 0, t0 + Duration::from_millis(10)),
        GrabDecision {
            event: None,
            forward: vec![(KeyCode::KEY_ESC, 0)],
        }
    );

    // While recording, press/repeat/release are all swallowed even if recording stops before release.
    d.set_swallow_escape(true);
    assert_eq!(
        d.handle_key_grab(KeyCode::KEY_ESC, 1, t0 + Duration::from_millis(20)),
        GrabDecision {
            event: Some(HotkeyEvent::Escape),
            forward: vec![],
        }
    );
    d.set_swallow_escape(false);
    assert_eq!(
        d.handle_key_grab(KeyCode::KEY_ESC, 2, t0 + Duration::from_millis(30)),
        GrabDecision {
            event: None,
            forward: vec![],
        }
    );
    assert_eq!(
        d.handle_key_grab(KeyCode::KEY_ESC, 0, t0 + Duration::from_millis(40)),
        GrabDecision {
            event: None,
            forward: vec![],
        }
    );
}

#[test]
fn grab_mode_swallows_ctrl_right_alt_v_without_trailing_release() {
    let mut d = HotkeyGestureDecoder::new(TalkKey::RightAlt, true);
    let t0 = Instant::now();

    assert_eq!(
        d.handle_key_grab(KeyCode::KEY_LEFTCTRL, 1, t0),
        GrabDecision {
            event: None,
            forward: vec![(KeyCode::KEY_LEFTCTRL, 1)],
        }
    );
    assert_eq!(
        d.handle_key_grab(KeyCode::KEY_RIGHTALT, 1, t0),
        GrabDecision {
            event: Some(HotkeyEvent::Pressed),
            forward: vec![],
        }
    );
    assert_eq!(
        d.handle_key_grab(KeyCode::KEY_V, 1, t0),
        GrabDecision {
            event: Some(HotkeyEvent::PasteLast),
            forward: vec![],
        }
    );
    assert_eq!(
        d.handle_key_grab(KeyCode::KEY_V, 0, t0),
        GrabDecision {
            event: None,
            forward: vec![],
        }
    );
    assert_eq!(
        d.handle_key_grab(KeyCode::KEY_RIGHTALT, 0, t0),
        GrabDecision {
            event: None,
            forward: vec![],
        }
    );
    assert_eq!(
        d.handle_key_grab(KeyCode::KEY_LEFTCTRL, 0, t0),
        GrabDecision {
            event: None,
            forward: vec![(KeyCode::KEY_LEFTCTRL, 0)],
        }
    );
}

#[test]
fn grab_mode_passes_left_alt_and_regular_keys_through() {
    let mut d = HotkeyGestureDecoder::new(TalkKey::RightAlt, true);
    let t0 = Instant::now();

    assert_eq!(
        d.handle_key_grab(KeyCode::KEY_LEFTALT, 1, t0),
        GrabDecision {
            event: None,
            forward: vec![(KeyCode::KEY_LEFTALT, 1)],
        }
    );
    assert_eq!(
        d.handle_key_grab(KeyCode::KEY_A, 1, t0),
        GrabDecision {
            event: None,
            forward: vec![(KeyCode::KEY_A, 1)],
        }
    );
    assert_eq!(
        d.handle_key_grab(KeyCode::KEY_A, 0, t0),
        GrabDecision {
            event: None,
            forward: vec![(KeyCode::KEY_A, 0)],
        }
    );
    assert_eq!(
        d.handle_key_grab(KeyCode::KEY_LEFTALT, 0, t0),
        GrabDecision {
            event: None,
            forward: vec![(KeyCode::KEY_LEFTALT, 0)],
        }
    );
}
