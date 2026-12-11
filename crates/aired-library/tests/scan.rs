//! The folder scanner.

mod common;

use std::fs;
use std::path::Path;

use aired_library::{
    Folders, Index, MASS_REMOVAL_MIN, Status, WatchMemory, run_pass, scan_applying_removals, scan_once, scan_once_with,
    watch_pass,
};
use aired_media::MediaError;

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
    // Another file stays: a folder left with no audio file at all removes nothing.
    common::write_tone(&dir, "keep/k.wav", 300);
    let path = common::write_tone(&dir, "songs/a.wav", 1_000);
    let mut ix = Index::open_rw(&dir).unwrap();
    scan_once(&dir, &mut ix, Some(NOW));

    common::write_tone(&dir, "songs/a.wav", 2_000);
    common::backdate(&path, 30);
    let report = scan_once(&dir, &mut ix, Some(NOW + 10));
    assert_eq!((report.added, report.updated, report.unchanged), (0, 1, 1));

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
    let mut counting = |p: &Path, d: &Path| {
        count += 1;
        aired_media::write_store_file(p, d)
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
    let mut boom = |p: &Path, d: &Path| {
        if p.ends_with("a.wav") {
            panic!("analyser blew up");
        }
        aired_media::write_store_file(p, d)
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
    // Another file stays: a folder left with no audio file at all removes nothing.
    common::write_tone(&dir, "keep/k.wav", 300);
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

/// Every format the decoder plays is picked up by the scanner, whatever the case of its
/// extension (added 2026-12-05 with MPEG-in-WAV, MP2, AIFF, CAF/ALAC, ADPCM and Opus).
#[test]
fn every_supported_extension_is_scanned() {
    let (_tmp, dir) = common::station();
    let songs = dir.join("audio/songs");
    fs::create_dir_all(&songs).unwrap();
    let files = [
        ("tone-48k-stereo-mp2.wav", "a.wav"),
        ("tone-48k-stereo.mp2", "b.MP2"),
        ("tone-48k-stereo.mp2", "c.mpa"),
        ("tone-48k-stereo.mp2", "d.Mp1"),
        ("tone-22k-mono.aiff", "e.AIFF"),
        ("tone-22k-mono.aiff", "f.aif"),
        ("tone-16k-mono-sowt.aifc", "g.aifc"),
        ("tone-22k-mono-alac.caf", "h.CAF"),
        ("tone-48k-stereo.opus", "i.opus"),
        ("tone-48k-stereo.ogg", "j.OGA"),
        ("tone-22k-stereo-alac.m4a", "k.m4a"),
    ];
    for (from, to) in files {
        let path = songs.join(to);
        fs::copy(common::committed(from), &path).unwrap();
        common::backdate(&path, 60);
    }
    let mut ix = Index::open_rw(&dir).unwrap();
    let report = scan_once(&dir, &mut ix, Some(NOW));
    assert_eq!(report.added as usize, files.len(), "{report:?}");
    // c.mpa and d.Mp1 hold layer II: the decoder reads what is in the file, not its name.
    assert!(report.rejected.is_empty(), "{:?}", report.rejected);
    for (_, to) in files {
        let row = ix.lookup(&format!("songs/{to}"), u64::MAX).unwrap().unwrap_or_else(|| panic!("{to}: no row"));
        assert_eq!(row.status, Status::Ok, "{to}");
    }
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
    let mut slow = |p: &Path, d: &Path| {
        clock.fetch_add(1_000_000, Ordering::SeqCst);
        aired_media::write_store_file(p, d)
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

/// One watch pass with the real analyser, stamped at `at`.
fn watch(dir: &Path, ix: &mut Index, memory: &mut WatchMemory, at: u64) -> aired_library::ScanReport {
    watch_pass(dir, ix, Some(at), memory, &mut aired_media::write_store_file, &|| false)
}

#[test]
fn watch_analyses_a_file_only_once_two_passes_agree() {
    let (_tmp, dir) = common::station();
    // Copied with its old modification time kept (as robocopy or rsync -t do): it looks
    // settled, but a watch still waits for a second look.
    let path = common::write_tone(&dir, "songs/a.wav", 1_000);
    let mut ix = Index::open_rw(&dir).unwrap();
    let mut memory = WatchMemory::default();
    let r = watch(&dir, &mut ix, &mut memory, NOW);
    assert_eq!((r.added, r.waiting), (0, 1));
    assert_eq!(ix.lookup("songs/a.wav", u64::MAX).unwrap(), None);

    // Still growing at the next look (same old mtime, bigger file): waits again.
    common::write_tone(&dir, "songs/a.wav", 2_000);
    common::backdate(&path, 60);
    let r = watch(&dir, &mut ix, &mut memory, NOW + 1);
    assert_eq!((r.added, r.waiting), (0, 1));

    // Unchanged since the last look: analysed.
    let r = watch(&dir, &mut ix, &mut memory, NOW + 2);
    assert_eq!((r.added, r.waiting), (1, 0));
    assert_eq!(ix.lookup("songs/a.wav", u64::MAX).unwrap().unwrap().analysis.unwrap().frames, 48_000 * 23 / 10);

    // A change to a known file waits one pass too, and the old row stays meanwhile.
    common::write_tone(&dir, "songs/a.wav", 1_000);
    let r = watch(&dir, &mut ix, &mut memory, NOW + 3);
    assert_eq!((r.updated, r.waiting, r.removed), (0, 1, 0));
    assert_eq!(ix.lookup("songs/a.wav", u64::MAX).unwrap().unwrap().version, 1);
    let r = watch(&dir, &mut ix, &mut memory, NOW + 4);
    assert_eq!((r.updated, r.waiting), (1, 0));
}

#[test]
fn io_error_while_analysing_is_retried_not_rejected() {
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 500);
    let mut ix = Index::open_rw(&dir).unwrap();
    let mut flaky = |_: &Path, _: &Path| -> Result<aired_media::StoreWritten, MediaError> {
        Err(MediaError::Io(std::io::Error::other("the share went away")))
    };
    let r = scan_once_with(&dir, &mut ix, Some(NOW), &mut flaky);
    assert_eq!((r.added, r.rejected.len(), r.errors.len()), (0, 0, 1), "{r:?}");
    assert!(r.errors[0].starts_with("songs/a.wav: ") && r.errors[0].contains("the share went away"), "{r:?}");
    assert_eq!(ix.lookup("songs/a.wav", u64::MAX).unwrap(), None);

    // The next scan tries again.
    let r = scan_once(&dir, &mut ix, Some(NOW + 1));
    assert_eq!(r.added, 1);
    assert_eq!(ix.lookup("songs/a.wav", u64::MAX).unwrap().unwrap().status, Status::Ok);

    // In a watch too.
    common::write_tone(&dir, "songs/b.wav", 500);
    let mut memory = WatchMemory::default();
    let mut pass = |f: &mut dyn FnMut(&Path, &Path) -> Result<aired_media::StoreWritten, MediaError>, at| {
        watch_pass(&dir, &mut ix, Some(at), &mut memory, f, &|| false)
    };
    assert_eq!(pass(&mut flaky, NOW + 2).waiting, 1);
    let r = pass(&mut flaky, NOW + 3);
    assert_eq!((r.added, r.errors.len()), (0, 1), "{r:?}");
    assert_eq!(pass(&mut aired_media::write_store_file, NOW + 4).added, 1);
}

fn library_of(dir: &Path, n: usize) {
    for i in 0..n {
        common::write_tone(dir, &format!("songs/{i:02}.wav"), 300);
    }
}

fn live_count(ix: &Index) -> usize {
    ix.rows(u64::MAX).unwrap().iter().filter(|r| r.status == Status::Ok).count()
}

/// Moves `audio/` aside and leaves an empty folder in its place (an unmounted share's mount
/// point), or puts it back.
fn unmount(dir: &Path) {
    fs::rename(dir.join("audio"), dir.join("away")).unwrap();
    fs::create_dir(dir.join("audio")).unwrap();
}

fn remount(dir: &Path) {
    fs::remove_dir(dir.join("audio")).unwrap();
    fs::rename(dir.join("away"), dir.join("audio")).unwrap();
}

#[test]
fn an_empty_audio_folder_never_removes_the_library() {
    let n = MASS_REMOVAL_MIN + 2;
    let (_tmp, dir) = common::station();
    library_of(&dir, n);
    let mut ix = Index::open_rw(&dir).unwrap();
    assert_eq!(scan_once(&dir, &mut ix, Some(NOW)).added as usize, n);

    unmount(&dir);
    let mut memory = WatchMemory::default();
    for pass in 1..=5 {
        let r = watch(&dir, &mut ix, &mut memory, NOW + pass);
        assert_eq!((r.removed, r.held as usize), (0, n), "pass {pass}: {r:?}");
        // Held on every pass, reported once a minute (the passes here are milliseconds apart).
        let reported = r.errors.iter().any(|e| e.contains("vanished at once") && e.contains("holds no audio file"));
        assert_eq!(reported, pass == 1, "pass {pass}: {r:?}");
    }
    assert_eq!(live_count(&ix), n);

    // A missing folder holds them too (nothing under an unreadable folder is removed).
    fs::remove_dir(dir.join("audio")).unwrap();
    let r = watch(&dir, &mut ix, &mut memory, NOW + 6);
    assert_eq!(r.removed, 0, "{r:?}");
    fs::create_dir(dir.join("audio")).unwrap();

    // It comes back: rows untouched, nothing re-analysed.
    remount(&dir);
    let mut calls = 0;
    let mut counting = |p: &Path, d: &Path| {
        calls += 1;
        aired_media::write_store_file(p, d)
    };
    let r = watch_pass(&dir, &mut ix, Some(NOW + 7), &mut memory, &mut counting, &|| false);
    assert_eq!((r.removed, r.held, r.unchanged as usize), (0, 0, n), "{r:?}");
    assert_eq!(calls, 0);
    for i in 0..n {
        assert_eq!(ix.lookup(&format!("songs/{i:02}.wav"), u64::MAX).unwrap().unwrap().version, 1);
    }
}

/// The empty-folder guard holds a small library too (3 files, far below the mass-removal size):
/// a one-shot scan and every watch pass hold them while the folder is empty, and when it comes
/// back they are all there, untouched. Only `--apply-removals` marks them removed.
#[test]
fn an_empty_audio_folder_never_removes_a_small_library_either() {
    let (_tmp, dir) = common::station();
    library_of(&dir, 3);
    let mut ix = Index::open_rw(&dir).unwrap();
    assert_eq!(scan_once(&dir, &mut ix, Some(NOW)).added, 3);

    unmount(&dir);
    let r = scan_once(&dir, &mut ix, Some(NOW + 1));
    assert_eq!((r.removed, r.held), (0, 3), "{r:?}");
    assert!(r.errors.iter().any(|e| e.contains("holds no audio file")), "{r:?}");
    let mut memory = WatchMemory::default();
    for pass in 2..=6 {
        let r = watch(&dir, &mut ix, &mut memory, NOW + pass);
        assert_eq!((r.removed, r.held), (0, 3), "pass {pass}: {r:?}");
    }
    assert_eq!(live_count(&ix), 3);

    remount(&dir);
    let r = watch(&dir, &mut ix, &mut memory, NOW + 7);
    assert_eq!((r.removed, r.held, r.unchanged), (0, 0, 3), "{r:?}");
    for i in 0..3 {
        assert_eq!(ix.lookup(&format!("songs/{i:02}.wav"), u64::MAX).unwrap().unwrap().version, 1);
    }

    // Asked to, a one-shot scan removes them from an empty folder.
    unmount(&dir);
    let r = scan_applying_removals(&dir, &mut ix, Some(NOW + 8), &mut aired_media::write_store_file, &|| false);
    assert_eq!((r.removed, r.held), (3, 0), "{r:?}");
    assert_eq!(live_count(&ix), 0);
}

#[test]
fn a_folder_emptied_but_for_a_few_files_is_removed_after_two_confirming_passes() {
    let n = MASS_REMOVAL_MIN + 8;
    let (_tmp, dir) = common::station();
    library_of(&dir, n);
    let mut ix = Index::open_rw(&dir).unwrap();
    scan_once(&dir, &mut ix, Some(NOW));
    for i in 2..n {
        fs::remove_file(dir.join(format!("audio/songs/{i:02}.wav"))).unwrap();
    }
    let mut memory = WatchMemory::default();
    // First seen: held. Then two passes in a row find the same files gone: removed on the second.
    let r = watch(&dir, &mut ix, &mut memory, NOW + 1);
    assert_eq!((r.removed, r.held as usize), (0, n - 2), "{r:?}");
    assert!(r.errors.iter().any(|e| e.contains("2 more passes")), "{r:?}");
    assert_eq!(watch(&dir, &mut ix, &mut memory, NOW + 2).removed, 0);
    let r = watch(&dir, &mut ix, &mut memory, NOW + 3);
    assert_eq!((r.removed as usize, r.held), (n - 2, 0), "{r:?}");
    assert_eq!(live_count(&ix), 2);

    // A changing set starts the count again.
    let (_tmp2, dir2) = common::station();
    library_of(&dir2, n);
    let mut ix2 = Index::open_rw(&dir2).unwrap();
    scan_once(&dir2, &mut ix2, Some(NOW));
    let mut memory = WatchMemory::default();
    for i in 3..n {
        fs::remove_file(dir2.join(format!("audio/songs/{i:02}.wav"))).unwrap();
    }
    assert_eq!(watch(&dir2, &mut ix2, &mut memory, NOW + 1).removed, 0);
    fs::remove_file(dir2.join("audio/songs/02.wav")).unwrap();
    assert_eq!(watch(&dir2, &mut ix2, &mut memory, NOW + 2).removed, 0);
    assert_eq!(watch(&dir2, &mut ix2, &mut memory, NOW + 3).removed, 0);
    assert_eq!(watch(&dir2, &mut ix2, &mut memory, NOW + 4).removed as usize, n - 2);
}

#[test]
fn apply_removals_forces_a_held_removal_in_a_one_shot_scan() {
    let n = MASS_REMOVAL_MIN + 2;
    let (_tmp, dir) = common::station();
    library_of(&dir, n);
    let mut ix = Index::open_rw(&dir).unwrap();
    scan_once(&dir, &mut ix, Some(NOW));
    unmount(&dir);
    assert_eq!(scan_once(&dir, &mut ix, Some(NOW + 1)).held as usize, n);
    let r = scan_applying_removals(&dir, &mut ix, Some(NOW + 2), &mut aired_media::write_store_file, &|| false);
    assert_eq!((r.removed as usize, r.held), (n, 0), "{r:?}");
    assert_eq!(live_count(&ix), 0);
}

/// A file that ends too early to read (an I/O "unexpected end of file" from the decoder) is
/// the file's fault: rejected, not retried forever. Permission, gone-missing and device errors
/// stay transient.
#[test]
fn a_cut_file_is_rejected_but_other_io_errors_are_retried() {
    use std::io::{Error, ErrorKind};
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 500);
    let mut ix = Index::open_rw(&dir).unwrap();
    for kind in [ErrorKind::PermissionDenied, ErrorKind::NotFound, ErrorKind::Other] {
        let mut failing = |_: &Path, _: &Path| -> Result<aired_media::StoreWritten, MediaError> { Err(MediaError::Io(Error::new(kind, "x"))) };
        let r = scan_once_with(&dir, &mut ix, Some(NOW), &mut failing);
        assert_eq!((r.added, r.errors.len()), (0, 1), "{kind:?}: {r:?}");
    }
    for kind in [ErrorKind::UnexpectedEof, ErrorKind::InvalidData] {
        let (_tmp, dir) = common::station();
        common::write_tone(&dir, "songs/a.wav", 500);
        let mut ix = Index::open_rw(&dir).unwrap();
        let mut failing = |_: &Path, _: &Path| -> Result<aired_media::StoreWritten, MediaError> { Err(MediaError::Io(Error::new(kind, "end of stream"))) };
        let r = scan_once_with(&dir, &mut ix, Some(NOW), &mut failing);
        assert_eq!((r.added, r.rejected.len(), r.errors.len()), (1, 1, 0), "{kind:?}: {r:?}");
    }

    // Real files: a CAF and an MP4 cut before their index (packet table, moov).
    let (_tmp, dir) = common::station();
    let songs = dir.join("audio/songs");
    fs::create_dir_all(&songs).unwrap();
    for name in ["tone-22k-mono-alac.caf", "tone-22k-stereo-alac.m4a"] {
        let bytes = fs::read(common::committed(name)).unwrap();
        let path = songs.join(name);
        fs::write(&path, &bytes[..bytes.len() * 6 / 10]).unwrap();
        common::backdate(&path, 60);
    }
    let mut ix = Index::open_rw(&dir).unwrap();
    let r = scan_once(&dir, &mut ix, Some(NOW));
    assert_eq!((r.rejected.len(), r.errors.len()), (2, 0), "{r:?}");
}

#[test]
fn one_shot_scan_never_applies_a_mass_removal_but_small_ones_go_through() {
    let n = MASS_REMOVAL_MIN + 2;
    let (_tmp, dir) = common::station();
    library_of(&dir, n);
    let mut ix = Index::open_rw(&dir).unwrap();
    scan_once(&dir, &mut ix, Some(NOW));

    // One file of twelve: removed at once.
    fs::remove_file(dir.join("audio/songs/00.wav")).unwrap();
    assert_eq!(scan_once(&dir, &mut ix, Some(NOW + 1)).removed, 1);

    // All the rest: held, scan after scan.
    fs::remove_dir_all(dir.join("audio/songs")).unwrap();
    for at in [NOW + 2, NOW + 3] {
        let r = scan_once(&dir, &mut ix, Some(at));
        assert_eq!((r.removed, r.held as usize), (0, n - 1), "{r:?}");
        assert!(!r.errors.is_empty());
    }
    assert_eq!(live_count(&ix), n - 1);
}

#[test]
fn ten_or_fewer_or_under_half_vanishing_is_removed_at_once() {
    let (_tmp, dir) = common::station();
    library_of(&dir, MASS_REMOVAL_MIN);
    // Another file stays: a folder left with no audio file at all removes nothing.
    common::write_tone(&dir, "keep/k.wav", 300);
    let mut ix = Index::open_rw(&dir).unwrap();
    scan_once(&dir, &mut ix, Some(NOW));
    fs::remove_dir_all(dir.join("audio/songs")).unwrap();
    let r = scan_once(&dir, &mut ix, Some(NOW + 1));
    assert_eq!((r.removed as usize, r.held), (MASS_REMOVAL_MIN, 0), "{r:?}");
}

#[test]
fn file_back_unchanged_reuses_its_last_analysis() {
    let (_tmp, dir) = common::station();
    // Another file stays: a folder left with no audio file at all removes nothing.
    common::write_tone(&dir, "keep/k.wav", 300);
    common::write_tone(&dir, "songs/a.wav", 800);
    let mut ix = Index::open_rw(&dir).unwrap();
    scan_once(&dir, &mut ix, Some(NOW));
    let v1 = ix.lookup("songs/a.wav", u64::MAX).unwrap().unwrap();

    // Moved away (a rename keeps the modification time) and back.
    fs::rename(dir.join("audio/songs/a.wav"), dir.join("a.wav")).unwrap();
    assert_eq!(scan_once(&dir, &mut ix, Some(NOW + 1)).removed, 1);
    fs::rename(dir.join("a.wav"), dir.join("audio/songs/a.wav")).unwrap();
    let calls = std::cell::Cell::new(0);
    let mut counting = |p: &Path, d: &Path| {
        calls.set(calls.get() + 1);
        aired_media::write_store_file(p, d)
    };
    // Even a watch, which would otherwise wait a pass, takes it at once.
    let mut memory = WatchMemory::default();
    let r = watch_pass(&dir, &mut ix, Some(NOW + 2), &mut memory, &mut counting, &|| false);
    assert_eq!((r.added, r.waiting, calls.get()), (1, 0, 0), "{r:?}");
    let v3 = ix.lookup("songs/a.wav", u64::MAX).unwrap().unwrap();
    assert_eq!((v3.version, &v3.status, &v3.analysis), (3, &Status::Ok, &v1.analysis));

    // Back with different content: analysed as usual.
    fs::remove_file(dir.join("audio/songs/a.wav")).unwrap();
    scan_once(&dir, &mut ix, Some(NOW + 3));
    common::write_tone(&dir, "songs/a.wav", 1_200);
    let r = scan_once_with(&dir, &mut ix, Some(NOW + 4), &mut counting);
    assert_eq!((r.added, calls.get()), (1, 1));
}

/// The audio folder may be anywhere (another disk, a share): the index names files by their
/// path inside it, the store and the index stay in the station folder, and a watch over it
/// behaves as over `<station>/audio`.
#[test]
fn a_watch_reads_an_audio_folder_elsewhere() {
    let (tmp, dir) = common::station();
    // `write_tone` writes under `<folder>/audio`: the share's audio folder is
    // `<tmp>/music-share/audio`, outside the station folder.
    let share = tmp.path().join("music-share");
    let elsewhere = share.join("audio");
    common::write_tone(&share, "songs/a.wav", 300);
    let folders = Folders::with_audio(&dir, Some(&elsewhere));
    let mut ix = Index::open_rw(&dir).unwrap();
    let mut memory = WatchMemory::default();
    let pass = |ix: &mut Index, memory: &mut WatchMemory, at: u64| {
        run_pass(&folders, ix, Some(at), Some(memory), &mut aired_media::write_store_file, &|| false, false, &mut |_| {})
    };
    assert_eq!(pass(&mut ix, &mut memory, NOW).waiting, 1);
    let r = pass(&mut ix, &mut memory, NOW + 1);
    assert_eq!((r.added, r.errors.len()), (1, 0), "{r:?}");
    let row = ix.lookup("songs/a.wav", u64::MAX).unwrap().unwrap();
    assert_eq!((row.status, row.category.as_str()), (Status::Ok, "songs"));
    assert!(dir.join("store").join(row.store_file.unwrap()).is_file());
    // `<station>/audio` (empty here) is not looked at: nothing is removed.
    let r = pass(&mut ix, &mut memory, NOW + 2);
    assert_eq!((r.unchanged, r.removed), (1, 0));
    // Gone from the folder elsewhere: removed.
    fs::remove_file(elsewhere.join("songs/a.wav")).unwrap();
    common::write_tone(&share, "songs/keep.wav", 300);
    let r = pass(&mut ix, &mut memory, NOW + 3);
    assert_eq!(r.removed, 1, "{r:?}");
}

/// A pass says how far it has got after each audio file it handles, so a pass that runs for
/// hours (a first import) can show it is alive.
#[test]
fn a_pass_tells_its_progress_file_by_file() {
    let (_tmp, dir) = common::station();
    for i in 0..5 {
        common::write_tone(&dir, &format!("songs/s{i}.wav"), 200);
    }
    let mut ix = Index::open_rw(&dir).unwrap();
    let mut seen = Vec::new();
    let mut convert = |s: &Path, d: &Path| aired_media::write_store_file(s, d);
    let folders = Folders::of(&dir);
    let r = run_pass(&folders, &mut ix, Some(NOW), None, &mut convert, &|| false, false, &mut |p| seen.push((p.done, p.total)));
    assert_eq!(r.added, 5);
    let (walking, handling) = seen.split_at(seen.len() - 6);
    assert_eq!(handling, [(0, 5), (1, 5), (2, 5), (3, 5), (4, 5), (5, 5)]);
    // Before that, while the folders are walked: told at every entry (`songs/` and its five
    // files, each at least once), with the audio files found so far.
    assert!(walking.len() >= 6, "{walking:?}");
    assert!(walking.iter().all(|&(done, _)| done == 0), "{walking:?}");
    assert!(walking.windows(2).all(|w| w[0].1 <= w[1].1), "{walking:?}");
    assert_eq!(walking.last().map(|w| w.1), Some(4), "{walking:?}");
    // Unchanged files count too.
    seen.clear();
    run_pass(&folders, &mut ix, Some(NOW + 1), None, &mut convert, &|| false, false, &mut |p| seen.push((p.done, p.total)));
    assert_eq!(seen.last(), Some(&(5, 5)));
    assert_eq!(seen.iter().filter(|p| p.0 > 0).count(), 5);
}

/// A walk of folders that holds no audio file at all is still told, entry by entry: a large
/// tree on a slow share takes time whatever is in it.
#[test]
fn a_walk_tells_its_progress_even_with_nothing_found() {
    let (_tmp, dir) = common::station();
    for i in 0..20 {
        fs::create_dir_all(dir.join("audio").join(format!("empty{i:02}"))).unwrap();
    }
    let mut ix = Index::open_rw(&dir).unwrap();
    let mut seen = 0;
    let mut convert = |s: &Path, d: &Path| aired_media::write_store_file(s, d);
    run_pass(&Folders::of(&dir), &mut ix, Some(NOW), None, &mut convert, &|| false, false, &mut |_| seen += 1);
    assert!(seen >= 20, "told {seen} times");
}
