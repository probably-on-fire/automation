//! The folder scanner.

mod common;

use std::fs;
use std::path::Path;

use aired_library::{Index, Status, scan_once, scan_once_with};

const NOW: u64 = 1_000_000_000_000;

#[test]
fn new_file_is_added() {
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 1_000);
    let mut ix = Index::open_rw(&dir).unwrap();
    let report = scan_once(&dir, &mut ix, Some(NOW));
    assert_eq!((report.added, report.updated, report.removed, report.unchanged), (1, 0, 0, 0));
    assert!(report.rejected.is_empty(), "{:?}", report.rejected);

    let row = ix.lookup("songs/a.wav", NOW).unwrap().unwrap();
    assert_eq!((row.version, row.effective_ns), (1, NOW));
    assert_eq!(row.status, Status::Ok);
    let meta = fs::metadata(dir.join("audio/songs/a.wav")).unwrap();
    assert_eq!(row.size, meta.len());
    let a = row.analysis.unwrap();
    assert_eq!(a.frames, 48_000 * 13 / 10);
    assert!(a.cue_in < a.segue_at && a.segue_at <= a.cue_out);
    assert_eq!(ix.lookup("songs/a.wav", NOW - 1).unwrap(), None);
}

#[test]
fn changed_file_gets_version_2() {
    let (_tmp, dir) = common::station();
    let path = common::write_tone(&dir, "songs/a.wav", 1_000);
    let mut ix = Index::open_rw(&dir).unwrap();
    scan_once(&dir, &mut ix, Some(NOW));

    common::write_tone(&dir, "songs/a.wav", 2_000);
    common::backdate(&path, 30);
    let report = scan_once(&dir, &mut ix, Some(NOW + 10));
    assert_eq!((report.added, report.updated, report.unchanged), (0, 1, 0));

    let v1 = ix.lookup("songs/a.wav", NOW + 9).unwrap().unwrap();
    let v2 = ix.lookup("songs/a.wav", NOW + 10).unwrap().unwrap();
    assert_eq!((v1.version, v2.version), (1, 2));
    assert_eq!(v1.analysis.unwrap().frames, 48_000 * 13 / 10);
    assert_eq!(v2.analysis.unwrap().frames, 48_000 * 23 / 10);

    // A scan whose clock is not later than the newest row still moves forward.
    fs::remove_file(&path).unwrap();
    scan_once(&dir, &mut ix, Some(NOW));
    let v3 = ix.lookup("songs/a.wav", u64::MAX).unwrap().unwrap();
    assert_eq!((v3.version, v3.effective_ns), (3, NOW + 11));
}

#[test]
fn unchanged_file_is_not_reanalysed() {
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 1_000);
    fs::copy(common::committed("truncated.mp3"), dir.join("audio/songs/bad.mp3")).unwrap();
    common::backdate(&dir.join("audio/songs/bad.mp3"), 60);
    let mut ix = Index::open_rw(&dir).unwrap();
    let mut count = 0;
    let mut counting = |p: &Path| {
        count += 1;
        aired_media::analyze(p)
    };
    scan_once_with(&dir, &mut ix, Some(NOW), &mut counting);
    let report = scan_once_with(&dir, &mut ix, Some(NOW + 1), &mut counting);
    assert_eq!(count, 2, "only the first scan analyses; a rejected file is not retried");
    assert_eq!((report.added, report.updated, report.unchanged), (0, 0, 2));
    assert!(report.rejected.is_empty());
    assert_eq!(ix.lookup("songs/a.wav", u64::MAX).unwrap().unwrap().version, 1);
}

#[test]
fn bad_file_is_rejected_with_reason() {
    let (_tmp, dir) = common::station();
    let bad = dir.join("audio/songs/bad.mp3");
    fs::create_dir_all(bad.parent().unwrap()).unwrap();
    fs::copy(common::committed("truncated.mp3"), &bad).unwrap();
    common::backdate(&bad, 60);
    let mut ix = Index::open_rw(&dir).unwrap();
    let report = scan_once(&dir, &mut ix, Some(NOW));
    assert_eq!(report.added, 1);
    assert_eq!(report.rejected.len(), 1);
    assert_eq!(report.rejected[0].0, "songs/bad.mp3");

    let row = ix.lookup("songs/bad.mp3", NOW).unwrap().unwrap();
    let Status::Rejected(why) = &row.status else { panic!("not rejected: {row:?}") };
    assert!(!why.is_empty());
    assert_eq!(why, &report.rejected[0].1);
    assert_eq!(row.analysis, None);
    assert!(ix.category("songs", NOW).unwrap().is_empty());
}

#[test]
fn panicking_analysis_is_rejected_not_fatal() {
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 1_000);
    common::write_tone(&dir, "songs/b.wav", 1_000);
    let mut ix = Index::open_rw(&dir).unwrap();
    let mut boom = |p: &Path| {
        if p.ends_with("a.wav") {
            panic!("analyser blew up");
        }
        aired_media::analyze(p)
    };
    let report = scan_once_with(&dir, &mut ix, Some(NOW), &mut boom);
    assert_eq!(report.added, 2);
    let a = ix.lookup("songs/a.wav", u64::MAX).unwrap().unwrap();
    assert!(matches!(&a.status, Status::Rejected(w) if w.contains("analyser blew up")), "{a:?}");
    assert_eq!(ix.lookup("songs/b.wav", u64::MAX).unwrap().unwrap().status, Status::Ok);
}

#[test]
fn deleted_file_gets_removed_row() {
    let (_tmp, dir) = common::station();
    let path = common::write_tone(&dir, "songs/a.wav", 1_000);
    let mut ix = Index::open_rw(&dir).unwrap();
    scan_once(&dir, &mut ix, Some(NOW));
    fs::remove_file(&path).unwrap();

    let report = scan_once(&dir, &mut ix, Some(NOW + 5));
    assert_eq!(report.removed, 1);
    let row = ix.lookup("songs/a.wav", NOW + 5).unwrap().unwrap();
    assert_eq!((row.version, row.status), (2, Status::Rejected("removed".into())));
    assert_eq!(ix.lookup("songs/a.wav", NOW + 4).unwrap().unwrap().version, 1);

    let again = scan_once(&dir, &mut ix, Some(NOW + 6));
    assert_eq!(again.removed, 0, "a removed file is not removed twice");

    // Back again: a fresh version.
    common::write_tone(&dir, "songs/a.wav", 1_000);
    let back = scan_once(&dir, &mut ix, Some(NOW + 7));
    assert_eq!(back.added, 1);
    let row = ix.lookup("songs/a.wav", NOW + 7).unwrap().unwrap();
    assert_eq!((row.version, row.status), (3, Status::Ok));
}

#[test]
fn file_still_arriving_is_left() {
    let (_tmp, dir) = common::station();
    let path = common::write_tone(&dir, "songs/a.wav", 1_000);
    common::backdate(&path, 0);
    let mut ix = Index::open_rw(&dir).unwrap();
    let report = scan_once(&dir, &mut ix, Some(NOW));
    assert_eq!((report.added, report.unchanged), (0, 0));
    assert_eq!(ix.lookup("songs/a.wav", u64::MAX).unwrap(), None);

    common::backdate(&path, 6);
    let report = scan_once(&dir, &mut ix, Some(NOW + 1));
    assert_eq!(report.added, 1);

    // A file being rewritten in place is left too, and is not reported removed.
    common::write_tone(&dir, "songs/a.wav", 2_000);
    common::backdate(&path, 1);
    let report = scan_once(&dir, &mut ix, Some(NOW + 2));
    assert_eq!((report.updated, report.removed), (0, 0));
    assert_eq!(ix.lookup("songs/a.wav", u64::MAX).unwrap().unwrap().version, 1);
}

#[test]
fn category_is_first_folder() {
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 500);
    common::write_tone(&dir, "songs/deep/er/b.wav", 500);
    common::write_tone(&dir, "top.wav", 500);
    let mut ix = Index::open_rw(&dir).unwrap();
    scan_once(&dir, &mut ix, Some(NOW));
    let cat = |p: &str| ix.lookup(p, u64::MAX).unwrap().unwrap().category;
    assert_eq!(cat("songs/a.wav"), "songs");
    assert_eq!(cat("songs/deep/er/b.wav"), "songs");
    assert_eq!(cat("top.wav"), "");
    let paths: Vec<_> = ix.category("songs", u64::MAX).unwrap().into_iter().map(|r| r.path).collect();
    assert_eq!(paths, ["songs/a.wav", "songs/deep/er/b.wav"]);
}

#[test]
fn ignores_hidden_and_non_audio_files() {
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "songs/A.WAV", 500);
    common::write_tone(&dir, "songs/.hidden.wav", 500);
    common::write_tone(&dir, ".sync/c.wav", 500);
    fs::write(dir.join("audio/songs/notes.txt"), "x").unwrap();
    fs::write(dir.join("audio/songs/noext"), "x").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.join("audio/songs/A.WAV"), dir.join("audio/songs/link.wav"))
        .unwrap();
    let mut ix = Index::open_rw(&dir).unwrap();
    let report = scan_once(&dir, &mut ix, Some(NOW));
    assert_eq!(report.added, 1, "{report:?}");
    assert!(report.rejected.is_empty(), "{:?}", report.rejected);
    assert!(ix.lookup("songs/A.WAV", NOW).unwrap().is_some());
}

#[cfg(unix)]
#[test]
fn non_utf8_name_is_reported_without_row() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let (_tmp, dir) = common::station();
    let good = common::write_tone(&dir, "songs/a.wav", 500);
    let odd = dir.join("audio/songs").join(OsStr::from_bytes(b"caf\xe9.wav"));
    fs::copy(&good, &odd).unwrap();
    common::backdate(&odd, 60);
    let mut ix = Index::open_rw(&dir).unwrap();
    let report = scan_once(&dir, &mut ix, Some(NOW));
    assert_eq!(report.added, 1);
    assert_eq!(report.rejected.len(), 1, "{:?}", report.rejected);
    assert!(report.rejected[0].0.starts_with("songs/caf"), "{:?}", report.rejected);
    assert!(report.rejected[0].1.contains("UTF-8"), "{:?}", report.rejected);
}

#[test]
fn missing_audio_folder_removes_nothing() {
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 500);
    let mut ix = Index::open_rw(&dir).unwrap();
    scan_once(&dir, &mut ix, Some(NOW));
    fs::rename(dir.join("audio"), dir.join("elsewhere")).unwrap();
    let report = scan_once(&dir, &mut ix, Some(NOW + 1));
    assert_eq!(report.removed, 0);
    assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
    assert!(report.rejected.is_empty(), "{:?}", report.rejected);
    assert_eq!(ix.lookup("songs/a.wav", u64::MAX).unwrap().unwrap().status, Status::Ok);
}

#[test]
fn rows_are_stamped_when_committed_not_when_the_scan_began() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 300);
    common::write_tone(&dir, "songs/b.wav", 300);
    let mut ix = Index::open_rw(&dir).unwrap();
    let clock = Arc::new(AtomicU64::new(1_000));
    let c = Arc::clone(&clock);
    ix.set_clock(move || c.load(Ordering::SeqCst));
    // Each analysis "takes" a million nanoseconds of the index's clock.
    let mut slow = |p: &Path| {
        clock.fetch_add(1_000_000, Ordering::SeqCst);
        aired_media::analyze(p)
    };
    let report = scan_once_with(&dir, &mut ix, None, &mut slow);
    assert_eq!(report.added, 2);
    let eff = |p: &str| ix.lookup(p, u64::MAX).unwrap().unwrap().effective_ns;
    assert_eq!(eff("songs/a.wav"), 1_001_000);
    assert_eq!(eff("songs/b.wav"), 2_001_000);
}

#[test]
fn index_errors_are_not_rejections() {
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 300);
    drop(Index::open_rw(&dir).unwrap());
    let mut ro = Index::open_ro(&dir).unwrap();
    let report = scan_once(&dir, &mut ro, None);
    assert_eq!(report.added, 0);
    assert!(report.rejected.is_empty(), "{:?}", report.rejected);
    assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
    assert!(report.errors[0].starts_with("songs/a.wav: "), "{:?}", report.errors);
}
