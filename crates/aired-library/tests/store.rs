//! The library's own converted copies: one store file per ok row, kept 8 days when superseded.

mod common;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use aired_library::{
    Index, IndexError, KEEP_OLD_NS, Status, WatchMemory, missing_store_files, missing_store_files_with, scan_once,
    scan_with_space, store_is_away, store_is_away_with, store_name, sweep, sweep_with,
    wall_clock_ns, watch_pass_with_space,
};
use aired_media::{StoreReader, write_store_file};

const NOW: u64 = 1_000_000_000_000;
const HOUR_NS: u64 = 3600 * 1_000_000_000;

/// Every regular file under `dir`, recursively.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(dir) else { return out };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(files_under(&p));
        } else {
            out.push(p);
        }
    }
    out
}

fn store_file_of(ix: &Index, path: &str, as_of: u64) -> String {
    ix.lookup(path, as_of).unwrap().unwrap().store_file.expect("an ok row has a store file")
}

#[test]
fn scan_converts_then_commits() {
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 1_000);
    common::write_tone_as(&dir, "songs/b.wav", 700, 44_100, 1);
    let mut ix = Index::open_rw(&dir).unwrap();
    let report = scan_once(&dir, &mut ix, Some(NOW));
    assert_eq!((report.added, report.converted, report.disk_full), (2, 2, 0));
    assert!(report.errors.is_empty(), "{:?}", report.errors);

    for row in ix.rows(NOW).unwrap() {
        assert_eq!(row.status, Status::Ok);
        let name = row.store_file.as_deref().unwrap();
        let reader = StoreReader::open(&dir.join("store").join(name)).unwrap();
        assert_eq!(reader.frames(), row.analysis.unwrap().frames, "{}", row.path);
    }
    assert_eq!(files_under(&dir.join("store")).len(), 2, "no .tmp files left");
}

#[test]
fn changed_source_gets_new_store_file() {
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "keep/k.wav", 300);
    let path = common::write_tone(&dir, "songs/a.wav", 1_000);
    let mut ix = Index::open_rw(&dir).unwrap();
    scan_once(&dir, &mut ix, Some(NOW));
    let first = store_file_of(&ix, "songs/a.wav", u64::MAX);

    common::write_tone(&dir, "songs/a.wav", 2_000);
    common::backdate(&path, 30);
    let report = scan_once(&dir, &mut ix, Some(NOW + 10));
    assert_eq!(report.updated, 1);
    let second = store_file_of(&ix, "songs/a.wav", u64::MAX);
    assert_ne!(first, second);
    assert_eq!(second, store_name("songs/a.wav", 2));
    assert!(dir.join("store").join(&first).exists(), "version 1's file is kept");
    assert!(dir.join("store").join(&second).exists());
}

#[test]
fn sweep_keeps_8_days() {
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "keep/k.wav", 300);
    let path = common::write_tone(&dir, "songs/a.wav", 1_000);
    let mut ix = Index::open_rw(&dir).unwrap();
    scan_once(&dir, &mut ix, Some(NOW));
    let first = store_file_of(&ix, "songs/a.wav", u64::MAX);
    common::write_tone(&dir, "songs/a.wav", 2_000);
    common::backdate(&path, 30);
    scan_once(&dir, &mut ix, Some(NOW + 10));
    let second = store_file_of(&ix, "songs/a.wav", u64::MAX);

    // The files are fresh on disk, so only the rows' time matters here.
    assert_eq!(sweep(&dir, &ix, NOW + 10 + 191 * HOUR_NS).unwrap(), 0);
    assert!(dir.join("store").join(&first).exists());
    assert_eq!(sweep(&dir, &ix, NOW + 10 + 193 * HOUR_NS).unwrap(), 1);
    assert!(!dir.join("store").join(&first).exists(), "the superseded file is gone");
    assert!(dir.join("store").join(&second).exists(), "the current file stays");
    assert!(dir.join("store").join(store_file_of(&ix, "keep/k.wav", NOW)).exists());
}

#[test]
fn sweep_deletes_old_orphans_only() {
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 300);
    let mut ix = Index::open_rw(&dir).unwrap();
    scan_once(&dir, &mut ix, None);
    let current = dir.join("store").join(store_file_of(&ix, "songs/a.wav", u64::MAX));

    let aged = |name: &str, hours: u64| {
        let p = dir.join("store/ab").join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, b"x").unwrap();
        let t = SystemTime::now() - Duration::from_secs(hours * 3600);
        fs::File::options().write(true).open(&p).unwrap().set_modified(t).unwrap();
        p
    };
    let old = aged("old.wav", 193);
    let old_tmp = aged("half.wav.tmp", 193);
    let fresh = aged("fresh.wav.tmp", 49);

    assert_eq!(sweep(&dir, &ix, wall_clock_ns()).unwrap(), 2);
    assert!(!old.exists() && !old_tmp.exists());
    assert!(fresh.exists(), "a conversion in progress is kept");
    assert!(current.exists());
}

#[test]
fn sweep_never_deletes_a_current_ok_files_however_old() {
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 300);
    let mut ix = Index::open_rw(&dir).unwrap();
    scan_once(&dir, &mut ix, Some(NOW));
    let current = dir.join("store").join(store_file_of(&ix, "songs/a.wav", NOW));
    let t = SystemTime::now() - Duration::from_secs(1000 * 3600);
    fs::File::options().write(true).open(&current).unwrap().set_modified(t).unwrap();
    assert_eq!(sweep(&dir, &ix, NOW + 1000 * HOUR_NS).unwrap(), 0);
    assert!(current.exists());
    assert_eq!(KEEP_OLD_NS, 8 * 24 * 3600 * 1_000_000_000);
}

#[test]
fn disk_full_rejects_and_retries() {
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 300);
    let mut ix = Index::open_rw(&dir).unwrap();
    let mut convert = |s: &Path, d: &Path| write_store_file(s, d);

    let none = |_: &Path| -> io::Result<u64> { Ok(0) };
    let r = scan_with_space(&dir, &mut ix, Some(NOW), &mut convert, &none);
    assert_eq!((r.added, r.disk_full, r.converted), (1, 1, 0));
    assert_eq!(r.rejected, vec![("songs/a.wav".to_string(), "disk full".to_string())]);
    let row = ix.lookup("songs/a.wav", u64::MAX).unwrap().unwrap();
    assert_eq!((row.version, row.status, row.store_file), (1, Status::Rejected("disk full".into()), None));
    assert!(files_under(&dir.join("store")).is_empty());

    // Still no room: tried again, no second rejected row.
    let r = scan_with_space(&dir, &mut ix, Some(NOW + 1), &mut convert, &none);
    assert_eq!((r.added, r.updated, r.disk_full, r.unchanged), (0, 0, 1, 0));
    assert!(r.rejected.is_empty(), "{:?}", r.rejected);
    assert_eq!(ix.lookup("songs/a.wav", u64::MAX).unwrap().unwrap().version, 1);

    // Room again: an ok row follows.
    let lots = |_: &Path| -> io::Result<u64> { Ok(u64::MAX) };
    let r = scan_with_space(&dir, &mut ix, Some(NOW + 2), &mut convert, &lots);
    assert_eq!((r.updated, r.converted, r.disk_full), (1, 1, 0));
    let row = ix.lookup("songs/a.wav", u64::MAX).unwrap().unwrap();
    assert_eq!((row.version, &row.status), (2, &Status::Ok));
    assert!(dir.join("store").join(row.store_file.unwrap()).exists());

    // And it is settled now.
    let r = scan_with_space(&dir, &mut ix, Some(NOW + 3), &mut convert, &none);
    assert_eq!((r.unchanged, r.disk_full), (1, 0));
}

#[test]
fn watch_retries_a_disk_full_file_on_later_passes() {
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 300);
    let mut ix = Index::open_rw(&dir).unwrap();
    let mut memory = WatchMemory::default();
    let mut convert = |s: &Path, d: &Path| write_store_file(s, d);
    let none = |_: &Path| -> io::Result<u64> { Ok(0) };
    let lots = |_: &Path| -> io::Result<u64> { Ok(u64::MAX) };
    let mut go = |free: &dyn Fn(&Path) -> io::Result<u64>, at| {
        watch_pass_with_space(&dir, &mut ix, Some(at), &mut memory, &mut convert, free, &|| false)
    };
    assert_eq!(go(&none, NOW).waiting, 1, "first sight: waits for a second pass");
    assert_eq!(go(&none, NOW + 1).disk_full, 1);
    let r = go(&none, NOW + 2);
    assert_eq!((r.disk_full, r.added, r.updated), (1, 0, 0));
    let r = go(&lots, NOW + 3);
    assert_eq!((r.updated, r.converted), (1, 1));
    assert_eq!(ix.lookup("songs/a.wav", u64::MAX).unwrap().unwrap().version, 2);
}

#[test]
fn conversion_failure_leaves_nothing() {
    let (_tmp, dir) = common::station();
    let bad = dir.join("audio/songs/bad.mp3");
    fs::create_dir_all(bad.parent().unwrap()).unwrap();
    fs::copy(common::committed("truncated.mp3"), &bad).unwrap();
    common::backdate(&bad, 60);
    let mut ix = Index::open_rw(&dir).unwrap();
    let r = scan_once(&dir, &mut ix, Some(NOW));
    assert_eq!((r.added, r.rejected.len(), r.converted), (1, 1, 0));
    let row = ix.lookup("songs/bad.mp3", NOW).unwrap().unwrap();
    assert!(matches!(row.status, Status::Rejected(_)));
    assert_eq!(row.store_file, None);
    assert!(files_under(&dir.join("store")).is_empty());
}

#[test]
fn old_schema_is_refused() {
    let (_tmp, dir) = common::station();
    {
        let conn = rusqlite::Connection::open(dir.join("library.sqlite")).unwrap();
        conn.execute_batch("CREATE TABLE files (path TEXT); PRAGMA user_version = 1;").unwrap();
    }
    let err = Index::open_rw(&dir).err().expect("refused");
    assert!(matches!(err, IndexError::OldSchema), "{err}");
    let text = err.to_string();
    assert!(text.contains("library.sqlite") && text.contains("delete") && text.contains("rescan"), "{text}");
    assert!(matches!(Index::open_ro(&dir).err(), Some(IndexError::OldSchema)));
}

#[test]
fn store_name_is_stable() {
    assert_eq!(store_name("songs/a.wav", 1), "a8/a86656119823ec2a.wav");
    assert_eq!(store_name("songs/a.wav", 2), "a8/a86655119823ea77.wav");
    assert_eq!(store_name("songs/b.wav", 1), "4c/4c2efce1994d68cb.wav");
    assert_eq!(store_name("", 1), "08/08329707b4eb896a.wav");
    assert_ne!(store_name("songs/a.wav", 1), store_name("songs/b.wav", 1));
    assert_ne!(store_name("songs/a.wav", 1), store_name("songs/a.wav", 2));
}

/// v1 ok (file F), v2 removed, v3 ok again; returns (dir, F, v3's file).
fn removed_then_back(same_content: bool) -> (tempfile::TempDir, PathBuf, Index, String, String) {
    let (tmp, dir) = common::station();
    common::write_tone(&dir, "keep/k.wav", 300);
    let path = common::write_tone(&dir, "songs/a.wav", 1_000);
    let mut ix = Index::open_rw(&dir).unwrap();
    scan_once(&dir, &mut ix, Some(NOW));
    let f = store_file_of(&ix, "songs/a.wav", u64::MAX);
    let saved = fs::read(&path).unwrap();
    let mtime = fs::metadata(&path).unwrap().modified().unwrap();
    fs::remove_file(&path).unwrap();
    scan_once(&dir, &mut ix, Some(NOW + 10));
    if same_content {
        fs::write(&path, saved).unwrap();
        fs::File::options().write(true).open(&path).unwrap().set_modified(mtime).unwrap();
    } else {
        common::write_tone(&dir, "songs/a.wav", 2_000);
    }
    scan_once(&dir, &mut ix, Some(NOW + 20));
    let v3 = store_file_of(&ix, "songs/a.wav", u64::MAX);
    (tmp, dir, ix, f, v3)
}

#[test]
fn sweep_keeps_the_file_when_removed_then_restored_reusing_it() {
    let (_tmp, dir, ix, f, v3) = removed_then_back(true);
    assert_eq!(ix.lookup("songs/a.wav", u64::MAX).unwrap().unwrap().version, 3);
    assert_eq!(f, v3, "the restored file reuses the store file");
    sweep(&dir, &ix, NOW + 20 + 193 * HOUR_NS).unwrap();
    assert!(dir.join("store").join(&f).exists());
}

#[test]
fn sweep_deletes_old_file_when_removed_then_restored_with_a_different_one() {
    let (_tmp, dir, ix, f, v3) = removed_then_back(false);
    assert_ne!(f, v3);
    assert_eq!(sweep(&dir, &ix, NOW + 20 + 193 * HOUR_NS).unwrap(), 1);
    assert!(!dir.join("store").join(&f).exists());
    assert!(dir.join("store").join(&v3).exists());
}

#[test]
fn sweep_deletes_a_removed_paths_file_after_8_days_not_before() {
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "keep/k.wav", 300);
    let path = common::write_tone(&dir, "songs/a.wav", 1_000);
    let mut ix = Index::open_rw(&dir).unwrap();
    scan_once(&dir, &mut ix, Some(NOW));
    let f = store_file_of(&ix, "songs/a.wav", u64::MAX);
    fs::remove_file(&path).unwrap();
    scan_once(&dir, &mut ix, Some(NOW + 10));
    assert_eq!(ix.lookup("songs/a.wav", u64::MAX).unwrap().unwrap().version, 2);

    assert_eq!(sweep(&dir, &ix, NOW + 10 + 191 * HOUR_NS).unwrap(), 0);
    assert!(dir.join("store").join(&f).exists());
    assert_eq!(sweep(&dir, &ix, NOW + 10 + 193 * HOUR_NS).unwrap(), 1);
    assert!(!dir.join("store").join(&f).exists());
}

/// The folder of converted audio away (an unmounted disk: the folder is missing, or there
/// and empty) is not "every file lost": nothing is reported, so the library is not converted
/// all over again. A few files missing from a folder that is there still are.
#[test]
fn a_store_folder_that_is_away_is_not_every_file_missing() {
    let (_tmp, dir) = common::station();
    for i in 0..12 {
        common::write_tone(&dir, &format!("songs/s{i:02}.wav"), 200);
    }
    let mut ix = Index::open_rw(&dir).unwrap();
    scan_once(&dir, &mut ix, Some(NOW));
    assert!(missing_store_files(&dir, &ix).unwrap().is_empty());
    let store = dir.join("store");
    let aside = dir.join("store-away");
    // Missing altogether.
    fs::rename(&store, &aside).unwrap();
    assert!(missing_store_files(&dir, &ix).unwrap().is_empty());
    // There, and empty (a mount point with nothing mounted).
    fs::create_dir(&store).unwrap();
    assert!(missing_store_files(&dir, &ix).unwrap().is_empty());
    // Back: two files truly gone are reported.
    fs::remove_dir(&store).unwrap();
    fs::rename(&aside, &store).unwrap();
    for path in ["songs/s03.wav", "songs/s07.wav"] {
        fs::remove_file(store.join(store_file_of(&ix, path, u64::MAX))).unwrap();
    }
    let mut missing = missing_store_files(&dir, &ix).unwrap();
    missing.sort();
    assert_eq!(missing, ["songs/s03.wav", "songs/s07.wav"]);
}

/// With the folder of converted audio away, a new or changed song is not converted: nothing
/// is written into the bare mount point, so the folder is still seen to be away on the next
/// pass, and the one after, and the library is never converted all over again onto the wrong
/// disk. When the disk is back the waiting songs are converted and nothing else is.
#[test]
fn a_store_folder_that_is_away_stays_away_on_every_pass() {
    let (_tmp, dir) = common::station();
    for i in 0..12 {
        common::write_tone(&dir, &format!("songs/s{i:02}.wav"), 200);
    }
    let mut ix = Index::open_rw(&dir).unwrap();
    assert_eq!(scan_once(&dir, &mut ix, Some(NOW)).converted, 12);
    assert!(!store_is_away(&dir, &ix).unwrap());
    let (store, aside) = (dir.join("store"), dir.join("store-away"));
    let versions = |ix: &Index| ix.all_rows().unwrap().len();
    for mount_point_there in [false, true] {
        // The disk goes away: the folder is missing, or it is its bare mount point.
        fs::rename(&store, &aside).unwrap();
        if mount_point_there {
            fs::create_dir(&store).unwrap();
        }
        assert!(store_is_away(&dir, &ix).unwrap());
        // A song is added and another changed while it is away.
        let tag = u32::from(mount_point_there);
        common::write_tone(&dir, &format!("songs/new{tag}.wav"), 300);
        common::write_tone(&dir, "songs/s05.wav", 250 + tag);
        let rows_before = versions(&ix);
        for pass in 1..=4u64 {
            let r = scan_once(&dir, &mut ix, Some(NOW + 100 + pass));
            assert_eq!((r.converted, r.added, r.updated, r.store_away), (0, 0, 0, 2), "pass {pass}: {r:?}");
            assert_eq!(r.errors.len(), 1, "one line, not one per file: {:?}", r.errors);
            assert!(r.errors[0].contains("mounted"), "{:?}", r.errors);
            assert!(files_under(&store).is_empty(), "pass {pass} wrote into the folder that is not the store");
            assert_eq!(store.exists(), mount_point_there, "pass {pass} made the store folder");
            assert!(store_is_away(&dir, &ix).unwrap(), "pass {pass}: no longer seen to be away");
            assert!(missing_store_files(&dir, &ix).unwrap().is_empty(), "pass {pass}");
            assert_eq!(versions(&ix), rows_before, "pass {pass} wrote a row");
        }
        // A watch is no different, whatever it was told to convert again.
        let mut memory = WatchMemory::default();
        memory.convert_again((0..12).map(|i| format!("songs/s{i:02}.wav")));
        let mut convert = |s: &Path, d: &Path| write_store_file(s, d);
        let lots = |_: &Path| -> io::Result<u64> { Ok(u64::MAX) };
        for pass in 1..=4u64 {
            let r = watch_pass_with_space(&dir, &mut ix, Some(NOW + 200 + pass), &mut memory, &mut convert, &lots, &|| false);
            assert_eq!(r.converted, 0, "watch pass {pass}: {r:?}");
            assert!(files_under(&store).is_empty(), "watch pass {pass}");
            assert_eq!(versions(&ix), rows_before, "watch pass {pass} wrote a row");
        }
        // The disk is back: the two waiting songs are converted, the other eleven left alone.
        if mount_point_there {
            fs::remove_dir(&store).unwrap();
        }
        fs::rename(&aside, &store).unwrap();
        assert!(!store_is_away(&dir, &ix).unwrap());
        let r = scan_once(&dir, &mut ix, Some(NOW + 300));
        assert_eq!((r.converted, r.added, r.updated, r.store_away), (2, 1, 1, 0), "{r:?}");
        assert!(r.errors.is_empty(), "{:?}", r.errors);
    }
    // Stray files in the mount point (not ones the index names) do not make it the store.
    fs::rename(&store, &aside).unwrap();
    fs::create_dir_all(store.join("ab")).unwrap();
    fs::write(store.join("ab").join("0123456789abcdef.wav"), b"not ours").unwrap();
    assert!(store_is_away(&dir, &ix).unwrap());
    assert!(missing_store_files(&dir, &ix).unwrap().is_empty());
    // A small library (under MASS_REMOVAL_MIN converted files) is never "away": its lost
    // files are simply converted again.
    let (_tmp2, small) = common::station();
    common::write_tone(&small, "songs/a.wav", 200);
    let mut ix2 = Index::open_rw(&small).unwrap();
    scan_once(&small, &mut ix2, Some(NOW));
    fs::remove_dir_all(small.join("store")).unwrap();
    assert!(!store_is_away(&small, &ix2).unwrap());
}

/// A power cut (or a hand) can leave an ok row whose store file is not there. A one-shot scan
/// finds it and converts the source again as a new version, under a new name.
#[test]
fn scan_converts_again_when_a_store_file_is_missing() {
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 500);
    common::write_tone(&dir, "songs/b.wav", 500);
    let mut ix = Index::open_rw(&dir).unwrap();
    scan_once(&dir, &mut ix, Some(NOW));
    let first = store_file_of(&ix, "songs/a.wav", u64::MAX);
    assert!(missing_store_files(&dir, &ix).unwrap().is_empty());
    fs::remove_file(dir.join("store").join(&first)).unwrap();
    assert_eq!(missing_store_files(&dir, &ix).unwrap(), vec!["songs/a.wav".to_string()]);

    let report = scan_once(&dir, &mut ix, Some(NOW + 10));
    assert_eq!((report.updated, report.converted, report.unchanged), (1, 1, 1), "{report:?}");
    let row = ix.lookup("songs/a.wav", u64::MAX).unwrap().unwrap();
    assert_eq!((row.version, row.status.clone()), (2, Status::Ok));
    let second = row.store_file.unwrap();
    assert_ne!(first, second, "never written back under the old name");
    assert!(StoreReader::open(&dir.join("store").join(&second)).is_ok());
    assert!(missing_store_files(&dir, &ix).unwrap().is_empty());
    // Nothing more to do.
    assert_eq!(scan_once(&dir, &mut ix, Some(NOW + 20)).unchanged, 2);
}

/// A watch does not look at every store file on every pass: it is told (after its hourly
/// sweep) which are missing, and converts those again.
#[test]
fn watch_converts_again_what_it_is_told_is_missing() {
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 500);
    let mut ix = Index::open_rw(&dir).unwrap();
    let mut memory = WatchMemory::default();
    let mut convert = |s: &Path, d: &Path| write_store_file(s, d);
    let lots = |_: &Path| -> io::Result<u64> { Ok(u64::MAX) };
    let mut go = |ix: &mut Index, memory: &mut WatchMemory, at| {
        watch_pass_with_space(&dir, ix, Some(at), memory, &mut convert, &lots, &|| false)
    };
    go(&mut ix, &mut memory, NOW);
    assert_eq!(go(&mut ix, &mut memory, NOW + 1).added, 1);
    let first = store_file_of(&ix, "songs/a.wav", u64::MAX);
    fs::remove_file(dir.join("store").join(&first)).unwrap();
    // Not noticed by a pass on its own...
    assert_eq!(go(&mut ix, &mut memory, NOW + 2).unchanged, 1);
    // ...but converted again once told.
    memory.convert_again(missing_store_files(&dir, &ix).unwrap());
    let r = go(&mut ix, &mut memory, NOW + 3);
    assert_eq!((r.updated, r.converted), (1, 1), "{r:?}");
    let second = store_file_of(&ix, "songs/a.wav", u64::MAX);
    assert_ne!(first, second);
    assert!(dir.join("store").join(&second).is_file());
    assert_eq!(go(&mut ix, &mut memory, NOW + 4).unchanged, 1, "converted once, not on every pass");
}

/// A converted file cut short on disk (a disk error, a hand) is refused by the reader the
/// engines use, never played as far as it goes or past its end.
#[test]
fn store_file_cut_short_is_refused_by_the_reader() {
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 500);
    let mut ix = Index::open_rw(&dir).unwrap();
    scan_once(&dir, &mut ix, Some(NOW));
    let file = dir.join("store").join(store_file_of(&ix, "songs/a.wav", u64::MAX));
    assert!(StoreReader::open(&file).is_ok());
    let len = fs::metadata(&file).unwrap().len();
    for keep in [len - 1, len / 2, 200, 11, 0] {
        fs::OpenOptions::new().write(true).open(&file).unwrap().set_len(keep).unwrap();
        assert!(StoreReader::open(&file).is_err(), "a file cut to {keep} of {len} bytes was opened");
    }
}

/// The checks of the folder of converted audio that can look at every row (a store that is
/// away, the hourly missing-file check and sweep) say so at every row, so a watch shows it is
/// alive however large the library.
#[test]
fn the_store_checks_tell_they_are_working_row_by_row() {
    let (_tmp, dir) = common::station();
    for i in 0..12 {
        common::write_tone(&dir, &format!("songs/s{i:02}.wav"), 200);
    }
    let mut ix = Index::open_rw(&dir).unwrap();
    assert_eq!(scan_once(&dir, &mut ix, Some(NOW)).converted, 12);
    let count = |f: &mut dyn FnMut(&mut dyn FnMut())| {
        let mut n = 0;
        f(&mut || n += 1);
        n
    };
    assert!(count(&mut |t| assert_eq!(missing_store_files_with(&dir, &ix, t).unwrap().len(), 0)) >= 12);
    assert!(count(&mut |t| assert_eq!(sweep_with(&dir, &ix, NOW + 1, t).unwrap(), 0)) >= 2 * 12);
    // Present: it stops at the first file it finds. Away: it looks at every row.
    assert!(count(&mut |t| assert!(!store_is_away_with(&dir, &ix, t).unwrap())) >= 1);
    fs::rename(dir.join("store"), dir.join("store-away")).unwrap();
    assert!(count(&mut |t| assert!(store_is_away_with(&dir, &ix, t).unwrap())) >= 12);
}
