//! Stop and resume (`state/commands.jsonl`), and the state lists looked at before every block:
//! a stop is a fade then written silence with the timeline moving on underneath, a resume
//! rejoins at full level, and a change to any list costs a bounded amount of work.

use std::fs::{self, File};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use aired_library::{Index, scan_once};
use aired_log::{Item, Kind, Log, Segue, Timing, publish};
use aired_media::{Shape, tone, write_wav_i16};
use aired_render::{
    COMMANDS_FILE, FRAMES_PER_BLOCK, Hold, HoldRecord, NewRecord, RecordKind, RenderEvent, Renderer, Settings, Skip,
    append_hold, append_skip, read_holds, stopped_at,
};
use tempfile::TempDir;
use time::macros::date;
use time::{Date, OffsetDateTime};

const DAY: Date = date!(2026 - 06 - 01);
/// Rows are effective long before any test's segment (2026-01-01T00:00:00Z).
const EARLY_NS: u64 = 1_767_225_600_000_000_000;
const FPB: u64 = FRAMES_PER_BLOCK;
const SENTINEL: f32 = 0.25;
/// The default hard fade, 50 ms, in frames.
const FADE: u64 = 2_400;

fn at(h: u8, m: u8, s: u8) -> OffsetDateTime {
    DAY.with_hms(h, m, s).unwrap().assume_utc()
}

fn block(t: OffsetDateTime) -> u64 {
    (t.unix_timestamp_nanos() / 10_000_000) as u64
}

fn item(id: &str, audio: &str, time: OffsetDateTime, timing: Timing) -> Item {
    Item {
        id: id.into(),
        kind: Kind::Song,
        audio: Some(audio.into()),
        time,
        timing,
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

fn stop(from_block: u64) -> HoldRecord {
    HoldRecord { kind: Hold::Stop, from_block }
}

fn resume(from_block: u64) -> HoldRecord {
    HoldRecord { kind: Hold::Resume, from_block }
}

struct Station {
    _tmp: TempDir,
    dir: PathBuf,
}

impl Station {
    /// Songs a (10 s), b (10 s), c (20 s) and two fill files, scanned; nothing published.
    fn new() -> Station {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("test-station");
        let st = Station { _tmp: tmp, dir };
        st.tone("music/a.wav", 10_000, 440.0);
        st.tone("music/b.wav", 10_000, 660.0);
        st.tone("music/c.wav", 20_000, 330.0);
        st.tone("fill/f3.wav", 3_000, 550.0);
        st.tone("fill/f5.wav", 5_000, 650.0);
        let mut ix = Index::open_rw(&st.dir).unwrap();
        let report = scan_once(&st.dir, &mut ix, Some(EARLY_NS));
        assert!(report.rejected.is_empty() && report.errors.is_empty(), "{report:?}");
        fs::create_dir_all(st.state()).unwrap();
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

    fn state(&self) -> PathBuf {
        self.dir.join("state")
    }

    fn renderer(&self) -> Renderer {
        Renderer::new(&self.dir, Settings::default()).unwrap()
    }

    /// A then B from 10:00:00, then C, A, B: a minute of programme without gaps.
    fn ab(&self) {
        let items = vec![
            item("A", "music/a.wav", at(10, 0, 0), Timing::Hard),
            item("B", "music/b.wav", at(10, 0, 0), Timing::None),
            item("C", "music/c.wav", at(10, 0, 0), Timing::None),
            item("A2", "music/a.wav", at(10, 0, 0), Timing::None),
            item("B2", "music/b.wav", at(10, 0, 0), Timing::None),
        ];
        publish(&self.state(), &log(items), 0).unwrap();
    }
}

/// The block, or None when the renderer did not write it (then `out` must be untouched).
fn render(r: &mut Renderer, b: u64) -> Option<Vec<f32>> {
    let mut out = vec![SENTINEL; 960];
    if r.render_block(b, &mut out).unwrap() {
        Some(out)
    } else {
        assert!(out.iter().all(|&s| s == SENTINEL), "block {b} not written but `out` was touched");
        None
    }
}

/// The fade factor for frame `f` of a block that is not stopped, written out from the rule:
/// the first stopped block after it, F, if `F × 480 − f` is at most the fade length.
fn fade_for(holds: &[HoldRecord], b: u64, f: u64) -> f32 {
    let Some(next) = (b + 1..=b + 10).find(|&k| stopped_at(holds, k)) else {
        return 1.0;
    };
    let d = next * FPB - f;
    if d <= FADE { d as f32 / FADE as f32 } else { 1.0 }
}

/// What a stopped renderer must give for block `b`, from the plain render of it.
fn expected(holds: &[HoldRecord], b: u64, plain: &Option<Vec<f32>>) -> Option<Vec<f32>> {
    if stopped_at(holds, b) {
        return Some(vec![0.0; 960]);
    }
    let mut out = plain.clone()?;
    for (j, pair) in out.chunks_exact_mut(2).enumerate() {
        let g = fade_for(holds, b, b * FPB + j as u64);
        pair[0] *= g;
        pair[1] *= g;
    }
    Some(out)
}

/// Every event but the stop and resume ones.
fn timeline_events(events: Vec<RenderEvent>) -> Vec<RenderEvent> {
    events.into_iter().filter(|e| !matches!(e, RenderEvent::Stopped { .. } | RenderEvent::Resumed { .. })).collect()
}

#[test]
fn stopped_at_follows_last_record() {
    assert!(!stopped_at(&[], 5));
    let one = [stop(100)];
    assert!(!stopped_at(&one, 99));
    assert!(stopped_at(&one, 100) && stopped_at(&one, 1_000_000));
    let both = [stop(100), resume(150)];
    assert!(stopped_at(&both, 149) && !stopped_at(&both, 150) && !stopped_at(&both, 151));
    // Each record sets the state from its block on, whatever order the lines are in.
    let reversed = [resume(150), stop(100)];
    for b in [99, 100, 149, 150, 200] {
        assert_eq!(stopped_at(&reversed, b), stopped_at(&both, b), "block {b}");
    }
    // Of two records with the same block, the later line.
    assert!(!stopped_at(&[stop(100), resume(100)], 100));
    assert!(stopped_at(&[resume(100), stop(100)], 100));
    // Stop, resume, stop.
    let three = [stop(10), resume(20), stop(30)];
    let states: Vec<bool> = [9, 10, 19, 20, 29, 30, 99].iter().map(|&b| stopped_at(&three, b)).collect();
    assert_eq!(states, [false, true, true, false, false, true, true]);
}

#[test]
fn commands_file_round_trips_and_ignores_torn_lines() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(read_holds(dir.path()).unwrap(), vec![]);
    append_hold(dir.path(), &stop(7)).unwrap();
    append_hold(dir.path(), &resume(9)).unwrap();
    assert_eq!(read_holds(dir.path()).unwrap(), vec![stop(7), resume(9)]);
    let path = dir.path().join(COMMANDS_FILE);
    assert_eq!(fs::read_to_string(&path).unwrap(), "{\"kind\":\"stop\",\"from_block\":7}\n{\"kind\":\"resume\",\"from_block\":9}\n");
    // A writer died mid-line; an unknown kind is ignored; the next line is still read whole.
    let mut bytes = fs::read(&path).unwrap();
    bytes.extend_from_slice(b"{\"kind\":\"pause\",\"from_block\":10}\n{\"kind\":\"sto");
    fs::write(&path, bytes).unwrap();
    assert_eq!(read_holds(dir.path()).unwrap(), vec![stop(7), resume(9)]);
    append_hold(dir.path(), &stop(11)).unwrap();
    assert_eq!(read_holds(dir.path()).unwrap(), vec![stop(7), resume(9), stop(11)]);
}

#[test]
fn stop_fades_then_silence_then_resume_rejoins() {
    let st = Station::new();
    st.ab();
    let b0 = block(at(10, 0, 0));
    let range = b0 + 500..b0 + 2_000;
    let mut plain_r = st.renderer();
    let plain: Vec<Option<Vec<f32>>> = range.clone().map(|k| render(&mut plain_r, k)).collect();
    assert!(plain.iter().all(Option::is_some), "the plain render has gaps");
    let plain_events = timeline_events(plain_r.take_events());
    // Stopped across A's end and B's start; resumed in the middle of B.
    let (f, g) = (b0 + 800, b0 + 1_500);
    let holds = [stop(f), resume(g)];
    // One renderer reads the list at start, one finds it appended while running.
    let mut early = st.renderer();
    for k in b0 + 400..range.start {
        render(&mut early, k);
    }
    early.take_events();
    for h in &holds {
        append_hold(&st.state(), h).unwrap();
    }
    let mut late = st.renderer();
    for (name, r) in [("appended", &mut early), ("read at start", &mut late)] {
        for (i, k) in range.clone().enumerate() {
            let got = render(r, k);
            if k < f - 5 || k >= g {
                assert_eq!(got, plain[i], "{name}: block {k} differs from the plain render");
            } else if k < f {
                let want = expected(&holds, k, &plain[i]).unwrap();
                assert_eq!(got.as_ref(), Some(&want), "{name}: block {k} is not the fade");
                assert_ne!(got, plain[i], "{name}: block {k} not faded");
            } else {
                assert_eq!(got, Some(vec![0.0; 960]), "{name}: block {k} should be written silence");
            }
        }
        // The fade ends at the stop's first frame: the last frame before it is at 1/2400.
        let last = render(r, f - 1).unwrap();
        let p = plain[(f - 1 - range.start) as usize].as_ref().unwrap();
        assert_eq!(last[958], p[958] * (1.0 / FADE as f32), "{name}");
        let events = r.take_events();
        let holds_seen: Vec<&RenderEvent> =
            events.iter().filter(|e| matches!(e, RenderEvent::Stopped { .. } | RenderEvent::Resumed { .. })).collect();
        assert_eq!(holds_seen, [&RenderEvent::Stopped { block: f }, &RenderEvent::Resumed { block: g }], "{name}");
        // The item events follow the timeline through the stop.
        assert_eq!(timeline_events(events), plain_events, "{name}");
    }
    assert!(early.stopped(f) && !early.stopped(g) && !early.stopped(f - 1));
}

/// A stop whose fade would overlap a resume or another stop: the rule is the same for every
/// block (fade towards the next stopped block, from where the block is), and the same in a
/// renderer that read the list at start and one that read it line by line while running.
#[test]
fn overlapping_stops_fade_by_one_rule() {
    let st = Station::new();
    st.ab();
    let b0 = block(at(10, 0, 0));
    let range = b0 + 500..b0 + 900;
    let mut plain_r = st.renderer();
    let plain: Vec<Option<Vec<f32>>> = range.clone().map(|k| render(&mut plain_r, k)).collect();
    let f = b0 + 600;
    // Stopped for 2 blocks, playing for 2, stopped again; a resume 3 blocks after a stop and a
    // second stop 1 block after that resume; then a stop in the middle of another's fade.
    let holds =
        [stop(f), resume(f + 2), stop(f + 4), resume(f + 50), stop(f + 53), resume(f + 54), stop(f + 100), stop(f + 102), resume(f + 150)];
    let mut early = st.renderer();
    for k in b0 + 400..range.start {
        render(&mut early, k);
    }
    for h in &holds {
        append_hold(&st.state(), h).unwrap();
    }
    let mut late = st.renderer();
    for (i, k) in range.clone().enumerate() {
        let want = expected(&holds, k, &plain[i]);
        assert_eq!(render(&mut early, k), want, "appended: block {k}");
        assert_eq!(render(&mut late, k), want, "read at start: block {k}");
    }
    // Rendered backwards, the same.
    let mut back = st.renderer();
    let indexed: Vec<(usize, u64)> = range.clone().enumerate().collect();
    for &(i, k) in indexed.iter().rev() {
        assert_eq!(render(&mut back, k), expected(&holds, k, &plain[i]), "backwards: block {k}");
    }
    // Between a resume and a stop two blocks later, the fade starts part-way: the block just
    // before the stop starts at 480 / 2400.
    let between = render(&mut late, f + 3).unwrap();
    let p = plain[(f + 3 - range.start) as usize].as_ref().unwrap();
    assert_eq!(between[0], p[0] * (480.0 / FADE as f32));
}

#[test]
fn holds_never_rebuild_stretches() {
    let st = Station::new();
    st.ab();
    let b0 = block(at(10, 0, 0));
    let mut r = st.renderer();
    for k in b0 + 100..b0 + 200 {
        render(&mut r, k);
    }
    let builds = r.stretch_builds();
    append_hold(&st.state(), &stop(b0 + 300)).unwrap();
    assert!(r.refresh_state());
    append_hold(&st.state(), &resume(b0 + 400)).unwrap();
    for k in b0 + 200..b0 + 500 {
        assert!(r.refresh_state() || k > b0 + 200, "the resume was not seen");
        render(&mut r, k);
    }
    assert_eq!(r.stretch_builds(), builds, "a stop or resume rebuilt the timeline");
}

/// A station whose log was published 50 times in the hour, with a hard item every minute:
/// every change point waits for its own stretch to end, so the rule's chain of takeovers takes
/// one stretch build per version. A skip, a stop or one more version afterwards must cost a
/// few builds, not the chain again.
#[test]
fn a_change_after_many_versions_costs_a_bounded_number_of_builds() {
    let st = Station::new();
    let minutes = |song: &str, tag: &str| {
        log((0..=60)
            .map(|m| {
                let t = at(10, 0, 0) + time::Duration::minutes(m);
                item(&format!("{tag}{m}"), &format!("music/{song}.wav"), t, Timing::Hard)
            })
            .collect())
    };
    let (va, vb) = (minutes("a", "A"), minutes("b", "B"));
    publish(&st.state(), &va, 0).unwrap();
    for i in 0..50 {
        let from = block(at(10, 0, 30) + time::Duration::minutes(i));
        publish(&st.state(), if i % 2 == 0 { &vb } else { &va }, from).unwrap();
    }
    let k1 = block(at(10, 50, 10));
    let mut r = st.renderer();
    render(&mut r, k1).unwrap();
    let chain = r.stretch_builds();
    assert!(chain >= 50, "only {chain} builds for the chain: the test does not test anything");
    render(&mut r, k1 + 1).unwrap();
    assert_eq!(r.stretch_builds(), chain, "a cached block rebuilt something");

    let bounded = |r: &mut Renderer, what: &str, from: u64| {
        let before = r.stretch_builds();
        assert!(r.refresh_state(), "{what}: not seen");
        for k in from..from + 5 {
            render(r, k).unwrap();
        }
        let spent = r.stretch_builds() - before;
        assert!(spent <= 4, "{what}: {spent} stretch builds after the change");
    };
    // A skip of the item on air, one second ahead.
    let on_air = r.sounding(k1 + 2)[0].1.clone();
    append_skip(&st.state(), &Skip { log_date: DAY, item_id: on_air.clone(), from_block: k1 + 100 }).unwrap();
    bounded(&mut r, "skip", k1 + 2);
    // One more version, in force a few seconds ahead.
    publish(&st.state(), &minutes("c", "C"), k1 + 300).unwrap();
    bounded(&mut r, "publish", k1 + 7);
    // A stop costs nothing.
    let before = r.stretch_builds();
    append_hold(&st.state(), &stop(k1 + 500)).unwrap();
    assert!(r.refresh_state());
    render(&mut r, k1 + 12).unwrap();
    assert_eq!(r.stretch_builds(), before, "a stop rebuilt something");

    // And what is kept is right: block for block what a renderer started now gives.
    let mut fresh = st.renderer();
    for k in (k1 + 12..k1 + 1_200).chain([block(at(10, 51, 1)), block(at(10, 52, 1))]) {
        assert_eq!(render(&mut r, k), render(&mut fresh, k), "block {k}");
    }
    assert!(r.sounding(k1 + 150).iter().all(|(_, id)| *id != on_air), "the skip was not applied");
}

/// A station that has published one log a day for four months (each at noon the day before,
/// a hard item every hour). The rule follows change points back for a bounded time only, so
/// an engine started today does a bounded number of stretch builds for its first block,
/// whatever the station's age; and the first block of the next UTC day, worked out from a
/// base a day later, costs next to nothing (the stretches built for the old base are kept).
#[test]
fn a_long_history_costs_a_bounded_number_of_builds() {
    let st = Station::new();
    let days = 122;
    for i in 0..days {
        let date = DAY + time::Duration::days(i);
        let items = (0..24u8)
            .map(|h| {
                let t = date.with_hms(h, 0, 0).unwrap().assume_utc();
                item(&format!("H{h}"), if h % 2 == 0 { "music/a.wav" } else { "music/b.wav" }, t, Timing::Hard)
            })
            .collect();
        let noon_before = date.previous_day().unwrap().with_hms(12, 0, 0).unwrap().assume_utc();
        publish(&st.state(), &Log { station: "test-station".into(), date, items }, block(noon_before)).unwrap();
    }
    let day = |i: i64| block((DAY + time::Duration::days(i)).with_hms(10, 0, 10).unwrap().assume_utc());
    let mut r = st.renderer();
    render(&mut r, day(120)).unwrap();
    let first = r.stretch_builds();
    assert!(first >= 8, "only {first} builds: the test does not test anything");
    assert!(first <= 20, "{first} stretch builds for the first block of a station 120 days old");
    // The next UTC day: two new change points (yesterday's noon publish, the midnight) and
    // the block's own stretch.
    render(&mut r, day(121)).unwrap();
    let next_day = r.stretch_builds() - first;
    assert!(next_day <= 4, "{next_day} stretch builds for the first block of the next day");
    // What is kept is right: a fresh engine renders the same.
    let mut fresh = st.renderer();
    for k in day(121)..day(121) + 20 {
        assert_eq!(render(&mut r, k), render(&mut fresh, k), "block {k}");
    }
}

#[test]
fn refresh_state_reports_what_was_read_new() {
    let st = Station::new();
    st.ab();
    let b0 = block(at(10, 0, 0));
    append_hold(&st.state(), &stop(b0 + 9_000)).unwrap();
    let mut r = st.renderer();
    render(&mut r, b0).unwrap();
    // What was there at the start is not news.
    assert!(!r.refresh_state());
    assert_eq!(r.take_new_records(), vec![]);
    append_skip(&st.state(), &Skip { log_date: DAY, item_id: "C".into(), from_block: b0 + 50 }).unwrap();
    append_hold(&st.state(), &resume(b0 + 9_100)).unwrap();
    publish(&st.state(), &log(vec![item("X", "music/c.wav", at(10, 0, 0), Timing::Hard)]), b0 + 70).unwrap();
    assert!(r.refresh_state());
    let mut got = r.take_new_records();
    got.sort_by_key(|n| n.from_block);
    // A resume (or stop) can change the fade in the 5 blocks before it.
    assert_eq!(
        got,
        vec![
            NewRecord { kind: RecordKind::Skip, from_block: b0 + 50, changes_from: b0 + 50 },
            NewRecord { kind: RecordKind::Log, from_block: b0 + 70, changes_from: b0 + 70 },
            NewRecord { kind: RecordKind::Resume, from_block: b0 + 9_100, changes_from: b0 + 9_095 },
        ]
    );
    assert!(!r.refresh_state());
    assert_eq!(r.take_new_records(), vec![]);
    // Read by a render that was not preceded by `refresh_state` (the render right after one
    // does not look again), still reported.
    render(&mut r, b0 + 1).unwrap();
    append_hold(&st.state(), &stop(b0 + 9_200)).unwrap();
    render(&mut r, b0 + 2).unwrap();
    let stop_rec = NewRecord { kind: RecordKind::Stop, from_block: b0 + 9_200, changes_from: b0 + 9_195 };
    assert_eq!(r.take_new_records(), vec![stop_rec]);
}

/// A stop / resume list that cannot be read keeps the one already read, and is reported once
/// per outage.
#[test]
fn unreadable_commands_keep_the_previous_list() {
    let st = Station::new();
    st.ab();
    let b0 = block(at(10, 0, 0));
    append_hold(&st.state(), &stop(b0 + 100)).unwrap();
    let mut r = st.renderer();
    assert_eq!(render(&mut r, b0 + 100), Some(vec![0.0; 960]));
    let file = st.state().join(COMMANDS_FILE);
    let saved = fs::read(&file).unwrap();
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    for k in b0 + 101..b0 + 200 {
        assert_eq!(render(&mut r, k), Some(vec![0.0; 960]), "block {k}: the stop was lost");
    }
    let unreadable = r.take_events().into_iter().filter(|e| matches!(e, RenderEvent::CommandsUnreadable { .. })).count();
    assert_eq!(unreadable, 1, "once per outage");
    fs::remove_dir(&file).unwrap();
    fs::write(&file, &saved).unwrap();
    append_hold(&st.state(), &resume(b0 + 250)).unwrap();
    assert!(render(&mut r, b0 + 260).unwrap().iter().any(|&s| s != 0.0), "the resume was not read");
}
