//! The append-only index and its as-of lookups.

mod common;

use aired_library::{Index, Row, Status};
use aired_media::{Analysis, CueSource, Tags};

fn analysis(frames: u64) -> Analysis {
    Analysis {
        frames,
        cue_in: 17,
        segue_at: frames - 4_801,
        cue_out: frames - 3,
        intro_end: Some(12_345),
        cue_source: CueSource::Cart,
        loudness_lufs: -17.123_456_789_012_345,
        peak: 0.876_543_2,
        tags: Tags { title: Some("Title, with comma".into()), artist: None },
    }
}

fn ok_row(path: &str, version: u64, effective_ns: u64, frames: u64) -> Row {
    Row {
        path: path.into(),
        version,
        effective_ns,
        status: Status::Ok,
        size: 1_000 + version,
        mtime_ns: 5_000_000_000 + version,
        category: path.split_once('/').map_or("", |(c, _)| c).into(),
        analysis: Some(analysis(frames)),
        store_file: Some(format!("ab/{version:016x}.wav")),
    }
}

fn rejected_row(path: &str, version: u64, effective_ns: u64, why: &str) -> Row {
    Row {
        path: path.into(),
        version,
        effective_ns,
        status: Status::Rejected(why.into()),
        size: 7,
        mtime_ns: 9,
        category: path.split_once('/').map_or("", |(c, _)| c).into(),
        analysis: None,
        store_file: None,
    }
}

#[test]
fn lookup_picks_newest_row_at_or_before_as_of() {
    let (_tmp, dir) = common::station();
    let mut ix = Index::open_rw(&dir).unwrap();
    let v1 = ok_row("songs/a.wav", 1, 100, 96_000);
    let v2 = ok_row("songs/a.wav", 2, 200, 192_000);
    let v3 = rejected_row("songs/a.wav", 3, 300, "decode error: x");
    for r in [&v1, &v2, &v3] {
        ix.append(r).unwrap();
    }
    assert_eq!(ix.lookup("songs/a.wav", 100).unwrap(), Some(v1.clone()));
    assert_eq!(ix.lookup("songs/a.wav", 199).unwrap(), Some(v1));
    assert_eq!(ix.lookup("songs/a.wav", 200).unwrap(), Some(v2.clone()));
    assert_eq!(ix.lookup("songs/a.wav", 299).unwrap(), Some(v2));
    assert_eq!(ix.lookup("songs/a.wav", u64::MAX).unwrap(), Some(v3));
    assert_eq!(ix.lookup("songs/b.wav", u64::MAX).unwrap(), None);
}

#[test]
fn lookup_before_first_row_is_none() {
    let (_tmp, dir) = common::station();
    let mut ix = Index::open_rw(&dir).unwrap();
    ix.append(&ok_row("songs/a.wav", 1, 1_000, 96_000)).unwrap();
    assert_eq!(ix.lookup("songs/a.wav", 999).unwrap(), None);
    assert_eq!(ix.lookup("songs/a.wav", 0).unwrap(), None);
}

#[test]
fn append_never_changes_old_rows() {
    let (_tmp, dir) = common::station();
    let mut ix = Index::open_rw(&dir).unwrap();
    let v1 = ok_row("songs/a.wav", 1, 100, 96_000);
    ix.append(&v1).unwrap();

    // Effective times rise across the whole table, not only per path.
    assert!(ix.append(&ok_row("songs/b.wav", 1, 100, 48_000)).is_err());

    // The same (path, version) again, a version that skips one, and a version whose
    // effective time is not later than the one before are all refused.
    assert!(ix.append(&ok_row("songs/a.wav", 1, 150, 48_000)).is_err());
    assert!(ix.append(&ok_row("songs/a.wav", 3, 150, 48_000)).is_err());
    assert!(ix.append(&ok_row("songs/a.wav", 2, 100, 48_000)).is_err());
    assert!(ix.append(&ok_row("songs/b.wav", 2, 100, 48_000)).is_err());

    ix.append(&ok_row("songs/a.wav", 2, 101, 48_000)).unwrap();
    ix.mark_removed("songs/a.wav", Some(50)).unwrap();
    let removed = ix.lookup("songs/a.wav", u64::MAX).unwrap().unwrap();
    assert_eq!(removed.version, 3);
    assert_eq!(removed.effective_ns, 102, "effective time must rise even when now is earlier");
    assert_eq!(removed.status, Status::Rejected("removed".into()));
    assert_eq!(removed.analysis, None);

    // Reopened, version 1 reads back exactly as written.
    drop(ix);
    let ix = Index::open_ro(&dir).unwrap();
    assert_eq!(ix.lookup("songs/a.wav", 100).unwrap(), Some(v1));
}

#[test]
fn analysis_round_trips_exactly() {
    let (_tmp, dir) = common::station();
    let mut ix = Index::open_rw(&dir).unwrap();
    let mut row = ok_row("a.wav", 1, 1, 96_000);
    let a = row.analysis.as_mut().unwrap();
    a.intro_end = None;
    a.cue_source = CueSource::Detected;
    a.loudness_lufs = -23.000_000_000_000_004;
    a.peak = f32::from_bits(0x3f7f_ffff);
    a.tags = Tags { title: Some("Ünïcode ✓".into()), artist: Some("A \"quoted\" artist".into()) };
    ix.append(&row).unwrap();
    let back = ix.lookup("a.wav", 1).unwrap().unwrap();
    let b = back.analysis.as_ref().unwrap();
    assert_eq!(b.loudness_lufs.to_bits(), row.analysis.as_ref().unwrap().loudness_lufs.to_bits());
    assert_eq!(b.peak.to_bits(), 0x3f7f_ffff);
    assert_eq!(back, row);
    assert_eq!(back.category, "");
}

/// Every place cue points can come from is kept as such.
#[test]
fn every_cue_source_round_trips() {
    let (_tmp, dir) = common::station();
    let mut ix = Index::open_rw(&dir).unwrap();
    let sources = [CueSource::Cart, CueSource::CueChunk, CueSource::Tags, CueSource::Detected];
    for (i, source) in sources.into_iter().enumerate() {
        let path = format!("s{i}.wav");
        let mut row = ok_row(&path, 1, 10 + i as u64, 96_000);
        row.analysis.as_mut().unwrap().cue_source = source;
        ix.append(&row).unwrap();
        assert_eq!(ix.lookup(&path, u64::MAX).unwrap(), Some(row));
    }
}

/// The store check reads the index a row at a time and can stop early: when the store is
/// there it reads one row, however large the library (it runs on every pass of a watch).
#[test]
fn the_store_files_can_be_read_one_row_at_a_time() {
    let (_tmp, dir) = common::station();
    let mut ix = Index::open_rw(&dir).unwrap();
    for i in 0..50u64 {
        ix.append(&ok_row(&format!("songs/{i:02}.wav"), 1, 10 + i, 96_000)).unwrap();
    }
    // A newer version of one path names another file; a removed path names none.
    ix.append(&ok_row("songs/07.wav", 2, 100, 96_000)).unwrap();
    ix.append(&rejected_row("songs/08.wav", 2, 101, aired_library::REMOVED)).unwrap();
    let mut seen = Vec::new();
    ix.each_store_file(|path, file| {
        seen.push((path.to_string(), file.to_string()));
        true
    })
    .unwrap();
    assert_eq!(seen.len(), 49);
    assert!(seen.contains(&("songs/07.wav".to_string(), format!("ab/{:016x}.wav", 2))));
    assert!(!seen.iter().any(|(p, _)| p == "songs/08.wav"));
    let mut calls = 0;
    ix.each_store_file(|_, _| {
        calls += 1;
        false
    })
    .unwrap();
    assert_eq!(calls, 1);
}

#[test]
fn read_only_open_cannot_write() {
    let (_tmp, dir) = common::station();
    assert!(Index::open_ro(&dir).is_err(), "a missing index is not created read-only");
    let mut rw = Index::open_rw(&dir).unwrap();
    rw.append(&ok_row("songs/a.wav", 1, 100, 96_000)).unwrap();

    let mut ro = Index::open_ro(&dir).unwrap();
    assert!(ro.append(&ok_row("songs/b.wav", 1, 100, 96_000)).is_err());
    assert!(ro.mark_removed("songs/a.wav", Some(200)).is_err());
    assert!(ro.commit(&ok_row("songs/d.wav", 0, 0, 96_000), None).is_err());
    assert!(ro.lookup("songs/a.wav", 100).unwrap().is_some());
    assert_eq!(rw.lookup("songs/b.wav", u64::MAX).unwrap(), None);

    // A reader sees what the writer appends after it opened.
    rw.append(&ok_row("songs/c.wav", 1, 300, 96_000)).unwrap();
    assert!(ro.lookup("songs/c.wav", 300).unwrap().is_some());
}

#[test]
fn category_lists_only_ok_rows_as_of() {
    let (_tmp, dir) = common::station();
    let mut ix = Index::open_rw(&dir).unwrap();
    ix.append(&ok_row("fill/b.wav", 1, 100, 96_000)).unwrap();
    ix.append(&ok_row("fill/a.wav", 1, 101, 96_000)).unwrap();
    ix.append(&rejected_row("fill/bad.wav", 1, 102, "rejected: silent")).unwrap();
    ix.append(&ok_row("fill/sub/c.wav", 1, 103, 96_000)).unwrap();
    ix.append(&ok_row("songs/x.wav", 1, 104, 96_000)).unwrap();
    ix.mark_removed("fill/b.wav", Some(300)).unwrap();
    ix.append(&ok_row("fill/late.wav", 1, 500, 96_000)).unwrap();

    let paths = |as_of| -> Vec<String> {
        ix.category("fill", as_of).unwrap().into_iter().map(|r| r.path).collect()
    };
    assert_eq!(paths(99), Vec::<String>::new());
    assert_eq!(paths(100), ["fill/b.wav"]);
    assert_eq!(paths(103), ["fill/a.wav", "fill/b.wav", "fill/sub/c.wav"]);
    assert_eq!(paths(300), ["fill/a.wav", "fill/sub/c.wav"]);
    assert_eq!(paths(500), ["fill/a.wav", "fill/late.wav", "fill/sub/c.wav"]);
    assert!(ix.category("fill", 103).unwrap().iter().all(|r| r.status == Status::Ok));
}

#[test]
fn commit_assigns_version_and_time() {
    let (_tmp, dir) = common::station();
    let mut ix = Index::open_rw(&dir).unwrap();
    let before = aired_library::wall_clock_ns();
    let v1 = ix.commit(&ok_row("songs/a.wav", 99, 99, 96_000), None).unwrap();
    let after = aired_library::wall_clock_ns();
    assert_eq!(v1.version, 1);
    assert!((before..=after).contains(&v1.effective_ns), "{} not in {before}..={after}", v1.effective_ns);
    let v2 = ix.commit(&ok_row("songs/a.wav", 0, 0, 48_000), Some(5)).unwrap();
    assert_eq!((v2.version, v2.effective_ns), (2, v1.effective_ns + 1), "an early override is raised");
    assert_eq!(ix.lookup("songs/a.wav", u64::MAX).unwrap(), Some(v2));
}

#[test]
fn clock_going_back_never_rewrites_the_past() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    let (_tmp, dir) = common::station();
    let mut ix = Index::open_rw(&dir).unwrap();
    let clock = Arc::new(AtomicU64::new(1_000_000));
    let c = Arc::clone(&clock);
    ix.set_clock(move || c.load(Ordering::SeqCst));

    let a = ix.commit(&ok_row("songs/a.wav", 0, 0, 96_000), None).unwrap();
    assert_eq!(a.effective_ns, 1_000_000);
    // An engine has now looked up songs/b.wav as of 1_000_000 and found nothing.
    assert_eq!(ix.lookup("songs/b.wav", 1_000_000).unwrap(), None);
    clock.store(400_000, Ordering::SeqCst);
    let b = ix.commit(&ok_row("songs/b.wav", 0, 0, 96_000), None).unwrap();
    assert_eq!(b.effective_ns, 1_000_001);
    assert_eq!(ix.lookup("songs/b.wav", 1_000_000).unwrap(), None, "the past did not change");
    ix.mark_removed("songs/a.wav", None).unwrap();
    assert_eq!(ix.lookup("songs/a.wav", u64::MAX).unwrap().unwrap().effective_ns, 1_000_002);
    let c2 = ix.commit(&ok_row("songs/c.wav", 0, 0, 96_000), Some(7)).unwrap();
    assert_eq!(c2.effective_ns, 1_000_003, "an override below the table's newest row is raised");
    assert!(ix.append(&ok_row("songs/d.wav", 1, 900_000, 96_000)).is_err());
}

#[test]
fn two_writers_keep_effective_times_strictly_rising() {
    let (_tmp, dir) = common::station();
    let mut w1 = Index::open_rw(&dir).unwrap();
    let mut w2 = Index::open_rw(&dir).unwrap();
    // Both clocks read the same instant, so only the table-wide rule keeps them apart.
    w1.set_clock(|| 5_000);
    w2.set_clock(|| 5_000);
    let mut stamped = Vec::new();
    for i in 0..20 {
        let w = if i % 2 == 0 { &mut w1 } else { &mut w2 };
        let path = format!("songs/{}.wav", i % 3);
        stamped.push(w.commit(&ok_row(&path, 0, 0, 96_000), None).unwrap().effective_ns);
    }
    assert!(stamped.windows(2).all(|p| p[0] < p[1]), "{stamped:?}");
    assert_eq!(stamped[0], 5_000);

    // Two threads writing at once: every commit succeeds (the busy timeout waits for the
    // other's lock) and no two rows share an effective time.
    let handles: Vec<_> = (0..2)
        .map(|t| {
            let dir = dir.clone();
            std::thread::spawn(move || {
                let mut w = Index::open_rw(&dir).unwrap();
                (0..25)
                    .map(|i| {
                        let path = format!("t{t}/{i}.wav");
                        w.commit(&ok_row(&path, 0, 0, 96_000), None).unwrap().effective_ns
                    })
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    let mut all: Vec<u64> = handles.into_iter().flat_map(|h| h.join().unwrap()).collect();
    all.extend(&stamped);
    let n = all.len();
    all.sort_unstable();
    all.dedup();
    assert_eq!(all.len(), n, "effective times are unique table-wide");
}

#[test]
fn rejected_lists_only_paths_whose_newest_row_is_rejected() {
    let (_tmp, dir) = common::station();
    let mut ix = Index::open_rw(&dir).unwrap();
    // Rejected, then fixed: not listed.
    ix.append(&rejected_row("songs/fixed.wav", 1, 100, "decode error: x")).unwrap();
    ix.append(&ok_row("songs/fixed.wav", 2, 200, 96_000)).unwrap();
    // Ok, then broken: listed with its newest reason.
    ix.append(&ok_row("songs/broke.wav", 1, 300, 96_000)).unwrap();
    ix.append(&rejected_row("songs/broke.wav", 2, 400, "too short")).unwrap();
    // Removed: not a rejection.
    ix.append(&ok_row("songs/gone.wav", 1, 500, 96_000)).unwrap();
    ix.append(&rejected_row("songs/gone.wav", 2, 600, aired_library::REMOVED)).unwrap();
    // Not converted for lack of room: the disk's business, not the file's.
    ix.append(&rejected_row("songs/roomless.wav", 1, 650, aired_library::DISK_FULL)).unwrap();
    for i in 0..3 {
        ix.append(&rejected_row(&format!("ads/bad{i}.wav"), 1, 700 + i, "not audio")).unwrap();
    }
    let (rows, count) = ix.rejected(200).unwrap();
    assert_eq!(count, 4);
    let mut paths: Vec<&str> = rows.iter().map(|r| r.path.as_str()).collect();
    paths.sort_unstable();
    assert_eq!(paths, ["ads/bad0.wav", "ads/bad1.wav", "ads/bad2.wav", "songs/broke.wav"]);
    assert!(rows.iter().any(|r| r.status == Status::Rejected("too short".into())));
    // Limited (newest first), the count still counts them all.
    let (rows, count) = ix.rejected(2).unwrap();
    assert_eq!((rows.len(), count), (2, 4));
    assert_eq!((rows[0].path.as_str(), rows[1].path.as_str()), ("ads/bad2.wav", "ads/bad1.wav"));
    assert_eq!(ix.rejected_for(aired_library::DISK_FULL).unwrap(), 1);
    // Read-only too.
    drop(ix);
    let ro = Index::open_ro(&dir).unwrap();
    assert_eq!(ro.rejected(200).unwrap().1, 4);
}
