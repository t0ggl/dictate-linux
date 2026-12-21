use std::time::{Duration, SystemTime};

use chrono::{TimeZone, Utc};
use dictate_linux::history::{HistoryEntry, HistoryStore};

#[test]
fn history_append_load_roundtrip_newest_first() {
    let dir = tempfile::tempdir().unwrap();
    let store = HistoryStore::new(dir.path().to_path_buf());

    let t1 = Utc.with_ymd_and_hms(2026, 12, 1, 10, 0, 0).unwrap();
    let t2 = Utc.with_ymd_and_hms(2026, 12, 1, 10, 1, 0).unwrap();
    let e1 = HistoryEntry::with_timestamp(
        t1,
        "First note.",
        "parakeet-tdt-0.6b-v3",
        "first note",
        2.34,
        None,
    );
    let e2 = HistoryEntry::with_timestamp(
        t2,
        "Second note.",
        "parakeet-tdt-0.6b-v3",
        "second note",
        4.56,
        None,
    );

    store.append(&e1).unwrap();
    store.append(&e2).unwrap();

    let loaded = store.load().unwrap();
    assert_eq!(loaded.len(), 2);
    assert_eq!(loaded[0].text, "Second note.");
    assert_eq!(loaded[0].seconds, 4.6);
    assert_eq!(loaded[1].text, "First note.");
    assert_eq!(store.latest_text().as_deref(), Some("Second note."));
}

#[test]
fn deleting_history_entries_removes_associated_wavs() {
    let dir = tempfile::tempdir().unwrap();
    let store = HistoryStore::new(dir.path().to_path_buf());

    let t1 = Utc.with_ymd_and_hms(2026, 12, 1, 10, 0, 0).unwrap();
    let t2 = Utc.with_ymd_and_hms(2026, 12, 1, 10, 1, 0).unwrap();
    let wav1 = store.save_audio_at(&vec![0.1f32; 1600], t1).unwrap();
    let wav2 = store.save_audio_at(&vec![0.2f32; 1600], t2).unwrap();

    let e1 = HistoryEntry::with_timestamp(t1, "Keep me", "v3", "", 0.1, Some(wav1.clone()));
    let e2 = HistoryEntry::with_timestamp(t2, "Delete me", "v3", "", 0.1, Some(wav2.clone()));
    store.append(&e1).unwrap();
    store.append(&e2).unwrap();

    assert!(store.audio_path(&wav1).exists());
    assert!(store.audio_path(&wav2).exists());

    store.remove(&[e2.at.clone()]).unwrap();

    assert!(store.audio_path(&wav1).exists());
    assert!(!store.audio_path(&wav2).exists());
    let loaded = store.load().unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].text, "Keep me");
}

#[test]
fn retention_pruning_handles_keep_all_zero_and_positive_days() {
    let dir = tempfile::tempdir().unwrap();
    let store = HistoryStore::new(dir.path().to_path_buf());

    let t1 = Utc.with_ymd_and_hms(2026, 12, 1, 10, 0, 0).unwrap();
    let t2 = Utc.with_ymd_and_hms(2026, 12, 1, 10, 2, 0).unwrap();
    let wav_old = store.save_audio_at(&vec![0.0f32; 160], t1).unwrap();
    let wav_new = store.save_audio_at(&vec![0.0f32; 160], t2).unwrap();
    store
        .append(&HistoryEntry::with_timestamp(
            t1,
            "Old",
            "v3",
            "",
            0.01,
            Some(wav_old.clone()),
        ))
        .unwrap();
    store
        .append(&HistoryEntry::with_timestamp(
            t2,
            "New",
            "v3",
            "",
            0.01,
            Some(wav_new.clone()),
        ))
        .unwrap();

    // -1 keeps everything.
    let now = SystemTime::now();
    assert_eq!(store.prune_audio_at(-1, now).unwrap(), 0);
    assert!(store.audio_path(&wav_old).exists());
    assert!(store.audio_path(&wav_new).exists());

    // Push old wav's mtime back 40 days using `touch` via file metadata?
    // Use `now + 40 days` relative to wav_old by setting wav_new? Better: set mtime via File::set_modified (std 1.75+).
    let forty_days_ago = now - Duration::from_secs(40 * 86_400);
    std::fs::OpenOptions::new()
        .write(true)
        .open(store.audio_path(&wav_old))
        .unwrap()
        .set_modified(forty_days_ago)
        .unwrap();

    // Positive retention (30 days) removes old WAV, keeps new WAV and keeps both transcripts.
    assert_eq!(store.prune_audio_at(30, now).unwrap(), 1);
    assert!(!store.audio_path(&wav_old).exists());
    assert!(store.audio_path(&wav_new).exists());
    assert_eq!(store.load().unwrap().len(), 2);

    // 0 removes all remaining audio while preserving transcripts.
    assert_eq!(store.prune_audio_at(0, now).unwrap(), 1);
    assert!(!store.audio_path(&wav_new).exists());
    assert_eq!(store.load().unwrap().len(), 2);
}
