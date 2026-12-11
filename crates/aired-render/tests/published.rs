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

#[test]
fn moved_hard_event_waits() {
    let st = Station::new();
    let (only1, only2) = (st.copy(), st.copy());
    // v2 adds a hard item at 10:30, and plays B2 at 11:00.
    let moved = log(vec![
        hard("A1", "music/a1.wav", at(10, 0, 0)),
        hard("C", "music/c.wav", at(10, 30, 0)),
        hard("B2", "music/b2.wav", at(11, 0, 0)),
    ]);
    only1.publish(&v1(), 0);
    only2.publish(&moved, 0);
    st.publish(&v1(), 0);
    st.publish(&moved, block(at(10, 20, 0)));
    let checked = blocks(&[at(10, 30, 0), at(11, 0, 0)]);
    let (got, want1, want2) = (render_all(&st, &checked), render_all(&only1, &checked), render_all(&only2, &checked));
    let eleven = block(at(11, 0, 0));
    for (i, &b) in checked.iter().enumerate() {
        let want = if b < eleven { &want1[i] } else { &want2[i] };
        assert!(got[i] == *want, "block {b}");
    }
    // C would have been heard at 10:30 under the new log alone.
    let i = checked.binary_search(&block(at(10, 30, 1))).unwrap();
    assert!(want2[i] != want1[i]);
    // Asked about 10:30 first (nothing cached from earlier blocks), the planner agrees.
    let mut planner = Planner::open(&st.dir, Settings::default()).unwrap();
    let on_air = planner.stretch_at(block(at(10, 30, 1))).unwrap().unwrap();
    assert_eq!((on_air.from_frame, on_air.to_frame), (frame(at(10, 0, 0)), frame(at(11, 0, 0))));
    let mut late = st.renderer();
    // So does a renderer started at 10:30:01.
    assert!(render(&mut late, block(at(10, 30, 1))) == want1[i]);
}

#[test]
fn moved_earlier_hard_event_is_joined_at_the_old_one() {
    let st = Station::new();
    let (only1, only2) = (st.copy(), st.copy());
    // v2 moves the 11:00 event to 10:59:55: the v1 stretch runs to 11:00, then v2's stretch
    // from 10:59:55 is joined 5 s in.
    let moved = log(vec![hard("A1", "music/a1.wav", at(10, 0, 0)), hard("B2", "music/b2.wav", at(10, 59, 55))]);
    only1.publish(&v1(), 0);
    only2.publish(&moved, 0);
    st.publish(&v1(), 0);
    st.publish(&moved, block(at(10, 20, 0)));
    let checked = blocks(&[at(11, 0, 0)]);
    let (got, want1, want2) = (render_all(&st, &checked), render_all(&only1, &checked), render_all(&only2, &checked));
    let eleven = block(at(11, 0, 0));
    for (i, &b) in checked.iter().enumerate() {
        let want = if b < eleven { &want1[i] } else { &want2[i] };
        assert!(got[i] == *want, "block {b}");
    }
    let mut planner = Planner::open(&st.dir, Settings::default()).unwrap();
    let joined = planner.stretch_at(eleven).unwrap().unwrap();
    assert_eq!(joined.from_frame, frame(at(10, 59, 55)));
    let before = planner.stretch_at(eleven - 1).unwrap().unwrap();
    assert_eq!((before.from_frame, before.to_frame), (frame(at(10, 0, 0)), frame(at(11, 0, 0))));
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
