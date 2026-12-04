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

    // The same (path, version) again, a version that skips one, and a version whose
    // effective time is not later than the one before are all refused.
    assert!(ix.append(&ok_row("songs/a.wav", 1, 150, 48_000)).is_err());
    assert!(ix.append(&ok_row("songs/a.wav", 3, 150, 48_000)).is_err());
    assert!(ix.append(&ok_row("songs/a.wav", 2, 100, 48_000)).is_err());
    assert!(ix.append(&ok_row("songs/b.wav", 2, 100, 48_000)).is_err());

    ix.append(&ok_row("songs/a.wav", 2, 101, 48_000)).unwrap();
    ix.mark_removed("songs/a.wav", 50).unwrap();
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

#[test]
fn read_only_open_cannot_write() {
    let (_tmp, dir) = common::station();
    assert!(Index::open_ro(&dir).is_err(), "a missing index is not created read-only");
    let mut rw = Index::open_rw(&dir).unwrap();
    rw.append(&ok_row("songs/a.wav", 1, 100, 96_000)).unwrap();

    let mut ro = Index::open_ro(&dir).unwrap();
    assert!(ro.append(&ok_row("songs/b.wav", 1, 100, 96_000)).is_err());
    assert!(ro.mark_removed("songs/a.wav", 200).is_err());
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
    ix.append(&ok_row("fill/a.wav", 1, 100, 96_000)).unwrap();
    ix.append(&rejected_row("fill/bad.wav", 1, 100, "rejected: silent")).unwrap();
    ix.append(&ok_row("fill/late.wav", 1, 500, 96_000)).unwrap();
    ix.append(&ok_row("fill/sub/c.wav", 1, 100, 96_000)).unwrap();
    ix.append(&ok_row("songs/x.wav", 1, 100, 96_000)).unwrap();
    ix.mark_removed("fill/b.wav", 300).unwrap();

    let paths = |as_of| -> Vec<String> {
        ix.category("fill", as_of).unwrap().into_iter().map(|r| r.path).collect()
    };
    assert_eq!(paths(99), Vec::<String>::new());
    assert_eq!(paths(100), ["fill/a.wav", "fill/b.wav", "fill/sub/c.wav"]);
    assert_eq!(paths(300), ["fill/a.wav", "fill/sub/c.wav"]);
    assert_eq!(paths(500), ["fill/a.wav", "fill/late.wav", "fill/sub/c.wav"]);
    assert!(ix.category("fill", 100).unwrap().iter().all(|r| r.status == Status::Ok));
}
