//! Published log versions on air: a stretch already playing keeps the log it started with, and
//! a new version takes over at that stretch's end, the same for every renderer whenever it
//! was started.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use aired_library::{Index, scan_once};
use aired_log::{Item, Kind, Log, Segue, Timing, publish, version_path};
use aired_media::{Shape, tone, write_wav_i16};
use aired_render::{FRAMES_PER_BLOCK, Planner, RenderEvent, Renderer, Settings};
use tempfile::TempDir;
use time::macros::date;
use time::{Date, OffsetDateTime};

const DAY: Date = date!(2026 - 06 - 01);
/// Rows are effective long before any test's segment (2026-01-01T00:00:00Z).
const EARLY_NS: u64 = 1_767_225_600_000_000_000;
const FPB: u64 = FRAMES_PER_BLOCK;
const SENTINEL: f32 = 0.25;

fn at(h: u8, m: u8, s: u8) -> OffsetDateTime {
    DAY.with_hms(h, m, s).unwrap().assume_utc()
}

fn frame(t: OffsetDateTime) -> u64 {
    (t.unix_timestamp_nanos() as u128 * 48_000 / 1_000_000_000) as u64
}

fn block(t: OffsetDateTime) -> u64 {
    frame(t) / FPB
}

fn hard(id: &str, audio: &str, time: OffsetDateTime) -> Item {
    Item {
        id: id.into(),
        kind: Kind::Song,
        audio: Some(audio.into()),
        time,
        timing: Timing::Hard,
        segue: Segue::Cue,
        droppable: false,
        hour: None,
        break_id: None,
        title: None,
        artist: None,
        command: None,
    }
}

fn log(items: Vec<Item>) -> Log {
    Log { station: "test-station".into(), date: DAY, items }
}

/// v1: A1 at 10:00 and A2 at 11:00, fill between.
fn v1() -> Log {
    log(vec![hard("A1", "music/a1.wav", at(10, 0, 0)), hard("A2", "music/a2.wav", at(11, 0, 0))])
}

/// v2: other songs at the same times.
fn v2() -> Log {
    log(vec![hard("B1", "music/b1.wav", at(10, 0, 0)), hard("B2", "music/b2.wav", at(11, 0, 0))])
}

struct Station {
    _tmp: TempDir,
    dir: PathBuf,
}

impl Station {
    /// Songs a1, a2, b1, b2, c (10 s each) and two fill files, scanned.
    fn new() -> Station {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("test-station");
        let st = Station { _tmp: tmp, dir };
        for (i, name) in ["a1", "a2", "b1", "b2", "c"].iter().enumerate() {
            st.tone(&format!("music/{name}.wav"), 10_000, 300.0 + 70.0 * i as f32);
        }
        st.tone("fill/f3.wav", 3_000, 550.0);
        st.tone("fill/f5.wav", 5_000, 650.0);
        let mut ix = Index::open_rw(&st.dir).unwrap();
        let report = scan_once(&st.dir, &mut ix, Some(EARLY_NS));
        assert!(report.rejected.is_empty() && report.errors.is_empty(), "{report:?}");
        st
    }

    fn tone(&self, rel: &str, body_ms: u32, freq_hz: f32) {
        let path = self.dir.join("audio").join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let shape =
            Shape { lead_silence_ms: 100, body_ms, fade_out_ms: 200, tail_silence_ms: 100, freq_hz, level_dbfs: -12.0 };
        write_wav_i16(&path, 48_000, 2, &tone(48_000, 2, shape)).unwrap();
        let t = SystemTime::now() - Duration::from_secs(60);
        File::options().write(true).open(&path).unwrap().set_modified(t).unwrap();
    }

    /// A copy of the station (audio, store, index) with nothing published.
    fn copy(&self) -> Station {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("test-station");
        copy_dir(&self.dir, &dir, &["state"]);
        Station { _tmp: tmp, dir }
    }

    fn state(&self) -> PathBuf {
        self.dir.join("state")
    }

    fn publish(&self, log: &Log, from_block: u64) {
        publish(&self.state(), log, from_block).unwrap();
    }

    fn renderer(&self) -> Renderer {
        Renderer::new(&self.dir, Settings::default()).unwrap()
    }
}

fn copy_dir(from: &Path, to: &Path, skip: &[&str]) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if skip.iter().any(|s| name == *s) {
            continue;
        }
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &to.join(&name), &[]);
        } else {
            fs::copy(entry.path(), to.join(&name)).unwrap();
        }
    }
}

/// The block, or None when the renderer did not write it.
fn render(r: &mut Renderer, b: u64) -> Option<Vec<f32>> {
    let mut out = vec![SENTINEL; 960];
    if r.render_block(b, &mut out).unwrap() { Some(out) } else { None }
}

/// The blocks a test compares: every block within a few seconds of the instants that matter,
/// and every 997th block from 09:59 to 11:01 (a render is a pure function of the block, so a
/// sample is as good a check as every block, and an hour of blocks is slow in a debug build).
fn blocks(dense_around: &[OffsetDateTime]) -> Vec<u64> {
    let mut out: Vec<u64> = (block(at(9, 59, 0))..block(at(11, 1, 0))).step_by(997).collect();
    for &t in dense_around {
        out.extend(block(t) - 300..block(t) + 300);
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Renders `blocks` in order with a fresh renderer of `st`.
fn render_all(st: &Station, blocks: &[u64]) -> Vec<Option<Vec<f32>>> {
    let mut r = st.renderer();
    blocks.iter().map(|&b| render(&mut r, b)).collect()
}

#[test]
fn stretch_on_air_keeps_its_log() {
    let st = Station::new();
    let (only1, only2) = (st.copy(), st.copy());
    only1.publish(&v1(), 0);
    only2.publish(&v2(), 0);
    st.publish(&v1(), 0);
    // v2 is published while 10:00's stretch is on air.
    st.publish(&v2(), block(at(10, 20, 0)));
    let checked = blocks(&[at(10, 0, 0), at(10, 20, 0), at(11, 0, 0)]);
    let (got, want1, want2) = (render_all(&st, &checked), render_all(&only1, &checked), render_all(&only2, &checked));
    let eleven = block(at(11, 0, 0));
    for (i, &b) in checked.iter().enumerate() {
        let want = if b < eleven { &want1[i] } else { &want2[i] };
        assert!(got[i] == *want, "block {b} ({} s after 10:00)", b as i64 / 100 - block(at(10, 0, 0)) as i64 / 100);
    }
    // The two logs do sound different, before 11:00 and after.
    let differs = |t: OffsetDateTime| {
        let i = checked.binary_search(&block(t)).unwrap();
        want1[i] != want2[i] && want1[i].is_some() && want2[i].is_some()
    };
    assert!(differs(at(10, 0, 1)) && differs(at(11, 0, 1)));

    // The planner gives the same answer, with the versions it was built from.
    let mut planner = Planner::open(&st.dir, Settings::default()).unwrap();
    let on_air = planner.stretch_at(block(at(10, 40, 0))).unwrap().unwrap();
    assert_eq!((on_air.from_frame, on_air.to_frame), (frame(at(10, 0, 0)), frame(at(11, 0, 0))));
    let logs = planner.logs_at(block(at(10, 40, 0)));
    assert_eq!(logs.len(), 1);
    assert_eq!(*logs[0], v1());
    let next = planner.stretch_at(block(at(11, 0, 1))).unwrap().unwrap();
    assert_eq!(next.from_frame, frame(at(11, 0, 0)));
    assert_eq!(next.placed[0].item_id, "B2");
    assert_eq!(*planner.logs_at(block(at(11, 0, 1)))[0], v2());
    // Before the publish's from_block, v1 alone.
    assert_eq!(*planner.logs_at(block(at(10, 5, 0)))[0], v1());
    assert!(planner.stretch_at(block(at(9, 0, 0))).unwrap().is_none());
}

#[test]
fn two_engines_agree_across_a_publish() {
    let st = Station::new();
    st.publish(&v1(), 0);
    let checked = blocks(&[at(10, 0, 0), at(10, 20, 0), at(11, 0, 0)]);
    let split = checked.partition_point(|&b| b < block(at(10, 10, 0)));
    // One engine is on air from 09:59 to 10:10 before the publish...
    let mut early = st.renderer();
    let mut early_out: Vec<Option<Vec<f32>>> = checked[..split].iter().map(|&b| render(&mut early, b)).collect();
    st.publish(&v2(), block(at(10, 20, 0)));
    // ...the other starts after it; both render on from there.
    let mut late = st.renderer();
    early_out.extend(checked[split..].iter().map(|&b| render(&mut early, b)));
    let late_out: Vec<Option<Vec<f32>>> = checked.iter().map(|&b| render(&mut late, b)).collect();
    // A third, asked in reverse order, fills its cache the other way round.
    let mut backwards = st.renderer();
    let mut back_out: Vec<Option<Vec<f32>>> = checked.iter().rev().map(|&b| render(&mut backwards, b)).collect();
    back_out.reverse();
    for (i, &b) in checked.iter().enumerate() {
        assert!(early_out[i] == late_out[i], "block {b}");
        assert!(back_out[i] == late_out[i], "block {b}, rendered backwards");
    }
    // And v2 did take over, at 11:00.
    let i = checked.binary_search(&block(at(11, 0, 1))).unwrap();
    assert!(late_out[i].is_some());
    assert_eq!(late.sounding(block(at(11, 0, 1))), vec![(DAY, "B2".to_string())]);
    assert_eq!(early.sounding(block(at(10, 59, 59))).len(), 1);
    assert_eq!(early.sounding(block(at(10, 0, 1))), vec![(DAY, "A1".to_string())]);
}

/// Compares a station that got a second version while the first was on air with one that
/// only ever had the first and one that only ever had the second: before block `change` it
/// must sound as the first, from it on as the second.
fn takes_over_at(st: &Station, only1: &Station, only2: &Station, change: u64, dense: &[OffsetDateTime]) {
    let checked = blocks(dense);
    let (got, want1, want2) = (render_all(st, &checked), render_all(only1, &checked), render_all(only2, &checked));
    for (i, &b) in checked.iter().enumerate() {
        if b < change {
            assert!(got[i] == want1[i], "block {b} ({} blocks before the change)", change - b);
        } else {
            assert!(got[i] == want2[i], "block {b} ({} blocks after the change)", b - change);
        }
    }
}

/// A version handed in at 10:20 that adds a hard item at 10:30: the hard item starts on
/// time, cutting the stretch on air, exactly as if its log had been there all along.
#[test]
fn a_hard_item_added_ahead_starts_on_time() {
    let st = Station::new();
    let (only1, only2) = (st.copy(), st.copy());
    let moved = log(vec![
        hard("A1", "music/a1.wav", at(10, 0, 0)),
        hard("C", "music/c.wav", at(10, 30, 0)),
        hard("B2", "music/b2.wav", at(11, 0, 0)),
    ]);
    only1.publish(&v1(), 0);
    only2.publish(&moved, 0);
    st.publish(&v1(), 0);
    st.publish(&moved, block(at(10, 20, 0)));
    // (What v1 and v2 play up to 10:20 is the same, so v2 takes over at once.)
    takes_over_at(&st, &only1, &only2, block(at(10, 20, 0)), &[at(10, 20, 0), at(10, 30, 0), at(11, 0, 0)]);
    // Asked about 10:30 first (nothing cached from earlier blocks), the planner agrees.
    let mut planner = Planner::open(&st.dir, Settings::default()).unwrap();
    let c = planner.stretch_at(block(at(10, 30, 1))).unwrap().unwrap();
    assert_eq!((c.from_frame, c.to_frame), (frame(at(10, 30, 0)), frame(at(11, 0, 0))));
    // From its beginning: where a station that had this log all along starts the file.
    let mut all_along = Planner::open(&only2.dir, Settings::default()).unwrap();
    let want = all_along.stretch_at(block(at(10, 30, 1))).unwrap().unwrap();
    assert_eq!(want.placed[0].item_id, "C");
    assert_eq!((c.placed[0].item_id.as_str(), c.placed[0].start_frame, c.placed[0].file_from), ("C", frame(at(10, 30, 0)), want.placed[0].file_from));
    let before = planner.stretch_holding(frame(at(10, 30, 0)) - 1).unwrap().unwrap();
    assert_eq!(before.to_frame, frame(at(10, 30, 0)));
    assert!(before.timeline.placed.iter().all(|p| p.end_frame() <= frame(at(10, 30, 0))), "something runs on through the hard item");
}

/// A version that moves the 11:00 hard item to 10:59:55: it starts at 10:59:55, from its
/// beginning, and the stretch on air is cut there.
#[test]
fn a_hard_item_moved_earlier_starts_at_its_new_time() {
    let st = Station::new();
    let (only1, only2) = (st.copy(), st.copy());
    let moved = log(vec![hard("A1", "music/a1.wav", at(10, 0, 0)), hard("B2", "music/b2.wav", at(10, 59, 55))]);
    only1.publish(&v1(), 0);
    only2.publish(&moved, 0);
    st.publish(&v1(), 0);
    st.publish(&moved, block(at(10, 20, 0)));
    takes_over_at(&st, &only1, &only2, block(at(10, 20, 0)), &[at(10, 20, 0), at(10, 59, 55), at(11, 0, 0)]);
    let mut planner = Planner::open(&st.dir, Settings::default()).unwrap();
    let b2 = planner.stretch_holding(frame(at(10, 59, 55))).unwrap().unwrap();
    assert_eq!(b2.from_frame, frame(at(10, 59, 55)), "joined part-way");
    assert_eq!(b2.timeline.placed[0].item_id, "B2");
}

/// v1 with the song on air's audio changed (so that it does not play as v1 did: the stretch
/// on air plays on, rule 3) and whatever hard items are given between A1 and A2.
fn edited(a1_audio: &str, between: &[(&str, &str, OffsetDateTime)]) -> Log {
    let mut items = vec![hard("A1", a1_audio, at(10, 0, 0))];
    items.extend(between.iter().map(|(id, audio, t)| hard(id, audio, *t)));
    items.push(hard("A2", "music/a2.wav", at(11, 0, 0)));
    log(items)
}

/// The default hard fade, in blocks (50 ms).
const FADE_BLOCKS: u64 = 5;

/// Three renderers of `st` (one in order, one started late, one asked backwards) agree on
/// every block of `checked`; what they render.
fn agreed(st: &Station, checked: &[u64]) -> Vec<Option<Vec<f32>>> {
    let got = render_all(st, checked);
    let mut late = st.renderer();
    let from = checked.len() / 2;
    for (i, &b) in checked.iter().enumerate().skip(from) {
        assert!(render(&mut late, b) == got[i], "block {b}: a renderer started later disagrees");
    }
    let mut backwards = st.renderer();
    for (i, &b) in checked.iter().enumerate().rev() {
        assert!(render(&mut backwards, b) == got[i], "block {b}: a renderer asked backwards disagrees");
    }
    got
}

/// A hard item added ahead by a version that cuts the stretch on air for it, and taken out
/// again before it is due: the cut is taken back, and the station sounds as if neither
/// version had been handed in.
#[test]
fn a_hard_item_added_and_removed_again_cuts_nothing() {
    let st = Station::new();
    let (only1, cut) = (st.copy(), st.copy());
    let h = at(10, 30, 0);
    // Not as v1 plays (the song that started the stretch is another file), so the stretch on
    // air plays on and is cut at the new hard item.
    let added = edited("music/c.wav", &[("C", "music/b1.wav", h)]);
    // The hard item is gone again; still not as v1 plays (so this is not rule 2 either).
    let removed = edited("music/b2.wav", &[]);
    only1.publish(&v1(), 0);
    for s in [&st, &cut] {
        s.publish(&v1(), 0);
        s.publish(&added, block(at(10, 20, 0)));
    }
    let checked = blocks(&[at(10, 20, 0), at(10, 25, 0), h, at(11, 0, 0)]);
    let want = render_all(&only1, &checked);
    // The cut was really made: without the third version the stretch on air fades out into
    // the hard item and the hard item plays.
    let was_cut = agreed(&cut, &checked);
    let i = |b: u64| checked.binary_search(&b).unwrap();
    assert!(was_cut[i(block(h) - 2)] != want[i(block(h) - 2)], "no fade into the hard item: nothing was cut");
    assert!(was_cut[i(block(h) + 100)] != want[i(block(h) + 100)], "the hard item does not play");
    for &b in checked.iter().filter(|b| **b < block(h) - FADE_BLOCKS) {
        assert!(was_cut[i(b)] == want[i(b)], "block {b}: changed before the fade");
    }
    let mut planner = Planner::open(&cut.dir, Settings::default()).unwrap();
    assert_eq!(planner.stretch_holding(frame(h) - 1).unwrap().unwrap().to_frame, frame(h));
    // Taken out again five minutes before it is due.
    st.publish(&removed, block(at(10, 25, 0)));
    let got = agreed(&st, &checked);
    for (n, &b) in checked.iter().enumerate().filter(|(_, b)| **b < block(at(11, 0, 0))) {
        assert!(got[n] == want[n], "block {b}: not as if neither version had been handed in");
    }
    let mut planner = Planner::open(&st.dir, Settings::default()).unwrap();
    let s = planner.stretch_holding(frame(h) - 1).unwrap().unwrap();
    assert_eq!((s.timeline.from_frame, s.to_frame), (frame(at(10, 0, 0)), frame(at(11, 0, 0))), "the cut was not taken back");
    // Taken out one block before the fade begins: still taken back.
    let last = st.copy();
    last.publish(&v1(), 0);
    last.publish(&added, block(at(10, 20, 0)));
    last.publish(&removed, block(h) - FADE_BLOCKS - 1);
    let got = agreed(&last, &checked);
    for (n, &b) in checked.iter().enumerate().filter(|(_, b)| **b < block(at(11, 0, 0))) {
        assert!(got[n] == want[n], "block {b}: taken out before the fade, but not as v1");
    }
}

/// The same, but the version that takes the hard item out is in force only 20 ms before it
/// is due: the fade into it has begun (and may be on air), so the cut is kept. Nothing
/// rendered before that version came into force changes, and the stretch on air ends at the
/// hard item's time for every renderer.
#[test]
fn a_cut_whose_fade_has_begun_is_kept() {
    let st = Station::new();
    let (only1, cut) = (st.copy(), st.copy());
    let h = at(10, 30, 0);
    let added = edited("music/c.wav", &[("C", "music/b1.wav", h)]);
    let removed = edited("music/b2.wav", &[]);
    only1.publish(&v1(), 0);
    for s in [&st, &cut] {
        s.publish(&v1(), 0);
        s.publish(&added, block(at(10, 20, 0)));
    }
    st.publish(&removed, block(h) - 2);
    let checked = blocks(&[at(10, 20, 0), h, at(11, 0, 0)]);
    let (got, was_cut, uncut) = (agreed(&st, &checked), render_all(&cut, &checked), render_all(&only1, &checked));
    let i = |b: u64| checked.binary_search(&b).unwrap();
    // Up to the hard item's time: exactly as cut (the fade included, which v1 does not have).
    for &b in checked.iter().filter(|b| **b < block(h)) {
        assert!(got[i(b)] == was_cut[i(b)], "block {b} ({} blocks before the hard item): the cut changed", block(h) - b);
    }
    assert!(got[i(block(h) - 1)] != uncut[i(block(h) - 1)], "the fade is not there");
    let mut planner = Planner::open(&st.dir, Settings::default()).unwrap();
    let s = planner.stretch_holding(frame(h) - 1).unwrap().unwrap();
    assert_eq!(s.to_frame, frame(h), "the cut was taken back after its fade began");
    // After it the newest version plays (its hard item is gone: not what the cut was for).
    assert!(got[i(block(h) + 100)] != was_cut[i(block(h) + 100)], "the hard item that was taken out plays");
    assert_eq!(*planner.logs_at(block(h) + 1)[0], removed);
}

/// A cut already made that a later version moves: to a later time (the stretch on air plays
/// on to the new time), and to an earlier one (it is cut there instead). Each time the
/// station sounds as v1 up to the fade into the hard item where it finally is, and from
/// there as a station that had the last version all along.
#[test]
fn a_cut_already_made_moves_with_its_hard_item() {
    let st0 = Station::new();
    let h = at(10, 30, 0);
    for (moved_to, handed_in) in [(at(10, 40, 0), at(10, 25, 0)), (at(10, 27, 0), at(10, 25, 0)), (at(10, 30, 1), block_time(block(h) - FADE_BLOCKS - 1))] {
        let (st, only1, only3) = (st0.copy(), st0.copy(), st0.copy());
        let added = edited("music/c.wav", &[("C", "music/b1.wav", h)]);
        let moved = edited("music/b2.wav", &[("C", "music/b1.wav", moved_to)]);
        only1.publish(&v1(), 0);
        only3.publish(&moved, 0);
        st.publish(&v1(), 0);
        st.publish(&added, block(at(10, 20, 0)));
        st.publish(&moved, block(handed_in));
        let checked = blocks(&[at(10, 20, 0), at(10, 25, 0), h, moved_to, at(11, 0, 0)]);
        let (got, want1, want3) = (agreed(&st, &checked), render_all(&only1, &checked), render_all(&only3, &checked));
        let at_new = block(moved_to);
        for (n, &b) in checked.iter().enumerate() {
            if b < at_new - FADE_BLOCKS {
                assert!(got[n] == want1[n], "hard item moved to {moved_to}: block {b} is not as v1");
            } else if b >= at_new {
                assert!(got[n] == want3[n], "hard item moved to {moved_to}: block {b} is not as the last version");
            }
        }
        let mut planner = Planner::open(&st.dir, Settings::default()).unwrap();
        let s = planner.stretch_holding(frame(moved_to) - 1).unwrap().unwrap();
        assert_eq!((s.timeline.from_frame, s.to_frame), (frame(at(10, 0, 0)), frame(moved_to)), "hard item moved to {moved_to}");
        let c = planner.stretch_holding(frame(moved_to)).unwrap().unwrap();
        assert_eq!((c.from_frame, c.timeline.placed[0].item_id.as_str()), (frame(moved_to), "C"));
    }
}

fn block_time(b: u64) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(b) * 10_000_000).unwrap()
}

/// A version handed in too late for its hard item (in force from 200 ms after it): nothing
/// already rendered changes, the stretch on air is not cut, and the new log is heard from
/// the old stretch's end.
#[test]
fn a_version_too_late_for_its_hard_item_waits_for_the_stretch_to_end() {
    let st = Station::new();
    let (only1, only2) = (st.copy(), st.copy());
    let moved = log(vec![
        hard("A1", "music/a1.wav", at(10, 0, 0)),
        hard("C", "music/c.wav", at(10, 30, 0)),
        hard("B2", "music/b2.wav", at(11, 0, 0)),
    ]);
    only1.publish(&v1(), 0);
    only2.publish(&moved, 0);
    st.publish(&v1(), 0);
    st.publish(&moved, block(at(10, 30, 0)) + 20);
    takes_over_at(&st, &only1, &only2, block(at(11, 0, 0)), &[at(10, 30, 0), at(11, 0, 0)]);
}

fn untimed(id: &str, audio: &str, time: OffsetDateTime) -> Item {
    Item { timing: Timing::None, ..hard(id, audio, time) }
}

/// An edit further down the stretch on air (the song after next is replaced), handed in
/// while the first song plays: it is played, with nothing to hear at the hand-in, exactly as
/// if the new version had been there from the start.
#[test]
fn an_edit_ahead_in_the_stretch_on_air_is_played() {
    let st = Station::new();
    let (only1, only2) = (st.copy(), st.copy());
    let day = |third: &str| {
        log(vec![
            hard("A1", "music/a1.wav", at(10, 0, 0)),
            untimed("N2", "music/a2.wav", at(10, 0, 10)),
            untimed("N3", third, at(10, 0, 20)),
            hard("B2", "music/b2.wav", at(11, 0, 0)),
        ])
    };
    only1.publish(&day("music/b1.wav"), 0);
    only2.publish(&day("music/c.wav"), 0);
    st.publish(&day("music/b1.wav"), 0);
    let change = block(at(10, 0, 5));
    st.publish(&day("music/c.wav"), change);
    let checked = blocks(&[at(10, 0, 0), at(10, 0, 20), at(11, 0, 0)]);
    let (got, want1, want2) = (render_all(&st, &checked), render_all(&only1, &checked), render_all(&only2, &checked));
    for (i, &b) in checked.iter().enumerate() {
        assert!(got[i] == want2[i], "block {b}: not as the new version");
        if b < change {
            assert!(got[i] == want1[i], "block {b}: changed before the version was in force");
        }
    }
    let i = checked.binary_search(&block(at(10, 0, 22))).unwrap();
    assert!(want1[i] != want2[i], "the two versions do not differ where the edit is");
    // An edit of the song on air itself is not: the stretch plays on as it was to 11:00.
    let st2 = Station::new();
    st2.publish(&day("music/b1.wav"), 0);
    let mut other = day("music/b1.wav");
    other.items[0].audio = Some("music/c.wav".into());
    st2.publish(&other, change);
    let got2 = render_all(&st2, &checked);
    for (i, &b) in checked.iter().enumerate().filter(|(_, b)| **b < block(at(11, 0, 0))) {
        assert!(got2[i] == want1[i], "block {b}: the song on air was changed");
    }
    // The planner says which of the two waits, and until when: the same whenever it is asked.
    let mut planner = Planner::open(&st.dir, Settings::default()).unwrap();
    assert_eq!(planner.edit_waits_until(change).unwrap(), None, "an edit that is played is said to wait");
    let mut planner = Planner::open(&st2.dir, Settings::default()).unwrap();
    assert_eq!(planner.edit_waits_until(change).unwrap(), Some(frame(at(11, 0, 0))));
    let _ = planner.stretch_at(block(at(11, 30, 0))).unwrap();
    assert_eq!(planner.edit_waits_until(change).unwrap(), Some(frame(at(11, 0, 0))));
    assert_eq!(planner.edit_waits_until(change + 1).unwrap(), None, "not a version's first block");
}

/// Tomorrow's log handed in while today's under-running, playlist-style log is on air: the
/// fill that bridges to tomorrow's first item is planned as if the log had been there all
/// along (it starts from its beginning under the last song's tail, not part-way).
#[test]
fn the_next_days_log_handed_in_today_closes_today_with_fill() {
    let st = Station::new();
    let (only1, only2) = (st.copy(), st.copy());
    let today = log(vec![hard("A1", "music/a1.wav", at(10, 0, 0)), untimed("N2", "music/a2.wav", at(10, 0, 10))]);
    let tomorrow = DAY.next_day().unwrap();
    let t0 = at(10, 1, 0);
    let next = Log { station: "test-station".into(), date: tomorrow, items: vec![hard("T1", "music/b1.wav", t0), untimed("T2", "music/b2.wav", t0 + time::Duration::seconds(10))] };
    only1.publish(&today, 0);
    only2.publish(&today, 0);
    only2.publish(&next, 0);
    st.publish(&today, 0);
    let change = block(at(10, 0, 5));
    let checked = blocks(&[at(10, 0, 0), at(10, 0, 20), t0]);
    // An engine on air before the hand-in renders its way through it.
    let mut through = st.renderer();
    let split = checked.partition_point(|&b| b < change - 40);
    let mut through_out: Vec<Option<Vec<f32>>> = checked[..split].iter().map(|&b| render(&mut through, b)).collect();
    st.publish(&next, change);
    through.refresh_state();
    through_out.extend(checked[split..].iter().map(|&b| render(&mut through, b)));
    let (got, want1, want2) = (render_all(&st, &checked), render_all(&only1, &checked), render_all(&only2, &checked));
    for (i, &b) in checked.iter().enumerate() {
        assert!(through_out[i] == got[i], "block {b}: an engine that rendered through the hand-in differs from one started after it");
    }
    for (i, &b) in checked.iter().enumerate() {
        assert!(got[i] == want2[i], "block {b}: not as if tomorrow's log had been there all along");
        if b < change {
            assert!(got[i] == want1[i], "block {b}: changed before the version was in force");
        }
    }
    // Fill is on air between today's last song and tomorrow's first item, and T1 starts on time.
    let mut r = st.renderer();
    assert!(r.sounding(block(at(10, 0, 40))).iter().any(|(_, id)| id.contains("+fill")));
    assert_eq!(r.sounding(block(t0) + 10), vec![(tomorrow, "T1".to_string())]);
}

#[test]
fn corrupt_version_falls_back() {
    let st = Station::new();
    let only1 = st.copy();
    only1.publish(&v1(), 0);
    st.publish(&v1(), 0);
    st.publish(&v2(), 0);
    // Flip a byte of v2's file: its fnv no longer matches the list.
    let path = version_path(&st.state(), DAY, 2);
    let mut bytes = fs::read(&path).unwrap();
    let at_b1 = bytes.windows(2).position(|w| w == b"b1").unwrap();
    bytes[at_b1 + 1] = b'2';
    fs::write(&path, bytes).unwrap();
    let checked = blocks(&[at(10, 0, 0), at(11, 0, 0)]);
    let mut r = st.renderer();
    let got: Vec<_> = checked.iter().map(|&b| render(&mut r, b)).collect();
    assert_eq!(got, render_all(&only1, &checked), "v1 plays on");
    let unreadable: Vec<RenderEvent> =
        r.take_events().into_iter().filter(|e| matches!(e, RenderEvent::LogUnreadable { .. })).collect();
    assert_eq!(unreadable.len(), 1, "{unreadable:?}");
    assert!(
        matches!(&unreadable[0], RenderEvent::LogUnreadable { log_date, version: 2, .. } if *log_date == DAY),
        "{unreadable:?}"
    );
}

/// v3: one more set of songs at the same times.
fn v3() -> Log {
    log(vec![hard("C1", "music/c.wav", at(10, 0, 0)), hard("C2", "music/c.wav", at(11, 0, 0))])
}

/// What `st` renders for `checked` must be v1 before 11:00 and v3 from 11:00 on, whenever the
/// renderer was started; `publishes` are made in order while one renderer is on air.
fn v1_then_v3_at_eleven(publishes: &[(Log, OffsetDateTime)]) {
    let st = Station::new();
    let (only1, only3) = (st.copy(), st.copy());
    only1.publish(&v1(), 0);
    only3.publish(&v3(), 0);
    st.publish(&v1(), 0);
    let checked = blocks(&[at(10, 0, 0), at(10, 20, 0), at(10, 40, 0), at(11, 0, 0)]);
    let (want1, want3) = (render_all(&only1, &checked), render_all(&only3, &checked));
    // One engine is on air throughout: it sees each publish a little before its from_block.
    let mut running = st.renderer();
    let mut running_out = Vec::new();
    let mut next = 0;
    for &b in &checked {
        while next < publishes.len() && b + 500 >= block(publishes[next].1) {
            st.publish(&publishes[next].0, block(publishes[next].1));
            next += 1;
        }
        running.refresh_state();
        running_out.push(render(&mut running, b));
    }
    assert_eq!(next, publishes.len());
    // The others start after everything was published; one of them is asked backwards.
    let late_out = render_all(&st, &checked);
    let mut backwards = st.renderer();
    let mut back_out: Vec<_> = checked.iter().rev().map(|&b| render(&mut backwards, b)).collect();
    back_out.reverse();
    let eleven = block(at(11, 0, 0));
    for (i, &b) in checked.iter().enumerate() {
        let want = if b < eleven { &want1[i] } else { &want3[i] };
        assert!(late_out[i] == *want, "block {b}: a late engine");
        assert!(running_out[i] == *want, "block {b}: the engine on air throughout");
        assert!(back_out[i] == *want, "block {b}: rendered backwards");
    }
    let i = checked.binary_search(&block(at(11, 0, 1))).unwrap();
    assert!(want1[i] != want3[i] && want3[i].is_some());
}

/// A second version is published while the stretch on air is already finishing under the
/// takeover rule (a first new version waits for its end): the stretch still plays to its end
/// from the log it started with, and the newest version takes over there. The version in
/// between is never heard.
#[test]
fn a_second_publish_inside_a_stretch_that_is_finishing_waits_too() {
    v1_then_v3_at_eleven(&[(v2(), at(10, 20, 0)), (v3(), at(10, 40, 0))]);
}

/// Two versions in force from the same block: the higher version number is the one that takes
/// over, and the stretch on air waits as for one.
#[test]
fn two_versions_with_the_same_from_block_take_over_as_the_newer() {
    v1_then_v3_at_eleven(&[(v2(), at(10, 20, 0)), (v3(), at(10, 20, 0))]);
}
