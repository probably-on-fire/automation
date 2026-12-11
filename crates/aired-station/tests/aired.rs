//! The record of what aired: the pure rule (`rows`) on hand-built stretches, then the recorder
//! over a real station folder and a written events file.

use aired_library::{Index, scan_once};
use aired_log::{Item, Kind, Log, Segue, Timing, publish};
use aired_media::{Shape, tone, write_wav_i16};
use aired_render::{
    DropReason, Dropped, FRAMES_PER_BLOCK, Hold, HoldRecord, Outcome, Placed, Settings, Stretch, Timeline,
};
use aired_ring::{Source, SourceRun};
use aired_station::aired::{AiredRow, Ended, MAX_BACKFILL_BLOCKS, PlayedAs, Recorder, rows};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use time::{Date, OffsetDateTime, macros::date};

/// 2026-12-10 10:00:00 UTC, in blocks.
const T: u64 = 179_689_680_000;
const DAY: Date = date!(2026 - 12 - 10);

fn at_block(b: u64) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(b) * 10_000_000).unwrap()
}

fn item(id: &str, block: u64, kind: Kind) -> Item {
    Item {
        id: id.into(),
        kind,
        audio: Some(format!("music/{id}.wav")),
        time: at_block(block),
        timing: Timing::None,
        segue: Segue::Cue,
        droppable: false,
        hour: None,
        break_id: None,
        title: Some(format!("Title {id}")),
        artist: Some(format!("Artist {id}")),
        command: None,
    }
}

fn placed(id: &str, start: u64, blocks: u64, outcome: Outcome, role: Outcome) -> Placed {
    Placed {
        item_id: id.into(),
        log_date: DAY,
        path: format!("played/{id}.wav"),
        version: 1,
        store_file: String::new(),
        start_frame: start * FRAMES_PER_BLOCK,
        file_from: 0,
        file_to: blocks * FRAMES_PER_BLOCK,
        gain: 1.0,
        fade_out: None,
        outcome,
        role,
    }
}

fn scheduled(id: &str, start: u64, blocks: u64) -> Placed {
    placed(id, start, blocks, Outcome::AsScheduled, Outcome::AsScheduled)
}

/// A stretch holding blocks `[from, to)` with these items in its log.
fn stretch(from: u64, to: u64, placed: Vec<Placed>, dropped: Vec<Dropped>, items: Vec<Item>) -> Stretch {
    let tl = Timeline {
        placed,
        dropped,
        from_frame: from * FRAMES_PER_BLOCK,
        to_frame: to * FRAMES_PER_BLOCK,
        hard_anchor: true,
    };
    let log = Log { station: "wtst".into(), date: DAY, items };
    Stretch { from_frame: from * FRAMES_PER_BLOCK, timeline: Arc::new(tl), logs: vec![Arc::new(log)] }
}

fn run(from_block: u64, to_block: u64, source: Source) -> SourceRun {
    SourceRun { from_block, to_block, source }
}

fn engine(from: u64, to: u64) -> SourceRun {
    run(from, to, Source::EngineA)
}

/// The rows of one stretch for a window that holds it all.
fn rows_of(st: Stretch, runs: &[SourceRun], holds: &[HoldRecord]) -> Vec<AiredRow> {
    rows(&[st], runs, holds, T - 10_000, T + 100_000)
}

/// A 30 s spot at T, alone in its stretch.
fn spot(p: Placed) -> Stretch {
    stretch(T, T + 3_000, vec![p], vec![], vec![item("s1", T, Kind::Spot)])
}

#[test]
fn complete_item() {
    let r = rows_of(spot(scheduled("s1", T, 3_000)), &[engine(T - 100, T + 4_000)], &[]);
    assert_eq!(r.len(), 1);
    let r = &r[0];
    assert_eq!((r.item_id.as_str(), r.log_date, r.kind), ("s1", DAY, Some(Kind::Spot)));
    assert_eq!((r.title.as_deref(), r.artist.as_deref()), (Some("Title s1"), Some("Artist s1")));
    assert_eq!(r.path.as_deref(), Some("played/s1.wav"));
    assert_eq!((r.start_block, r.end_block), (T, T + 3_000));
    assert_eq!((r.start, r.end), (at_block(T), at_block(T + 3_000)));
    assert_eq!((r.played_as.clone(), r.ended, r.on_air_ms, r.aired), (PlayedAs::Scheduled, Ended::Complete, 30_000, true));
    assert!(r.faults.is_empty(), "{:?}", r.faults);
    // Engine B counts as much as engine A.
    let r = rows_of(spot(scheduled("s1", T, 3_000)), &[run(T, T + 3_000, Source::EngineB)], &[]);
    assert_eq!((r[0].on_air_ms, r[0].ended), (30_000, Ended::Complete));
}

#[test]
fn cut_at_hard_event() {
    // Cut to 20 s by the hard item at T + 2000: its range is the part scheduled to sound.
    let st = spot(placed("s1", T, 2_000, Outcome::Cut, Outcome::AsScheduled));
    let r = rows_of(st, &[engine(T, T + 3_000)], &[]);
    assert_eq!((r[0].end_block, r[0].ended, r[0].on_air_ms, r[0].aired), (T + 2_000, Ended::Cut, 20_000, true));
    assert_eq!(r[0].played_as, PlayedAs::Scheduled);
}

#[test]
fn stand_in_keeps_for_item() {
    let role = Outcome::StandIn { for_item: "s1".into() };
    let r = rows_of(spot(placed("s1", T, 2_000, Outcome::Cut, role)), &[engine(T, T + 3_000)], &[]);
    assert_eq!(r[0].played_as, PlayedAs::StandIn { for_item: "s1".into() });
    assert_eq!(r[0].ended, Ended::Cut);
    // The log item describes the file that did not play.
    assert_eq!((r[0].kind, r[0].title.as_deref()), (None, None));
    assert_eq!(r[0].path.as_deref(), Some("played/s1.wav"));
    // Not cut: still a stand-in.
    let role = Outcome::StandIn { for_item: "s1".into() };
    let r = rows_of(spot(placed("s1", T, 3_000, role.clone(), role)), &[engine(T, T + 3_000)], &[]);
    assert_eq!((r[0].played_as.clone(), r[0].ended), (PlayedAs::StandIn { for_item: "s1".into() }, Ended::Complete));
}

#[test]
fn cut_fill_is_still_fill() {
    let r = rows_of(spot(placed("s1+fill1", T, 1_500, Outcome::Cut, Outcome::Fill)), &[engine(T, T + 3_000)], &[]);
    assert_eq!((r[0].played_as.clone(), r[0].ended, r[0].kind), (PlayedAs::Fill, Ended::Cut, None));
    let r = rows_of(spot(placed("s1+fill1", T, 1_500, Outcome::Fill, Outcome::Fill)), &[engine(T, T + 3_000)], &[]);
    assert_eq!((r[0].played_as.clone(), r[0].ended), (PlayedAs::Fill, Ended::Complete));
}

#[test]
fn fallback_in_the_middle_marks_not_aired() {
    let runs = [engine(T - 50, T + 1_000), run(T + 1_000, T + 1_120, Source::Fallback), engine(T + 1_120, T + 4_000)];
    let r = rows_of(spot(scheduled("s1", T, 3_000)), &runs, &[]);
    assert_eq!((r[0].on_air_ms, r[0].aired, r[0].ended), (28_800, false, Ended::NotAired));
    assert_eq!(r[0].faults, ["fallback 1200 ms"]);
}

#[test]
fn fallback_400_ms_still_aired() {
    let runs = [engine(T, T + 1_000), run(T + 1_000, T + 1_040, Source::Fallback), engine(T + 1_040, T + 3_000)];
    let r = rows_of(spot(scheduled("s1", T, 3_000)), &runs, &[]);
    assert_eq!((r[0].on_air_ms, r[0].aired, r[0].ended), (29_600, true, Ended::Complete));
    assert_eq!(r[0].faults, ["fallback 400 ms"]);
}

#[test]
fn stopped_items_not_aired() {
    // Stopped all through: the engines play silence and the output takes it from them.
    let holds = [HoldRecord { kind: Hold::Stop, from_block: T - 10 }];
    let r = rows_of(spot(scheduled("s1", T, 3_000)), &[engine(T, T + 3_000)], &holds);
    assert_eq!((r[0].on_air_ms, r[0].aired, r[0].ended), (0, false, Ended::NotAired));
    assert_eq!(r[0].faults, ["stopped"]);
    // Stopped for the first second, then resumed.
    let holds = [HoldRecord { kind: Hold::Stop, from_block: T - 10 }, HoldRecord { kind: Hold::Resume, from_block: T + 100 }];
    let r = rows_of(spot(scheduled("s1", T, 3_000)), &[engine(T, T + 3_000)], &holds);
    assert_eq!((r[0].on_air_ms, r[0].aired), (29_000, false));
    assert_eq!(r[0].faults, ["stopped"]);
}

#[test]
fn output_down_and_silence_are_not_on_air() {
    // No record for the first 300 ms; silence for 200 ms.
    let runs = [engine(T + 30, T + 1_000), run(T + 1_000, T + 1_020, Source::Silence), engine(T + 1_020, T + 3_000)];
    let r = rows_of(spot(scheduled("s1", T, 3_000)), &runs, &[]);
    assert_eq!((r[0].on_air_ms, r[0].aired), (29_500, true));
    assert_eq!(r[0].faults, ["silence 200 ms", "output down 300 ms"]);
    let r = rows_of(spot(scheduled("s1", T, 3_000)), &[], &[]);
    assert_eq!((r[0].on_air_ms, r[0].ended), (0, Ended::NotAired));
    assert_eq!(r[0].faults, ["output down 30000 ms"]);
}

#[test]
fn a_replayed_block_counts_once() {
    // A backward clock jump: blocks T+1000..T+1500 played twice.
    let runs = [engine(T, T + 1_500), engine(T + 1_000, T + 3_000)];
    let r = rows_of(spot(scheduled("s1", T, 3_000)), &runs, &[]);
    assert_eq!((r[0].on_air_ms, r[0].ended), (30_000, Ended::Complete));
    assert_eq!(r[0].faults, ["replayed 5000 ms"]);
}

#[test]
fn dropped_item_row() {
    let mut droppable = item("s2", T + 3_000, Kind::Spot);
    droppable.droppable = true;
    let dropped = vec![Dropped { item_id: "s2".into(), log_date: DAY, reason: DropReason::Droppable }];
    let st = stretch(T, T + 3_000, vec![scheduled("s1", T, 3_000)], dropped, vec![item("s1", T, Kind::Song), droppable]);
    let r = rows(std::slice::from_ref(&st), &[engine(T, T + 3_000)], &[], T + 2_000, T + 3_001);
    assert_eq!(r.len(), 2, "{r:?}");
    let d = r.iter().find(|r| r.item_id == "s2").unwrap();
    assert_eq!((d.ended, d.on_air_ms, d.aired, d.kind), (Ended::Dropped, 0, false, Some(Kind::Spot)));
    assert_eq!(d.faults, ["dropped: droppable"]);
    assert_eq!((d.start_block, d.end_block, d.start, d.end), (T + 3_000, T + 3_000, at_block(T + 3_000), at_block(T + 3_000)));
    assert_eq!(d.path.as_deref(), Some("music/s2.wav"));
    // Written once, when the stretch ends: not in a window before its end.
    assert!(rows(std::slice::from_ref(&st), &[], &[], T + 2_000, T + 3_000).iter().all(|r| r.item_id != "s2"));
}

#[test]
fn skipped_item_row() {
    let dropped = vec![Dropped { item_id: "s2".into(), log_date: DAY, reason: DropReason::Skipped }];
    let st = stretch(T, T + 3_000, vec![scheduled("s1", T, 3_000)], dropped, vec![item("s1", T, Kind::Song), item("s2", T + 1_500, Kind::Spot)]);
    let r = rows_of(st, &[engine(T, T + 3_000)], &[]);
    let s = r.iter().find(|r| r.item_id == "s2").unwrap();
    assert_eq!((s.ended, s.on_air_ms, s.aired, s.start_block), (Ended::Skipped, 0, false, T + 1_500));
    assert!(s.faults.is_empty());
}

#[test]
fn a_row_belongs_to_the_window_its_item_ends_in() {
    let st = stretch(T, T + 6_000, vec![scheduled("a", T, 3_000), scheduled("b", T + 3_000, 3_000)], vec![], vec![]);
    let ids = |from, to| rows(std::slice::from_ref(&st), &[], &[], from, to).into_iter().map(|r| r.item_id).collect::<Vec<_>>();
    assert_eq!(ids(T, T + 3_000), Vec::<String>::new());
    assert_eq!(ids(T + 3_000, T + 3_001), ["a"]);
    assert_eq!(ids(T + 3_001, T + 6_001), ["b"]);
}

#[test]
fn a_stretch_joined_part_way_counts_from_where_it_holds() {
    // Joined at T + 1000: "a" (scheduled before) is not its; "b" sounds only from there.
    let mut st = stretch(T, T + 6_000, vec![scheduled("a", T, 900), scheduled("b", T + 900, 3_000)], vec![], vec![]);
    st.from_frame = (T + 1_000) * FRAMES_PER_BLOCK;
    let r = rows_of(st, &[engine(T, T + 6_000)], &[]);
    assert_eq!(r.len(), 1);
    assert_eq!((r[0].item_id.as_str(), r[0].start_block, r[0].end_block), ("b", T + 1_000, T + 3_900));
}

#[test]
fn row_json() {
    let r = rows_of(spot(placed("s1", T, 3_000, Outcome::Cut, Outcome::StandIn { for_item: "s1".into() })), &[engine(T, T + 3_000)], &[]);
    let v: Value = serde_json::from_str(&r[0].to_json()).unwrap();
    assert_eq!(v["log_date"], "2026-12-10");
    assert_eq!(v["start"], "2026-12-10T10:00:00Z");
    assert_eq!((v["played_as"].as_str(), v["for_item"].as_str(), v["ended"].as_str()), (Some("stand_in"), Some("s1"), Some("cut")));
    assert_eq!((v["on_air_ms"].as_u64(), v["aired"].as_bool()), (Some(30_000), Some(true)));
    let r = rows_of(spot(scheduled("s1", T, 3_000)), &[], &[]);
    let v: Value = serde_json::from_str(&r[0].to_json()).unwrap();
    assert_eq!((v["kind"].as_str(), v["title"].as_str()), (Some("spot"), Some("Title s1")));
    assert_eq!(v["faults"][0], "output down 30000 ms");
}

// --- the recorder -------------------------------------------------------------------------------

fn write_tone(path: &Path, body_ms: u32, freq_hz: f32) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let shape = Shape { lead_silence_ms: 0, body_ms, fade_out_ms: 100, tail_silence_ms: 0, freq_hz, level_dbfs: -12.0 };
    write_wav_i16(path, 48_000, 2, &tone(48_000, 2, shape)).unwrap();
    // Settled: the scanner takes files that have not changed for a while.
    let t = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    fs::File::options().write(true).open(path).unwrap().set_modified(t).unwrap();
}

/// A station whose log starts at block `l0`: ten items of two 8 s tones, back to back.
fn make_station(dir: &Path, l0: u64) {
    write_tone(&dir.join("audio/music/one.wav"), 8_000, 440.0);
    write_tone(&dir.join("audio/music/two.wav"), 8_000, 330.0);
    let mut ix = Index::open_rw(dir).unwrap();
    let report = scan_once(dir, &mut ix, Some((l0 - 30_000) * 10_000_000));
    assert!(report.rejected.is_empty() && report.errors.is_empty(), "{report:?}");
    drop(ix);
    let start = at_block(l0);
    let items = (0..10)
        .map(|i| {
            let mut it = item(&format!("i{i:03}"), l0, Kind::Song);
            it.audio = Some(if i % 2 == 0 { "music/one.wav" } else { "music/two.wav" }.into());
            it.timing = if i == 0 { Timing::Hard } else { Timing::None };
            it.time = start;
            it
        })
        .collect();
    publish(&dir.join("state"), &Log { station: "wtst".into(), date: start.date(), items }, 0).unwrap();
}

/// The main output played engine A from before the log to well after it.
fn write_events(path: &Path, from: u64, to: u64) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let lines = [
        format!(r#"{{"wall_ns":1,"kind":"source","block":{from},"source":"a","start":true}}"#),
        format!(r#"{{"wall_ns":2,"kind":"source_at","block":{},"source":"a"}}"#, (from + to) / 2),
        format!(r#"{{"wall_ns":3,"kind":"source_at","block":{to},"source":"a"}}"#),
    ];
    fs::write(path, lines.join("\n") + "\n").unwrap();
}

/// Every row line of the station's day files, sorted.
fn all_rows(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir.join("state/aired")).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_some_and(|x| x == "jsonl") {
            out.extend(fs::read_to_string(&p).unwrap().lines().map(str::to_owned));
        }
    }
    out.sort();
    out
}

fn open(dir: &Path, events: &Path, now: u64) -> Recorder {
    Recorder::open(dir, events.to_path_buf(), Settings::default(), now).unwrap()
}

/// Catch-up once a simulated second over `[from, to)`.
fn drive(rec: &mut Recorder, from: u64, to: u64) {
    for now in (from..to).step_by(100) {
        rec.catch_up(now).unwrap();
    }
}

struct Station {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
    events: PathBuf,
    l0: u64,
}

fn station() -> Station {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("wtst");
    // An hour ago, on a whole second.
    let l0 = (aired_station::aired::now_block() / 100 - 3_600) * 100;
    make_station(&dir, l0);
    let events = aired_ring::events_path(&tmp.path().join("run"), "wtst", "main").unwrap();
    write_events(&events, l0 - 1_000, l0 + 20_000);
    Station { _tmp: tmp, dir, events, l0 }
}

#[test]
fn recorder_resumes_from_cursor() {
    let s = station();
    let end = s.l0 + 12_000;
    // Without a stop.
    let mut rec = open(&s.dir, &s.events, s.l0);
    drive(&mut rec, s.l0, end);
    drop(rec);
    let whole = all_rows(&s.dir);
    let ids: Vec<String> =
        whole.iter().map(|l| serde_json::from_str::<Value>(l).unwrap()["item_id"].as_str().unwrap().to_owned()).collect();
    let mut want: Vec<String> = (0..10).map(|i| format!("i{i:03}")).collect();
    want.sort();
    let mut got = ids.clone();
    got.sort();
    assert_eq!(got, want, "{whole:#?}");
    for l in &whole {
        let v: Value = serde_json::from_str(l).unwrap();
        assert_eq!((v["ended"].as_str(), v["aired"].as_bool()), (Some("complete"), Some(true)), "{l}");
    }

    // Again with the recorder stopped for 60 simulated seconds part-way.
    fs::remove_dir_all(s.dir.join("state/aired")).unwrap();
    let mut rec = open(&s.dir, &s.events, s.l0);
    drive(&mut rec, s.l0, s.l0 + 3_000);
    let stopped_at = rec.cursor();
    drop(rec);
    let mut rec = open(&s.dir, &s.events, s.l0 + 9_000);
    assert_eq!(rec.cursor(), stopped_at, "the cursor is where it stopped");
    drive(&mut rec, s.l0 + 9_000, end);
    drop(rec);
    assert_eq!(all_rows(&s.dir), whole, "rows missing or twice after a stop");

    // A crash after the rows were appended, before the cursor was saved: nothing twice.
    let cursor = s.dir.join("state/aired/cursor.json");
    fs::write(&cursor, format!(r#"{{"block":{}}}"#, s.l0 + 2_000)).unwrap();
    let mut rec = open(&s.dir, &s.events, end);
    drive(&mut rec, end, end + 500);
    assert_eq!(all_rows(&s.dir), whole, "rows written twice after a crash");
}

#[test]
fn a_torn_line_does_not_spoil_the_next() {
    let s = station();
    let mut rec = open(&s.dir, &s.events, s.l0);
    drive(&mut rec, s.l0, s.l0 + 2_000);
    // A write cut short by a crash (no newline) in today's file.
    let day = fs::read_dir(s.dir.join("state/aired")).unwrap().map(|e| e.unwrap().path()).find(|p| p.extension().is_some_and(|x| x == "jsonl")).unwrap();
    let mut text = fs::read_to_string(&day).unwrap();
    text.push_str(r#"{"item_id":"to"#);
    fs::write(&day, text).unwrap();
    drive(&mut rec, s.l0 + 2_000, s.l0 + 12_000);
    let lines: Vec<String> = fs::read_to_string(&day).unwrap().lines().map(str::to_owned).collect();
    let good = lines.iter().filter(|l| serde_json::from_str::<Value>(l).is_ok()).count();
    assert_eq!((lines.len(), good), (11, 10), "{lines:#?}");
}

#[test]
fn the_first_run_starts_now_and_an_old_cursor_leaves_a_gap() {
    let s = station();
    // First run: from now, nothing of the past replayed.
    let mut rec = open(&s.dir, &s.events, s.l0 + 12_000);
    drive(&mut rec, s.l0 + 12_000, s.l0 + 13_000);
    assert!(all_rows(&s.dir).is_empty(), "{:?}", all_rows(&s.dir));
    drop(rec);
    // A cursor 50 hours old.
    let now = s.l0 + 12_000;
    let old = now - 50 * 360_000;
    fs::write(s.dir.join("state/aired/cursor.json"), format!(r#"{{"block":{old}}}"#)).unwrap();
    let rec = open(&s.dir, &s.events, now);
    assert_eq!(rec.cursor(), now - MAX_BACKFILL_BLOCKS);
    assert_eq!(rec.gap(), Some((old, now - MAX_BACKFILL_BLOCKS)));
    let gaps: Vec<Value> =
        all_rows(&s.dir).iter().map(|l| serde_json::from_str::<Value>(l).unwrap()).filter(|v| v["gap"] == true).collect();
    assert_eq!(gaps.len(), 1);
    assert_eq!((gaps[0]["from_block"].as_u64(), gaps[0]["reason"].as_str()), (Some(old), Some("no record kept")));
}
