//! The record of what aired: the pure rule (`rows`) on hand-built stretches, then the recorder
//! over a real station folder and a written events file.

use aired_library::{Index, scan_once};
use aired_log::{Item, Kind, Log, Segue, Timing, publish};
use aired_media::{Shape, tone, write_wav_i16};
use aired_render::{
    DropReason, Dropped, FRAMES_PER_BLOCK, Hold, HoldRecord, Outcome, Placed, Settings, Stretch, Timeline,
};
use aired_ring::{Source, SourceRun};
use aired_station::aired::{AiredRow, Ended, MAX_BACKFILL_BLOCKS, Played, PlayedAs, Recorder, rows};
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
    Stretch { from_frame: from * FRAMES_PER_BLOCK, to_frame: to * FRAMES_PER_BLOCK, timeline: Arc::new(tl), logs: vec![Arc::new(log)] }
}

fn run(from_block: u64, to_block: u64, source: Source) -> SourceRun {
    SourceRun { from_block, to_block, source }
}

fn engine(from: u64, to: u64) -> SourceRun {
    run(from, to, Source::EngineA)
}

/// What played: `runs`, nothing stopped, the record known from block 0.
fn played(runs: &[SourceRun]) -> Played<'_> {
    Played { runs, holds: &[], record_from: Some(0) }
}

/// The rows of one stretch for a window that holds it all.
fn rows_of(st: Stretch, runs: &[SourceRun], holds: &[HoldRecord]) -> Vec<AiredRow> {
    rows(&[st], &Played { runs, holds, record_from: Some(0) }, T - 10_000, T + 100_000)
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
fn fallback_600_ms_not_aired() {
    let runs = [engine(T, T + 1_000), run(T + 1_000, T + 1_060, Source::Fallback), engine(T + 1_060, T + 3_000)];
    let r = rows_of(spot(scheduled("s1", T, 3_000)), &runs, &[]);
    assert_eq!((r[0].on_air_ms, r[0].aired, r[0].ended), (29_400, false, Ended::NotAired));
    assert_eq!(r[0].faults, ["fallback 600 ms"]);
}

/// A 300 ms sweeper at T.
fn sweeper() -> Stretch {
    stretch(T, T + 30, vec![scheduled("w1", T, 30)], vec![], vec![item("w1", T, Kind::Sweeper)])
}

#[test]
fn a_short_item_needs_to_be_on_air() {
    // Nothing on air: not aired, whatever its length.
    let r = rows_of(sweeper(), &[], &[]);
    assert_eq!((r[0].on_air_ms, r[0].aired, r[0].ended), (0, false, Ended::NotAired));
    let r = rows_of(sweeper(), &[run(T, T + 30, Source::Fallback)], &[]);
    assert_eq!((r[0].aired, r[0].ended), (false, Ended::NotAired));
    // All of it from an engine.
    let r = rows_of(sweeper(), &[engine(T - 10, T + 40)], &[]);
    assert_eq!((r[0].on_air_ms, r[0].aired, r[0].ended), (300, true, Ended::Complete));
    // 40 ms missing is more than a tenth of it.
    let r = rows_of(sweeper(), &[engine(T, T + 26), run(T + 26, T + 30, Source::Fallback)], &[]);
    assert_eq!((r[0].on_air_ms, r[0].aired, r[0].ended), (260, false, Ended::NotAired));
    // 30 ms missing is not.
    let r = rows_of(sweeper(), &[engine(T, T + 27), run(T + 27, T + 30, Source::Fallback)], &[]);
    assert_eq!((r[0].on_air_ms, r[0].aired), (270, true));
}

#[test]
fn before_the_record_starts_is_no_record() {
    // The output's record begins at T + 100 (its files rotated past, or the runtime folder
    // was wiped): what came before is not known, not "output down".
    let st = spot(scheduled("s1", T, 3_000));
    let p = Played { runs: &[engine(T + 100, T + 3_000)], holds: &[], record_from: Some(T + 100) };
    let r = rows(&[st], &p, T, T + 100_000);
    assert_eq!((r[0].on_air_ms, r[0].aired), (29_000, false));
    assert_eq!(r[0].faults, ["no record 1000 ms"]);
    // No record at all.
    let p = Played { runs: &[], holds: &[], record_from: None };
    let r = rows(&[spot(scheduled("s1", T, 3_000))], &p, T, T + 100_000);
    assert_eq!(r[0].faults, ["no record 30000 ms"]);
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
    let r = rows(std::slice::from_ref(&st), &played(&[engine(T, T + 3_000)]), T + 2_000, T + 3_001);
    assert_eq!(r.len(), 2, "{r:?}");
    let d = r.iter().find(|r| r.item_id == "s2").unwrap();
    assert_eq!((d.ended, d.on_air_ms, d.aired, d.kind), (Ended::Dropped, 0, false, Some(Kind::Spot)));
    assert_eq!(d.faults, ["dropped: droppable"]);
    assert_eq!((d.start_block, d.end_block, d.start, d.end), (T + 3_000, T + 3_000, at_block(T + 3_000), at_block(T + 3_000)));
    assert_eq!(d.path.as_deref(), Some("music/s2.wav"));
    // Written once, when the stretch ends: not in a window before its end.
    assert!(rows(std::slice::from_ref(&st), &played(&[]), T + 2_000, T + 3_000).iter().all(|r| r.item_id != "s2"));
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
    let ids = |from, to| rows(std::slice::from_ref(&st), &played(&[]), from, to).into_iter().map(|r| r.item_id).collect::<Vec<_>>();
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

// --- a stretch planned again part-way (the engines at a UTC midnight) ----------------------------

/// A stretch whose plan runs to `plan_to` but which is on air only over blocks `[from, to)`.
fn piece(from: u64, to: u64, plan_from: u64, plan_to: u64, placed: Vec<Placed>) -> Stretch {
    let mut st = stretch(plan_from, plan_to, placed, vec![], vec![]);
    st.from_frame = from * FRAMES_PER_BLOCK;
    st.to_frame = to * FRAMES_PER_BLOCK;
    st
}

#[test]
fn a_stretch_planned_again_part_way_reports_only_what_it_played() {
    // At M the engines plan the stretch again and play fill from there: "x", 20 s long, was
    // on air for its first 10 s only. By the second plan "w" played before M: it did not.
    let m = T + 5_000;
    let a = piece(T, m, T, m + 1_000, vec![scheduled("a", T, 4_000), scheduled("x", m - 1_000, 2_000)]);
    let fill = placed("w+fill1", m - 300, 800, Outcome::Fill, Outcome::Fill);
    let b = piece(m, m + 500, T, m + 500, vec![scheduled("w", T, 4_700), fill]);
    let runs = [engine(T, m + 1_000)];
    let r = rows(&[a, b], &played(&runs), T, m + 1_000);
    let got: Vec<_> = r.iter().map(|r| (r.item_id.as_str(), r.start_block, r.end_block, r.ended, r.on_air_ms)).collect();
    let want = [
        ("a", T, T + 4_000, Ended::Complete, 40_000),
        ("x", m - 1_000, m, Ended::Cut, 10_000),
        ("w+fill1", m, m + 500, Ended::Complete, 5_000),
    ];
    assert_eq!(got, want, "{r:#?}");
    assert_eq!(r[1].end, at_block(m));
}

#[test]
fn an_item_that_plays_on_into_the_stretch_planned_again_gets_one_row() {
    // The second plan holds "x" at the same place (the same file frames go on playing) and
    // cuts it 5 s after M.
    let m = T + 5_000;
    let a = || piece(T, m, T, m + 1_000, vec![scheduled("x", m - 1_000, 2_000)]);
    let b = || piece(m, m + 500, T, m + 500, vec![placed("x", m - 1_000, 1_500, Outcome::Cut, Outcome::AsScheduled)]);
    let runs = [engine(T, m - 800), run(m - 800, m - 760, Source::Fallback), engine(m - 760, m + 1_000)];
    let r = rows(&[a(), b()], &played(&runs), T, m + 1_000);
    assert_eq!(r.len(), 1, "{r:#?}");
    assert_eq!((r[0].start_block, r[0].end_block, r[0].ended, r[0].on_air_ms), (m - 1_000, m + 500, Ended::Cut, 14_600));
    assert_eq!(r[0].faults, ["fallback 400 ms"]);
    assert_eq!(r[0].start, at_block(m - 1_000));
    // Written once, in the window it ends in.
    assert!(rows(&[a(), b()], &played(&runs), T, m + 500).is_empty());
    assert_eq!(rows(&[a(), b()], &played(&runs), m + 500, m + 501).len(), 1);
    // At another place in its file it is another play: the first ends at M.
    let mut moved = b();
    Arc::get_mut(&mut moved.timeline).unwrap().placed[0].start_frame -= 480;
    let r = rows(&[a(), moved], &played(&runs), T, m + 1_000);
    let got: Vec<_> = r.iter().map(|r| (r.start_block, r.end_block, r.ended)).collect();
    assert_eq!(got, [(m - 1_000, m, Ended::Cut), (m, m + 499, Ended::Cut)]);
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
    scan(dir, (l0 - 30_000) * 10_000_000);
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

/// Scans the station's audio, stamping the rows `at_ns`.
fn scan(dir: &Path, at_ns: u64) {
    let mut ix = Index::open_rw(dir).unwrap();
    let report = scan_once(dir, &mut ix, Some(at_ns));
    assert!(report.rejected.is_empty() && report.errors.is_empty(), "{report:?}");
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
    // An hour ago, on a whole second.
    station_at((aired_station::aired::now_block() / 100 - 3_600) * 100)
}

fn station_at(l0: u64) -> Station {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("wtst");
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

/// A cursor file that is there but is not a cursor (cut short by a crash of the disk, or
/// overwritten) is not a first start: the record goes on from the last row it wrote, so
/// nothing is left out and nothing is written twice.
#[test]
fn a_cursor_file_that_cannot_be_read_does_not_leave_a_hole() {
    let s = station();
    let end = s.l0 + 12_000;
    let mut rec = open(&s.dir, &s.events, s.l0);
    drive(&mut rec, s.l0, end);
    drop(rec);
    let whole = all_rows(&s.dir);
    assert_eq!(whole.len(), 10);

    for junk in ["", "{\"blo", "not json at all"] {
        fs::remove_dir_all(s.dir.join("state/aired")).unwrap();
        let mut rec = open(&s.dir, &s.events, s.l0);
        drive(&mut rec, s.l0, s.l0 + 3_000);
        drop(rec);
        let before = all_rows(&s.dir);
        assert!(!before.is_empty() && before.len() < whole.len());
        fs::write(s.dir.join("state/aired/cursor.json"), junk).unwrap();
        // Started again 60 s later: as a first start it would begin at "now" and leave the
        // items in between out with no gap line.
        let mut rec = open(&s.dir, &s.events, s.l0 + 9_000);
        assert!(rec.cursor() <= s.l0 + 3_000, "started at {} for {junk:?}", rec.cursor());
        drive(&mut rec, s.l0 + 9_000, end);
        drop(rec);
        assert_eq!(all_rows(&s.dir), whole, "rows missing or twice after an unreadable cursor ({junk:?})");
    }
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

/// The item ids of the rows, sorted, and whether each is complete and aired.
fn ids_complete(lines: &[String]) -> Vec<String> {
    let mut ids: Vec<String> = lines
        .iter()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|v| v["gap"] != true)
        .map(|v| {
            assert_eq!((v["ended"].as_str(), v["aired"].as_bool()), (Some("complete"), Some(true)), "{v}");
            v["item_id"].as_str().unwrap().to_owned()
        })
        .collect();
    ids.sort();
    ids
}

/// Moves the station's library index (and any WAL files) aside, or back: an index that
/// cannot be opened, then one that appears whole at once.
fn move_index(dir: &Path, aside: bool) {
    let hidden = dir.join("index-aside");
    fs::create_dir_all(&hidden).unwrap();
    let (from, to) = if aside { (dir.to_path_buf(), hidden) } else { (hidden, dir.to_path_buf()) };
    for e in fs::read_dir(&from).unwrap() {
        let name = e.unwrap().file_name();
        if name.to_string_lossy().starts_with(aired_library::INDEX_FILE) {
            fs::rename(from.join(&name), to.join(&name)).unwrap();
        }
    }
}

fn ten() -> Vec<String> {
    (0..10).map(|i| format!("i{i:03}")).collect()
}

#[test]
fn no_index_holds_the_cursor() {
    let s = station();
    move_index(&s.dir, true);
    let mut rec = open(&s.dir, &s.events, s.l0);
    // (At the start the window is still empty: nothing to hold.)
    for now in (s.l0 + 1_000..s.l0 + 12_000).step_by(1_000) {
        let e = rec.catch_up(now).unwrap_err();
        assert!(e.to_string().contains("index"), "{e}");
    }
    assert_eq!(rec.cursor(), s.l0, "a window it could not plan is never passed over");
    assert!(all_rows(&s.dir).is_empty());
    // The index appears: the held hours are written.
    move_index(&s.dir, false);
    rec.catch_up(s.l0 + 12_000).unwrap();
    assert_eq!(ids_complete(&all_rows(&s.dir)), ten());
}

/// The gap lines of the record, as (from_block, to_block), in file order.
fn gap_lines(s: &Station) -> Vec<(u64, u64)> {
    all_rows(&s.dir)
        .iter()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|v| v["gap"] == true)
        .map(|v| (v["from_block"].as_u64().unwrap(), v["to_block"].as_u64().unwrap()))
        .collect()
}

#[test]
fn a_gap_line_is_written_once() {
    let s = station();
    let now = s.l0 + 12_000;
    let old = now - 50 * 360_000;
    let cursor = s.dir.join("state/aired/cursor.json");
    fs::create_dir_all(cursor.parent().unwrap()).unwrap();
    fs::write(&cursor, format!(r#"{{"block":{old}}}"#)).unwrap();
    let first = open(&s.dir, &s.events, now).gap().unwrap();
    assert_eq!(first, (old, now - MAX_BACKFILL_BLOCKS));
    // A crash after the gap line was written, before the cursor moved past it (the cursor
    // still declares it); started again three days later.
    fs::write(&cursor, format!(r#"{{"block":{old},"gap_to":{}}}"#, first.1)).unwrap();
    let later = now + 3 * 8_640_000;
    let rec = open(&s.dir, &s.events, later);
    assert_eq!(rec.cursor(), later - MAX_BACKFILL_BLOCKS);
    let gaps = gap_lines(&s);
    assert_eq!(gaps, [first, (first.1, later - MAX_BACKFILL_BLOCKS)], "the first line once, then the new hole after it");
    // A crash after the cursor declared a gap, before its line was written: written then.
    fs::write(&cursor, format!(r#"{{"block":{},"gap_to":{}}}"#, later - MAX_BACKFILL_BLOCKS, later - MAX_BACKFILL_BLOCKS + 500)).unwrap();
    let rec = open(&s.dir, &s.events, later);
    assert_eq!(rec.cursor(), later - MAX_BACKFILL_BLOCKS + 500);
    assert_eq!(gap_lines(&s).len(), 3);
}

// --- holding the cursor while the station's files cannot be read ---------------------------------

/// Puts a folder where the file at `path` was (moved aside): reading it fails, on every system.
fn block_file(path: &Path) {
    if path.exists() {
        fs::rename(path, path.with_extension("aside")).unwrap();
    }
    fs::create_dir_all(path).unwrap();
}

fn unblock_file(path: &Path) {
    fs::remove_dir(path).unwrap();
    let aside = path.with_extension("aside");
    if aside.exists() {
        fs::rename(aside, path).unwrap();
    }
}

/// A recorder opened while `path` cannot be read holds its cursor and writes nothing; once it
/// can be read the held window is written, every item once.
fn holds_while_unreadable(s: &Station, path: &Path, what: &str) {
    block_file(path);
    let mut rec = open(&s.dir, &s.events, s.l0);
    // (At the start the window is still empty: nothing to hold.)
    for now in (s.l0 + 1_000..s.l0 + 12_000).step_by(1_000) {
        let e = rec.catch_up(now).unwrap_err();
        assert!(e.to_string().contains(what), "{e}");
    }
    assert_eq!(rec.cursor(), s.l0);
    assert!(all_rows(&s.dir).is_empty(), "{:?}", all_rows(&s.dir));
    unblock_file(path);
    rec.catch_up(s.l0 + 12_000).unwrap();
    assert_eq!(ids_complete(&all_rows(&s.dir)), ten());
}

#[test]
fn an_unreadable_log_list_holds_the_cursor() {
    let s = station();
    holds_while_unreadable(&s, &s.dir.join("state").join(aired_log::LOGS_LIST), "published logs");
}

#[test]
fn an_unreadable_skip_list_holds_the_cursor() {
    let s = station();
    fs::write(s.dir.join("state").join(aired_render::SKIPS_FILE), "").unwrap();
    holds_while_unreadable(&s, &s.dir.join("state").join(aired_render::SKIPS_FILE), "skip list");
}

#[test]
fn an_unreadable_commands_file_holds_the_cursor() {
    let s = station();
    holds_while_unreadable(&s, &s.dir.join("state").join(aired_render::COMMANDS_FILE), "command");
}

/// Publishes version 2 of the station's log, in force from the start, with other titles.
fn publish_v2(s: &Station) -> PathBuf {
    let start = at_block(s.l0);
    let items = (0..10)
        .map(|i| {
            let mut it = item(&format!("i{i:03}"), s.l0, Kind::Song);
            it.audio = Some(if i % 2 == 0 { "music/one.wav" } else { "music/two.wav" }.into());
            it.timing = if i == 0 { Timing::Hard } else { Timing::None };
            it.title = Some(format!("New {i}"));
            it
        })
        .collect();
    let p = publish(&s.dir.join("state"), &Log { station: "wtst".into(), date: start.date(), items }, 0).unwrap();
    assert_eq!(p.version, 2);
    aired_log::version_path(&s.dir.join("state"), p.date, p.version)
}

fn titles(s: &Station) -> Vec<String> {
    let mut t: Vec<String> =
        all_rows(&s.dir).iter().map(|l| serde_json::from_str::<Value>(l).unwrap()["title"].as_str().unwrap().to_owned()).collect();
    t.sort();
    t
}

/// An item whose file is not in the library (and no fill to stand in) is written as dropped,
/// and handed out once for the `file-missing` alarm, with its title.
#[test]
fn a_dropped_missing_file_is_handed_out_once() {
    let s = station();
    let start = at_block(s.l0);
    let items = (0..10)
        .map(|i| {
            let mut it = item(&format!("i{i:03}"), s.l0, Kind::Song);
            it.audio = Some(match i {
                3 => "music/gone.wav".to_owned(),
                _ if i % 2 == 0 => "music/one.wav".to_owned(),
                _ => "music/two.wav".to_owned(),
            });
            it.timing = if i == 0 { Timing::Hard } else { Timing::None };
            it.title = Some(format!("Song {i}"));
            it
        })
        .collect();
    publish(&s.dir.join("state"), &Log { station: "wtst".into(), date: start.date(), items }, 0).unwrap();
    let mut rec = open(&s.dir, &s.events, s.l0);
    drive(&mut rec, s.l0, s.l0 + 12_000);
    assert_eq!(rec.take_missing(), [("i003".to_owned(), Some("Song 3".to_owned()))], "{:#?}", all_rows(&s.dir));
    drive(&mut rec, s.l0 + 12_000, s.l0 + 13_000);
    assert!(rec.take_missing().is_empty());
}

#[test]
fn a_log_version_that_cannot_be_read_holds_the_cursor() {
    let s = station();
    let v2 = publish_v2(&s);
    holds_while_unreadable(&s, &v2, "cannot be read");
    assert!(titles(&s).iter().all(|t| t.starts_with("New")), "{:?}", titles(&s));
}

#[test]
fn a_corrupt_log_version_is_passed_over_as_the_engines_do() {
    let s = station();
    let v2 = publish_v2(&s);
    fs::write(&v2, "{ not a log").unwrap();
    let mut rec = open(&s.dir, &s.events, s.l0);
    drive(&mut rec, s.l0, s.l0 + 12_000);
    assert_eq!(ids_complete(&all_rows(&s.dir)), ten());
    assert!(titles(&s).iter().all(|t| t.starts_with("Title")), "version 1's items: {:?}", titles(&s));
}

/// A listed version whose file was removed from outside is passed over by the engines (they
/// play the version before it): the record follows it the same way, with no hold.
#[test]
fn a_log_version_whose_file_is_gone_is_passed_over_as_the_engines_do() {
    let s = station();
    let v2 = publish_v2(&s);
    fs::remove_file(&v2).unwrap();
    let mut rec = open(&s.dir, &s.events, s.l0);
    for now in (s.l0 + 1_000..=s.l0 + 12_000).step_by(1_000) {
        rec.catch_up(now).unwrap();
    }
    assert_eq!(ids_complete(&all_rows(&s.dir)), ten());
    assert!(titles(&s).iter().all(|t| t.starts_with("Title")), "version 1's items: {:?}", titles(&s));
}

/// A station whose log ends 30 s before a UTC midnight, with the log of the date three days on
/// already published (the dates read for a frame run to two days after its own, so that log
/// is read from that midnight on; its one item is a day and some hours later). Returns the
/// station, the midnight and that log's version file.
fn station_over_midnight_with_a_later_log() -> (Station, u64, PathBuf) {
    let today = aired_station::aired::now_block() / 8_640_000 * 8_640_000;
    let midnight = today - 8_640_000;
    let s = station_at(midnight - 3_000);
    let d2 = at_block(midnight).date().next_day().unwrap().next_day().unwrap();
    let mut far = item("x001", midnight + 8_640_000 + 2_160_000, Kind::Song);
    far.audio = Some("music/one.wav".into());
    far.timing = Timing::Hard;
    let p = publish(&s.dir.join("state"), &Log { station: "wtst".into(), date: d2, items: vec![far] }, 0).unwrap();
    let path = aired_log::version_path(&s.dir.join("state"), p.date, p.version);
    (s, midnight, path)
}

/// A catch-up over that midnight in one window meets a stretch built before it and one built
/// after it (from more logs, starting at the same place): each item is written once.
#[test]
fn a_catch_up_over_a_midnight_writes_each_item_once() {
    let (s, _, _) = station_over_midnight_with_a_later_log();
    let mut rec = open(&s.dir, &s.events, s.l0);
    rec.catch_up(s.l0 + 12_000).unwrap();
    assert_eq!(ids_complete(&all_rows(&s.dir)), ten());
}

/// A version of a date three days on is read from the next UTC midnight (the dates read change
/// there), though it was in force long before the window: unreadable, it holds the cursor
/// from that midnight.
#[test]
fn a_version_read_from_a_midnight_inside_the_window_is_checked() {
    let (s, midnight, path) = station_over_midnight_with_a_later_log();
    block_file(&path);
    let mut rec = open(&s.dir, &s.events, s.l0);
    rec.catch_up(s.l0 + 1_000).unwrap();
    let e = rec.catch_up(s.l0 + 6_000).unwrap_err();
    assert!(e.to_string().contains("cannot be read"), "{e}");
    assert!(rec.cursor() <= midnight, "{}", rec.cursor() as i64 - midnight as i64);
    unblock_file(&path);
    rec.catch_up(s.l0 + 12_000).unwrap();
    assert_eq!(ids_complete(&all_rows(&s.dir)), ten());
}

#[test]
fn events_are_read_through_a_hold_and_a_rotation() {
    let s = station();
    // The output's record starts in a file that will be rotated during the hold.
    write_events(&s.events, s.l0 - 1_000, s.l0 + 4_000);
    move_index(&s.dir, true);
    let mut rec = open(&s.dir, &s.events, s.l0);
    assert!(rec.catch_up(s.l0 + 1_000).is_err());
    // More of the run, then a rotation, then a new file longer than the old one was.
    let mut tail = fs::read_to_string(&s.events).unwrap();
    // A second of fallback the recorder learns of only from this file.
    tail.push_str(&(src(s.l0 + 4_100, "fallback", "") + "\n"));
    tail.push_str(&(src(s.l0 + 4_200, "a", "") + "\n"));
    tail.push_str(&format!("{{\"wall_ns\":4,\"kind\":\"source_at\",\"block\":{},\"source\":\"a\"}}\n", s.l0 + 6_000));
    fs::write(&s.events, &tail).unwrap();
    let mut old = s.events.clone().into_os_string();
    old.push(".1");
    fs::rename(&s.events, &old).unwrap();
    let mut fresh = String::new();
    fresh.push_str(&format!("{{\"wall_ns\":5,\"kind\":\"source\",\"block\":{},\"source\":\"a\",\"start\":true}}\n", s.l0 + 6_001));
    for k in 0..40 {
        fresh.push_str(&format!("{{\"wall_ns\":6,\"kind\":\"xruns\",\"count\":{k}}}\n"));
    }
    fresh.push_str(&format!("{{\"wall_ns\":7,\"kind\":\"source_at\",\"block\":{},\"source\":\"a\"}}\n", s.l0 + 20_000));
    fs::write(&s.events, fresh).unwrap();
    assert!(rec.catch_up(s.l0 + 3_000).is_err());
    // Rotated again: the first file is gone; only what was read during the hold has it.
    fs::rename(&s.events, &old).unwrap();
    fs::write(&s.events, format!("{{\"wall_ns\":8,\"kind\":\"source_at\",\"block\":{},\"source\":\"a\"}}\n", s.l0 + 21_000)).unwrap();
    assert!(rec.catch_up(s.l0 + 4_000).is_err());
    move_index(&s.dir, false);
    rec.catch_up(s.l0 + 12_000).unwrap();
    // The fallback, from the first file, is in the record; every item is there once.
    let rows: Vec<Value> = all_rows(&s.dir).iter().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(rows.len(), 10);
    let faults: Vec<String> = rows.iter().flat_map(|r| r["faults"].as_array().unwrap().iter().map(|f| f.as_str().unwrap().to_owned())).collect();
    assert_eq!(faults, ["fallback 1000 ms"], "{rows:?}");
}

#[test]
fn an_item_over_midnight_goes_in_its_log_dates_file() {
    // The log of the day before yesterday ends 30 s before midnight UTC... its items run on
    // past it.
    let today = aired_station::aired::now_block() / 8_640_000 * 8_640_000;
    let midnight = today - 8_640_000;
    let s = station_at(midnight - 3_000);
    let log_date = at_block(midnight - 3_000).date();
    let mut rec = open(&s.dir, &s.events, s.l0);
    drive(&mut rec, s.l0, s.l0 + 12_000);
    let dir = s.dir.join("state/aired");
    let file = |d: Date| dir.join(format!("{:04}-{:02}-{:02}.jsonl", d.year(), u8::from(d.month()), d.day()));
    let lines: Vec<String> = fs::read_to_string(file(log_date)).unwrap().lines().map(str::to_owned).collect();
    assert_eq!(ids_complete(&lines), ten());
    let crossing = lines
        .iter()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|v| v["start_block"].as_u64().unwrap() < midnight && v["end_block"].as_u64().unwrap() > midnight)
        .count();
    assert_eq!(crossing, 1, "one item spans midnight");
    assert!(!file(log_date.next_day().unwrap()).exists(), "nothing goes in the next day's file");
}

// --- over a UTC midnight: the stretch on air plays to its end ------------------------------------

/// A station with 20 s tones `names` and a 5 s fill file, scanned, and no log yet. The main
/// output played engine A from a minute before `midnight` (yesterday's) to a minute after.
fn midnight_station(names: &[&str]) -> (Station, u64) {
    let midnight = aired_station::aired::now_block() / 8_640_000 * 8_640_000 - 8_640_000;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("wtst");
    for (i, name) in names.iter().enumerate() {
        write_tone(&dir.join(format!("audio/music/{name}.wav")), 19_900, 300.0 + 50.0 * i as f32);
    }
    write_tone(&dir.join("audio/fill/f.wav"), 4_900, 700.0);
    scan(&dir, (midnight - 60_000) * 10_000_000);
    let events = aired_ring::events_path(&tmp.path().join("run"), "wtst", "main").unwrap();
    write_events(&events, midnight - 6_000, midnight + 6_000);
    (Station { _tmp: tmp, dir, events, l0: midnight - 6_000 }, midnight)
}

fn publish_log(s: &Station, date: Date, items: Vec<Item>) {
    publish(&s.dir.join("state"), &Log { station: "wtst".into(), date, items }, 0).unwrap();
}

fn hard(id: &str, block: u64) -> Item {
    let mut it = item(id, block, Kind::Song);
    it.timing = Timing::Hard;
    it
}

/// The record's rows that sounded, as (log date, item id, start block, end block, ended,
/// on-air ms), in the order they ended.
fn sounded(s: &Station) -> Vec<(String, String, u64, u64, String, u64)> {
    let mut out: Vec<_> = all_rows(&s.dir)
        .iter()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|v| v["gap"] != true && v["end_block"].as_u64() > v["start_block"].as_u64())
        .map(|v| {
            let text = |k: &str| v[k].as_str().unwrap().to_owned();
            let n = |k: &str| v[k].as_u64().unwrap();
            (text("log_date"), text("item_id"), n("start_block"), n("end_block"), text("ended"), n("on_air_ms"))
        })
        .collect();
    out.sort_by_key(|r| (r.3, r.2));
    out
}

/// The record against the engines' own renderer, block by block over `[from, to)`: every
/// block of a row's range has that item sounding in it, every item sounding in a block has a
/// row over that block, no row is there twice, and (the output having played an engine
/// throughout) each row was on air for its whole range.
fn assert_record_is_what_the_engines_played(s: &Station, from: u64, to: u64) {
    let rows = sounded(s);
    let mut renderer = aired_render::Renderer::new(&s.dir, Settings::default()).unwrap();
    for k in from..to {
        let on_air: Vec<(String, String)> = renderer.sounding(k).into_iter().map(|(d, id)| (d.to_string(), id)).collect();
        let claimed: Vec<(String, String)> =
            rows.iter().filter(|r| r.2 <= k && k < r.3).map(|r| (r.0.clone(), r.1.clone())).collect();
        for c in &claimed {
            assert!(on_air.contains(c), "block {} (midnight{:+}): the record names {c:?}, the engines played {on_air:?}", k, k as i64 - (from + 6_000) as i64);
        }
        for o in &on_air {
            assert_eq!(claimed.iter().filter(|c| *c == o).count(), 1, "block {k}: {o:?} sounded; rows {claimed:?}");
        }
    }
    for r in &rows {
        assert_eq!(r.5, (r.3 - r.2) * 10, "{r:?}");
    }
}

/// The record kept second by second, and again caught up in one go and from a start after the
/// midnight: the same rows each time.
fn record_each_way(s: &Station, midnight: u64) -> Vec<String> {
    let end = midnight + 5_000;
    let mut rec = open(&s.dir, &s.events, s.l0);
    drive(&mut rec, s.l0, end);
    drop(rec);
    let stepped = all_rows(&s.dir);
    fs::remove_dir_all(s.dir.join("state/aired")).unwrap();
    let mut rec = open(&s.dir, &s.events, s.l0);
    rec.catch_up(end).unwrap();
    drop(rec);
    assert_eq!(all_rows(&s.dir), stepped, "caught up in one go");
    // Stopped two seconds before the midnight, started again two seconds after it.
    fs::remove_dir_all(s.dir.join("state/aired")).unwrap();
    let mut rec = open(&s.dir, &s.events, s.l0);
    drive(&mut rec, s.l0, midnight - 200);
    drop(rec);
    let mut rec = open(&s.dir, &s.events, midnight + 200);
    drive(&mut rec, midnight + 200, end);
    assert_eq!(all_rows(&s.dir), stepped, "stopped over the midnight");
    stepped
}

/// The log of two days on has a hard item 5 s after the midnight. The engines read that log
/// from the stretch's first frame (every log that can hold an item of the frame's UTC day or
/// the next is read), so the stretch is landed on h from the start: x2 (droppable) is
/// dropped, fill follows x3, and h starts exactly at its time (aired-render's tests pin
/// this). The record says the same, whichever side of the midnight it was written from.
#[test]
fn a_further_dates_hard_item_after_a_midnight_is_recorded_as_the_engines_played_it() {
    let (s, midnight) = midnight_station(&["x1", "x2", "x3", "h"]);
    let day = at_block(midnight - 1).date();
    let mut x2 = item("x2", midnight - 3_000, Kind::Song);
    x2.droppable = true;
    publish_log(&s, day, vec![hard("x1", midnight - 5_000), x2, item("x3", midnight - 1_000, Kind::Song)]);
    publish_log(&s, day.next_day().unwrap().next_day().unwrap(), vec![hard("h", midnight + 500)]);
    record_each_way(&s, midnight);
    assert_record_is_what_the_engines_played(&s, s.l0, midnight + 4_000);
    let rows = sounded(&s);
    let ids: Vec<&str> = rows.iter().map(|r| r.1.as_str()).collect();
    assert_eq!(ids[..2], ["x1", "x3"], "{rows:#?}");
    assert_eq!(ids[ids.len() - 1], "h");
    assert!(ids.len() > 3 && ids[2..ids.len() - 1].iter().all(|id| id.contains("+fill")), "{rows:#?}");
    // x3 plays whole, before the midnight; h starts at its own time, not part-way.
    let x3 = &rows[1];
    assert_eq!((x3.4.as_str(), x3.3 < midnight), ("complete", true), "{x3:?}");
    let h = &rows[ids.len() - 1];
    assert_eq!(h.2, midnight + 500, "{h:?}");
}

/// An item of the date that stops being read at the midnight, on air over it: the engines
/// play it to its end (aired-render's tests pin this). One row, whole.
#[test]
fn an_item_of_the_date_no_longer_read_after_a_midnight_is_recorded_whole() {
    let (s, midnight) = midnight_station(&["y"]);
    let day = at_block(midnight - 1).date();
    publish_log(&s, day.previous_day().unwrap(), vec![hard("y", midnight - 1_000)]);
    record_each_way(&s, midnight);
    assert_record_is_what_the_engines_played(&s, s.l0, midnight + 4_000);
    let rows = sounded(&s);
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert_eq!((rows[0].1.as_str(), rows[0].2, rows[0].3, rows[0].4.as_str(), rows[0].5), ("y", midnight - 1_000, midnight + 1_000, "complete", 20_000));
}

/// The usual midnight: the same stretch either side of it. The item on air over it has one
/// row, whole, whichever side the recorder was started on.
#[test]
fn an_item_on_air_over_a_midnight_the_engines_play_through_has_one_whole_row() {
    let (s, midnight) = midnight_station(&["x1", "x2", "x3"]);
    let day = at_block(midnight - 1).date();
    publish_log(&s, day, vec![hard("x1", midnight - 5_000), item("x2", midnight - 3_000, Kind::Song), item("x3", midnight - 1_000, Kind::Song)]);
    record_each_way(&s, midnight);
    assert_record_is_what_the_engines_played(&s, s.l0, midnight + 4_000);
    let rows = sounded(&s);
    // (Each starts a few frames early, under the end of the one before.)
    let got: Vec<_> = rows.iter().map(|r| (r.1.as_str(), r.2, r.3, r.4.as_str())).collect();
    let want = [
        ("x1", midnight - 5_000, midnight - 3_000, "complete"),
        ("x2", midnight - 3_001, midnight - 1_000, "complete"),
        ("x3", midnight - 1_001, midnight + 1_000, "complete"),
    ];
    assert_eq!(got, want);
}

/// `log-runs-out`'s rule: the block from which nothing is scheduled any more, when that is
/// near; nothing when the schedule goes on (the next day's log is in), when the end is far
/// off, or when nothing is scheduled now (that is `no-log`).
#[test]
fn the_end_of_the_log_is_found_only_when_it_is_near_and_nothing_follows() {
    use aired_station::status::runs_out_at;
    let (s, midnight) = midnight_station(&["x1", "x2", "y1"]);
    let day = at_block(midnight - 1).date();
    let (t1, t2) = (midnight - 4_000, midnight - 2_000);
    publish_log(&s, day, vec![hard("x1", t1), item("x2", t2, Kind::Song)]);
    let mut p = aired_render::Planner::open(&s.dir, aired_render::Settings::default()).unwrap();
    // x2 (20 s) ends at midnight: the last thing scheduled.
    let end = runs_out_at(&mut p, t1 + 100, 180_000).expect("the log's end is not found");
    assert!((midnight - 5..=midnight + 5).contains(&end), "{end} vs {midnight}");
    // Too far off to say yet.
    assert_eq!(runs_out_at(&mut p, t1 + 100, 1_000), None);
    // Nothing scheduled now: not this alarm's business.
    assert_eq!(runs_out_at(&mut p, t1 - 5_000, 180_000), None);
    assert_eq!(runs_out_at(&mut p, midnight + 5_000, 180_000), None);
    // The next day's log is handed in: the schedule goes on past the horizon.
    let next = Log { station: "wtst".into(), date: day.next_day().unwrap(), items: vec![hard("y1", midnight)] };
    publish(&s.dir.join("state"), &next, t1 + 200).unwrap();
    p.refresh();
    assert_eq!(runs_out_at(&mut p, t1 + 300, 1_500), None);
    // ...and that log ends in its turn (y1, 20 s).
    let end = runs_out_at(&mut p, t1 + 300, 180_000).expect("the next log's end is not found");
    assert!((midnight + 1_995..=midnight + 2_005).contains(&end), "{end}");
}

/// A version handed in while an item is on air, which changes only what comes later (x3 is
/// replaced by h): the engines play the new version from its first block with nothing to hear
/// (aired-render's tests pin this). The item on air over the hand-in has one row, whole,
/// whichever side of it the recorder was started on, and the record names h, not x3.
#[test]
fn an_item_on_air_while_a_version_takes_over_has_one_whole_row() {
    let (s, midnight) = midnight_station(&["x1", "x2", "x3", "h"]);
    let day = at_block(midnight - 1).date();
    let (t1, t2, t3) = (midnight - 9_000, midnight - 7_000, midnight - 5_000);
    publish_log(&s, day, vec![hard("x1", t1), item("x2", t2, Kind::Song), item("x3", t3, Kind::Song)]);
    let change = t2 + 1_000;
    let v2 = Log { station: "wtst".into(), date: day, items: vec![hard("x1", t1), item("x2", t2, Kind::Song), item("h", t3, Kind::Song)] };
    publish(&s.dir.join("state"), &v2, change).unwrap();
    let s = Station { l0: t1 - 1_000, ..s };
    write_events(&s.events, s.l0 - 1_000, midnight + 6_000);
    record_each_way(&s, change);
    assert_record_is_what_the_engines_played(&s, s.l0, change + 4_500);
    let rows = sounded(&s);
    let got: Vec<_> = rows.iter().map(|r| (r.1.as_str(), r.2, r.3, r.4.as_str())).collect();
    assert_eq!(got, [("x1", t1, t2, "complete"), ("x2", t2 - 1, t3, "complete"), ("h", t3 - 1, t3 + 2_000, "complete")]);
}

/// `log-edit-waits`: a version handed in that is not on air from its first block, and that
/// changes something before the moment it takes over, is said (with that moment). A version
/// that is on air at once, or whose changes all lie after its takeover, is not.
#[test]
fn an_edit_that_waits_is_said_and_one_that_does_not_is_not() {
    use aired_station::alarms::Alarms;
    use aired_station::status::{edit_waits, edit_waits_alarm};
    // x1 (hard), x2, x3: 20 s each; the hand-in is 10 s into x2.
    let station = |edit: &dyn Fn(&mut Vec<Item>, u64, u64, u64) -> Option<Log>| {
        let (s, midnight) = midnight_station(&["x1", "x2", "x3", "h"]);
        let day = at_block(midnight - 1).date();
        let (t1, t2, t3) = (midnight - 9_000, midnight - 7_000, midnight - 5_000);
        let mut items = vec![hard("x1", t1), item("x2", t2, Kind::Song), item("x3", t3, Kind::Song)];
        publish_log(&s, day, items.clone());
        let change = t2 + 1_000;
        let other = edit(&mut items, t1, t2, t3);
        let v2 = other.unwrap_or(Log { station: "wtst".into(), date: day, items });
        publish(&s.dir.join("state"), &v2, change).unwrap();
        let mut p = aired_render::Planner::open(&s.dir, aired_render::Settings::default()).unwrap();
        let said = edit_waits(&mut p, change);
        assert_eq!(edit_waits(&mut p, change + 1), None, "a block that is no version's first");
        (said, t3, midnight)
    };
    // The item on air is changed, and so is the next: the run on air plays on as it was to
    // its end (x3's, 20 s after t3), and the change to x3 is not heard.
    let (said, t3, _) = station(&|items, _, _, t3| {
        items[1].audio = Some("music/h.wav".into());
        items[2] = item("h", t3, Kind::Song);
        None
    });
    let (until, text) = said.expect("an edit that waits was not said");
    assert!((t3 + 1_900..=t3 + 2_100).contains(&until), "takes over at {until}, x3 ends at {}", t3 + 2_000);
    let (c, t) = (at_block(t3 - 1_000), at_block(until));
    assert!(text.contains(&format!("handed in at {:02}:{:02}:{:02}", c.hour(), c.minute(), c.second())), "{text}");
    assert!(text.contains(&format!("takes over at {:02}:{:02}:{:02}", t.hour(), t.minute(), t.second())), "{text}");
    // The same, with a fixed-time item added 5 s into x3: the new log takes over there.
    let (said, t3, _) = station(&|items, _, _, t3| {
        items[1].audio = Some("music/h.wav".into());
        items.push(hard("h", t3 + 500));
        None
    });
    assert_eq!(said.map(|s| s.0), Some(t3 + 500));
    // Only what is still to come is changed: on air at once, nothing to say.
    let (said, ..) = station(&|items, _, _, t3| {
        items[2] = item("h", t3, Kind::Song);
        None
    });
    assert_eq!(said, None);
    // The next day's log, handed in while this one is on air and nothing else waits: it
    // changes nothing before its own first item, so nothing waits.
    let (said, ..) = station(&|items, _, _, t3| {
        let date = items[0].time.date().next_day().unwrap();
        Some(Log { station: "wtst".into(), date, items: vec![hard("h", t3 + 2_500)] })
    });
    assert_eq!(said, None);

    // An edit that waits is still waiting when something else is handed in after it that
    // adds nothing of its own: the next day's log, or a second edit further down. The answer
    // at the later hand-in still says so (it is what the alarm goes by).
    for later in ["the next day's log", "a second edit, after the takeover", "the edit taken back"] {
        let (s, midnight) = midnight_station(&["x1", "x2", "x3", "h", "y1", "y2"]);
        let day = at_block(midnight - 1).date();
        let (t1, t2, t3) = (midnight - 9_000, midnight - 7_000, midnight - 5_000);
        let v1 = vec![hard("x1", t1), item("x2", t2, Kind::Song), item("x3", t3, Kind::Song), hard("y1", midnight - 2_000)];
        publish_log(&s, day, v1.clone());
        let mut v2 = v1.clone();
        v2[1].audio = Some("music/h.wav".into());
        v2[2] = item("h", t3, Kind::Song);
        let (c2, c3) = (t2 + 500, t2 + 1_000);
        let state = s.dir.join("state");
        publish(&state, &Log { station: "wtst".into(), date: day, items: v2.clone() }, c2).unwrap();
        let third = match later {
            "the next day's log" => Log { station: "wtst".into(), date: day.next_day().unwrap(), items: vec![hard("h", midnight + 3_000)] },
            "the edit taken back" => Log { station: "wtst".into(), date: day, items: v1.clone() },
            _ => {
                let mut v3 = v2.clone();
                v3[3] = hard("y2", midnight - 2_000);
                Log { station: "wtst".into(), date: day, items: v3 }
            }
        };
        publish(&state, &third, c3).unwrap();
        let mut p = aired_render::Planner::open(&s.dir, aired_render::Settings::default()).unwrap();
        let first = edit_waits(&mut p, c2).map(|w| w.0);
        assert!(first.is_some(), "{later}: the first edit does not wait");
        let then = edit_waits(&mut p, c3).map(|w| w.0);
        if later == "the edit taken back" {
            // What is in force is what is on air again: nothing waits any more.
            assert_eq!(then, None, "{later}");
        } else {
            assert_eq!(then, first, "{later}: the first edit still waits, and the later hand-in must say so");
        }
    }

    // The alarm: held from the hand-in until the takeover, then cleared. A later hand-in is
    // judged against what is on air (above), so it clears the alarm early only when nothing
    // in force waits any more.
    let dir = tempfile::tempdir().unwrap();
    let mut alarms = Alarms::open(dir.path(), Some("wtst"));
    let mut waiting = None;
    edit_waits_alarm(&mut waiting, None, 100, &mut alarms);
    assert!(!alarms.is_active("log-edit-waits"));
    edit_waits_alarm(&mut waiting, Some(Some((500, "waits".into()))), 100, &mut alarms);
    assert!(alarms.is_active("log-edit-waits"));
    // A later hand-in while the first still waits: its answer is the same wait.
    edit_waits_alarm(&mut waiting, Some(Some((500, "waits".into()))), 200, &mut alarms);
    edit_waits_alarm(&mut waiting, None, 499, &mut alarms);
    assert!(alarms.is_active("log-edit-waits"));
    edit_waits_alarm(&mut waiting, None, 500, &mut alarms);
    assert!(!alarms.is_active("log-edit-waits"), "not cleared at the takeover");
    edit_waits_alarm(&mut waiting, Some(Some((900, "waits".into()))), 600, &mut alarms);
    assert!(alarms.is_active("log-edit-waits"));
    edit_waits_alarm(&mut waiting, Some(None), 610, &mut alarms);
    assert!(!alarms.is_active("log-edit-waits"), "not cleared when what is in force is on air again");
}

/// A version handed in while an item is on air whose hard item cannot be planned for as if
/// it had been there (that would drop x2, which is playing): the stretch plays on and is cut
/// at the hard item, which starts on time. The record says so: x2 whole, x3 cut at h, h from
/// its time, whichever side of the hand-in the recorder was started on.
#[test]
fn a_hard_item_handed_in_during_a_stretch_cuts_it_in_the_record_too() {
    let (s, midnight) = midnight_station(&["x1", "x2", "x3", "h"]);
    let day = at_block(midnight - 1).date();
    let (t1, t2, t3) = (midnight - 9_000, midnight - 7_000, midnight - 5_000);
    let mut x2 = item("x2", t2, Kind::Song);
    x2.droppable = true;
    publish_log(&s, day, vec![hard("x1", t1), x2, item("x3", t3, Kind::Song)]);
    let (change, th) = (t2 + 1_000, t3 + 500);
    let next = Log { station: "wtst".into(), date: day.next_day().unwrap(), items: vec![hard("h", th)] };
    publish(&s.dir.join("state"), &next, change).unwrap();
    let s = Station { l0: t1 - 1_000, ..s };
    write_events(&s.events, s.l0 - 1_000, midnight + 6_000);
    record_each_way(&s, change);
    assert_record_is_what_the_engines_played(&s, s.l0, change + 4_500);
    let rows = sounded(&s);
    let got: Vec<_> = rows.iter().map(|r| (r.1.as_str(), r.2, r.3, r.4.as_str())).collect();
    assert_eq!(got, [("x1", t1, t2, "complete"), ("x2", t2 - 1, t3, "complete"), ("x3", t3 - 1, th, "cut"), ("h", th, th + 2_000, "complete")]);
}

/// A stretch the engines play through a midnight is one stretch to the record too: the items
/// it dropped are written when it ends (until then a skip can bring one back), not at the
/// midnight.
#[test]
fn dropped_items_of_a_stretch_over_a_midnight_wait_for_its_end() {
    let (s, midnight) = midnight_station(&["x1", "x2", "x3", "h"]);
    let day = at_block(midnight - 1).date();
    let mut x2 = item("x2", midnight - 3_000, Kind::Song);
    x2.droppable = true;
    publish_log(&s, day, vec![hard("x1", midnight - 5_000), x2, item("x3", midnight - 1_000, Kind::Song), hard("h", midnight + 500)]);
    let dropped = |s: &Station| all_rows(&s.dir).iter().filter(|l| l.contains("dropped: droppable")).count();
    let mut rec = open(&s.dir, &s.events, s.l0);
    drive(&mut rec, s.l0, midnight + 400);
    assert!(rec.cursor() > midnight && rec.cursor() < midnight + 500);
    assert_eq!(dropped(&s), 0, "the stretch has not ended");
    drive(&mut rec, midnight + 400, midnight + 4_000);
    assert_eq!(dropped(&s), 1);
    assert_record_is_what_the_engines_played(&s, s.l0, midnight + 4_000);
}

#[test]
fn a_replaced_file_does_not_change_an_aired_stretch() {
    let s = station();
    let mut rec = open(&s.dir, &s.events, s.l0);
    drive(&mut rec, s.l0, s.l0 + 12_000);
    drop(rec);
    let whole = all_rows(&s.dir);
    // A shorter file under the same path, scanned now: a new index version, after the air time.
    write_tone(&s.dir.join("audio/music/one.wav"), 3_000, 220.0);
    let now_ns = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64;
    scan(&s.dir, now_ns);
    fs::remove_dir_all(s.dir.join("state/aired")).unwrap();
    let mut rec = open(&s.dir, &s.events, s.l0);
    drive(&mut rec, s.l0, s.l0 + 12_000);
    assert_eq!(all_rows(&s.dir), whole, "the stretch as it aired, not as the library is now");
}

// --- the recorder thread ------------------------------------------------------------------------

use aired_station::aired::{RecorderEvent, Runner, run_recorder};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

fn runner(s: &Station, clock: fn() -> u64, hook: Option<fn(u64)>) -> Runner {
    Runner {
        station_dir: s.dir.clone(),
        events_file: s.events.clone(),
        settings: Settings::default(),
        clock,
        every: Duration::from_millis(1),
        retry_after: Duration::from_millis(1),
        before_catch_up: hook,
    }
}

fn wait_for(timeout: Duration, mut f: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + timeout;
    while !f() {
        if Instant::now() > end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

/// Sets the stop flag when dropped, so a failing assertion inside a thread scope does not
/// wait forever for the recorder.
struct StopOnDrop<'a>(&'a AtomicBool);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn cursor_of(s: &Station) -> u64 {
    let text = fs::read_to_string(s.dir.join("state/aired/cursor.json")).unwrap_or_default();
    serde_json::from_str::<Value>(&text).ok().and_then(|v| v["block"].as_u64()).unwrap_or(0)
}

#[test]
fn the_runner_reports_a_missing_index_once_and_recovers() {
    static NOW: AtomicU64 = AtomicU64::new(0);
    let s = station();
    move_index(&s.dir, true);
    NOW.store(s.l0, Ordering::SeqCst);
    let r = runner(&s, || NOW.load(Ordering::SeqCst), None);
    let (stop, events) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let report = |e: RecorderEvent| events.lock().unwrap().push(e);
    std::thread::scope(|sc| {
        sc.spawn(|| run_recorder(&r, &stop, &report));
        let _stop = StopOnDrop(&stop);
        assert!(wait_for(Duration::from_secs(10), || cursor_of(&s) == s.l0), "the record did not start");
        NOW.store(s.l0 + 6_000, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(cursor_of(&s), s.l0, "held while there is no index");
        move_index(&s.dir, false);
        NOW.store(s.l0 + 12_000, Ordering::SeqCst);
        let done = wait_for(Duration::from_secs(20), || all_rows(&s.dir).len() >= 10);
        stop.store(true, Ordering::SeqCst);
        assert!(done, "{:?} {:?} cursor {}", all_rows(&s.dir), events.lock().unwrap(), cursor_of(&s) - s.l0);
    });
    assert_eq!(ids_complete(&all_rows(&s.dir)), ten());
    let events = events.into_inner().unwrap();
    assert_eq!(events.len(), 2, "{events:?}");
    assert!(matches!(&events[0], RecorderEvent::Error(e) if e.contains("index")), "{events:?}");
    assert_eq!(events[1], RecorderEvent::Recovered);
}

/// A recorder that was failing and panicked still says it works again once it does: the
/// "was failing" survives its restart.
#[test]
fn the_runner_reports_recovery_across_its_own_restart() {
    static NOW: AtomicU64 = AtomicU64::new(0);
    static PANIC_ONCE: AtomicBool = AtomicBool::new(false);
    fn hook(_: u64) {
        if PANIC_ONCE.swap(false, Ordering::SeqCst) {
            panic!("a test panic while failing");
        }
    }
    let s = station();
    move_index(&s.dir, true);
    NOW.store(s.l0, Ordering::SeqCst);
    let r = runner(&s, || NOW.load(Ordering::SeqCst), Some(hook));
    let (stop, events) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let report = |e: RecorderEvent| events.lock().unwrap().push(e);
    std::thread::scope(|sc| {
        sc.spawn(|| run_recorder(&r, &stop, &report));
        let _stop = StopOnDrop(&stop);
        assert!(wait_for(Duration::from_secs(10), || cursor_of(&s) == s.l0), "the record did not start");
        NOW.store(s.l0 + 6_000, Ordering::SeqCst);
        let failing = wait_for(Duration::from_secs(10), || events.lock().unwrap().iter().any(|e| matches!(e, RecorderEvent::Error(_))));
        assert!(failing, "{:?}", events.lock().unwrap());
        // It panics while failing; the index comes back while it starts again.
        PANIC_ONCE.store(true, Ordering::SeqCst);
        assert!(wait_for(Duration::from_secs(10), || !PANIC_ONCE.load(Ordering::SeqCst)), "the hook never ran");
        move_index(&s.dir, false);
        NOW.store(s.l0 + 12_000, Ordering::SeqCst);
        let done = wait_for(Duration::from_secs(20), || events.lock().unwrap().contains(&RecorderEvent::Recovered));
        stop.store(true, Ordering::SeqCst);
        assert!(done, "{:?}", events.lock().unwrap());
    });
    let events = events.into_inner().unwrap();
    assert_eq!(events.len(), 3, "{events:?}");
    assert!(matches!(&events[0], RecorderEvent::Error(e) if e.contains("index")), "{events:?}");
    assert!(matches!(&events[1], RecorderEvent::Panicked(e) if e.contains("test panic")), "{events:?}");
    assert_eq!(events[2], RecorderEvent::Recovered);
}

/// Ten more items from block `l1` on, in the log of `l1`'s date, and the output's record of
/// playing them.
fn publish_ten_more(s: &Station, l1: u64) {
    let items = (0..10)
        .map(|i| {
            let mut it = item(&format!("i{i:03}"), l1, Kind::Song);
            it.audio = Some(if i % 2 == 0 { "music/one.wav" } else { "music/two.wav" }.into());
            it.timing = if i == 0 { Timing::Hard } else { Timing::None };
            it
        })
        .collect();
    publish_log(s, at_block(l1).date(), items);
    append_lines(&s.events, &[src(l1 - 1_000, "a", r#","start":true"#), at(l1 + 20_000, "a")]);
}

/// The gap lines are one unbroken run from `from` to `to`, each more than an hour long.
fn assert_gaps_follow_on(gaps: &[(u64, u64)], from: u64, to: u64) {
    assert_eq!((gaps[0].0, gaps[gaps.len() - 1].1), (from, to), "{gaps:?}");
    for pair in gaps.windows(2) {
        assert_eq!(pair[0].1, pair[1].0, "each gap starts where the one before it ended: {gaps:?}");
    }
    for g in gaps {
        assert!(g.1 > g.0 + 360_000, "a gap line of an hour or less: {g:?}");
    }
}

/// A hold never lasts for ever: once the cursor is more than 49 h behind, the record moves to
/// 48 h behind after a gap line, as at a start. While the hold goes on that happens once an
/// hour, not at every try: three days of tries a second apart leave 72 gap lines, one after
/// the other. When the hold ends, rows go on from the cursor.
#[test]
fn a_hold_that_goes_on_past_48_hours_writes_one_gap_line_an_hour() {
    const HOUR: u64 = 360_000;
    let s = station();
    let list = s.dir.join("state").join(aired_log::LOGS_LIST);
    block_file(&list);
    let mut rec = open(&s.dir, &s.events, s.l0);
    assert!(rec.catch_up(s.l0 + 47 * HOUR).is_err());
    assert_eq!((rec.cursor(), rec.take_gap()), (s.l0, None), "held, no gap yet");
    let mut reported = Vec::new();
    let end = s.l0 + 48 * HOUR + 72 * HOUR;
    for now in (s.l0 + 48 * HOUR..=end).step_by(100) {
        assert!(rec.catch_up(now).is_err(), "still held");
        reported.extend(rec.take_gap());
    }
    let gaps = gap_lines(&s);
    assert!(gaps.len() >= 71 && gaps.len() <= 73, "{} gap lines in 72 hours", gaps.len());
    let mut in_order = gaps.clone();
    in_order.sort_unstable();
    assert_eq!(reported, in_order, "one report per line");
    assert_gaps_follow_on(&in_order, s.l0, rec.cursor());
    assert!(rec.cursor() + 49 * HOUR >= end && rec.cursor() + 48 * HOUR <= end);
    assert_eq!(all_rows(&s.dir).len(), gaps.len(), "no rows while held");

    // The hold ends. Ten items were on air an hour after the cursor: each has its row, once,
    // and the items given up (before the cursor) have none.
    unblock_file(&list);
    let l1 = (rec.cursor() + HOUR) / 100 * 100;
    publish_ten_more(&s, l1);
    let mut now = end;
    for _ in 0..200 {
        let before = rec.cursor();
        if rec.catch_up(now).unwrap() == before {
            break;
        }
        now += 100;
    }
    assert!(rec.cursor() > l1 + 12_000, "caught up past the ten items: {} behind", now - rec.cursor());
    assert_eq!(rec.take_gap(), None);
    assert_eq!(gap_lines(&s).len(), gaps.len(), "no gap line after the hold");
    let rows: Vec<String> = all_rows(&s.dir).into_iter().filter(|l| !l.contains("\"gap\"")).collect();
    assert_eq!(ids_complete(&rows), ten());
    for l in &rows {
        let v: Value = serde_json::from_str(l).unwrap();
        assert!(v["start_block"].as_u64().unwrap() >= l1, "a row for time given up: {l}");
    }
}

/// The same through the recorder thread, its clock a minute further on at every look: one
/// `Gap` event per gap line, one `Error` for the whole hold.
#[test]
fn the_runner_reports_each_gap_line_of_a_long_hold_once() {
    const HOUR: u64 = 360_000;
    static NOW: AtomicU64 = AtomicU64::new(0);
    static STEP: AtomicU64 = AtomicU64::new(0);
    static END: AtomicU64 = AtomicU64::new(u64::MAX);
    let s = station();
    let list = s.dir.join("state").join(aired_log::LOGS_LIST);
    block_file(&list);
    NOW.store(s.l0, Ordering::SeqCst);
    // 5 h 30 min past the 48 h, and no further.
    let end = s.l0 + 48 * HOUR + 5 * HOUR + HOUR / 2;
    END.store(end, Ordering::SeqCst);
    // (Only the recorder's thread moves the clock once STEP is set; the test sets the time
    // only before that.)
    let clock: fn() -> u64 = || {
        let (now, step) = (NOW.load(Ordering::SeqCst), STEP.load(Ordering::SeqCst));
        if step > 0 {
            NOW.store((now + step).min(END.load(Ordering::SeqCst)), Ordering::SeqCst);
        }
        now
    };
    let r = runner(&s, clock, None);
    let (stop, events) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let report = |e: RecorderEvent| events.lock().unwrap().push(e);
    std::thread::scope(|sc| {
        sc.spawn(|| run_recorder(&r, &stop, &report));
        let _stop = StopOnDrop(&stop);
        assert!(wait_for(Duration::from_secs(10), || cursor_of(&s) == s.l0), "the record did not start");
        NOW.store(s.l0 + 47 * HOUR, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(cursor_of(&s), s.l0, "held");
        STEP.store(6_000, Ordering::SeqCst);
        let there = wait_for(Duration::from_secs(60), || NOW.load(Ordering::SeqCst) >= end);
        // A few more looks at the last time.
        std::thread::sleep(Duration::from_millis(50));
        stop.store(true, Ordering::SeqCst);
        assert!(there, "the clock got to {}", NOW.load(Ordering::SeqCst) - s.l0);
    });
    let gaps = gap_lines(&s);
    assert_eq!(gaps.len(), 5, "{gaps:?}");
    assert_gaps_follow_on(&gaps, s.l0, cursor_of(&s));
    let events = events.into_inner().unwrap();
    assert!(matches!(&events[0], RecorderEvent::Error(e) if e.contains("published logs")), "{events:?}");
    let reported: Vec<(u64, u64)> = events[1..]
        .iter()
        .map(|e| match e {
            RecorderEvent::Gap { from_block, to_block } => (*from_block, *to_block),
            other => panic!("{other:?} in {events:?}"),
        })
        .collect();
    assert_eq!(reported, gaps);
}

#[test]
fn a_panic_restarts_the_recorder_from_its_cursor() {
    static NOW: AtomicU64 = AtomicU64::new(0);
    static PANIC_FROM: AtomicU64 = AtomicU64::new(u64::MAX);
    static PANICKED: AtomicBool = AtomicBool::new(false);
    let s = station();
    NOW.store(s.l0, Ordering::SeqCst);
    PANIC_FROM.store(s.l0 + 3_000, Ordering::SeqCst);
    let hook: fn(u64) = |cursor| {
        if cursor >= PANIC_FROM.load(Ordering::SeqCst) && !PANICKED.swap(true, Ordering::SeqCst) {
            panic!("injected");
        }
    };
    let r = runner(&s, || NOW.load(Ordering::SeqCst), Some(hook));
    let (stop, events) = (AtomicBool::new(false), Mutex::new(Vec::new()));
    let report = |e: RecorderEvent| events.lock().unwrap().push(e);
    std::thread::scope(|sc| {
        sc.spawn(|| run_recorder(&r, &stop, &report));
        let _stop = StopOnDrop(&stop);
        for now in (s.l0..=s.l0 + 12_000).step_by(100) {
            NOW.store(now, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(2));
        }
        let done = wait_for(Duration::from_secs(20), || cursor_of(&s) >= s.l0 + 11_000);
        stop.store(true, Ordering::SeqCst);
        assert!(done, "cursor {} of {}", cursor_of(&s), s.l0 + 11_000);
    });
    assert!(PANICKED.load(Ordering::SeqCst), "the hook never ran");
    assert_eq!(ids_complete(&all_rows(&s.dir)), ten(), "rows missing or twice");
    let events = events.into_inner().unwrap();
    assert_eq!(events, [RecorderEvent::Panicked("injected".into())]);
}

// --- the output's source record -----------------------------------------------------------------

use aired_ring::source_runs;
use aired_station::aired::SourceTail;
use std::io::Write as _;

fn src(block: u64, source: &str, extra: &str) -> String {
    format!(r#"{{"wall_ns":1,"kind":"source","block":{block},"source":"{source}"{extra}}}"#)
}

fn at(block: u64, source: &str) -> String {
    format!(r#"{{"wall_ns":1,"kind":"source_at","block":{block},"source":"{source}"}}"#)
}

fn append_lines(path: &Path, lines: &[String]) {
    let mut f = fs::File::options().create(true).append(true).open(path).unwrap();
    for l in lines {
        writeln!(f, "{l}").unwrap();
    }
}

/// The checkpoint an output writes for the one killed before it (`since`, `recovered`) is read
/// as `source_runs` reads it, line by line as it arrives: it counts for the run that began at
/// that block and for no other.
#[test]
fn the_source_tail_takes_a_recovered_checkpoint_only_for_the_run_it_names() {
    let rec = |block: u64, source: &str, since: u64| {
        format!(r#"{{"wall_ns":1,"kind":"source_at","block":{block},"source":"{source}","since":{since},"recovered":true}}"#)
    };
    for (line, end) in [(rec(780, "a", 100), 781), (rec(780, "a", 500), 301), (rec(780, "b", 100), 301), (rec(250, "a", 100), 301)] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("output-main.events.jsonl");
        let mut all = vec![src(100, "a", r#","start":true"#), at(300, "a")];
        append_lines(&path, &all);
        let mut tail = SourceTail::open(path.clone(), 0).unwrap();
        let more = vec![line.clone(), src(9_000, "a", r#","start":true"#)];
        append_lines(&path, &more[..1]);
        tail.read_new().unwrap();
        assert_eq!(tail.runs()[0].to_block, end, "{line}");
        append_lines(&path, &more[1..]);
        tail.read_new().unwrap();
        all.extend(more);
        assert_eq!(tail.runs(), source_runs(all.iter().cloned()), "{line}");
        assert_eq!(tail.runs()[0].to_block, end, "{line}");
    }
}

/// Two rotations of the output's events file between two looks (100 MiB of events): what
/// was in between was never read. The run open before must end at its last named block, not
/// stretch to the first `source` line read afterwards.
#[test]
fn the_source_tail_does_not_bridge_a_rotation_it_did_not_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("output-main.events.jsonl");
    let old = dir.path().join("output-main.events.jsonl.1");
    append_lines(&path, &[src(100, "a", r#","start":true"#), at(300, "a")]);
    let mut tail = SourceTail::open(path.clone(), 0).unwrap();
    // Never read: the fallback played from 400 to 5000.
    append_lines(&path, &[src(400, "fallback", "")]);
    fs::rename(&path, &old).unwrap();
    append_lines(&path, &[at(4_000, "fallback")]);
    fs::rename(&path, &old).unwrap();
    append_lines(&path, &[src(5_000, "a", ""), at(5_100, "a")]);
    tail.read_new().unwrap();
    let a = |from, to| aired_ring::SourceRun { from_block: from, to_block: to, source: aired_ring::Source::EngineA };
    assert_eq!(tail.runs(), [a(100, 301), a(5_000, 5_101)]);
}

/// Read as it grows, across a rotation, with a line arriving in two pieces: the same runs as
/// reading every line at once.
#[test]
fn the_source_tail_reads_what_source_runs_reads() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("output-main.events.jsonl");
    let old = dir.path().join("output-main.events.jsonl.1");
    let mut all = vec![at(50, "a"), src(100, "a", r#","start":true"#), at(150, "a"), at(200, "a"), at(120, "b"), src(250, "fallback", "")];
    append_lines(&old, &all);
    let more = vec![r#"{"wall_ns":1,"kind":"opened"}"#.to_owned(), at(260, "fallback"), src(300, "b", ""), src(350, "live", "")];
    append_lines(&path, &more);
    all.extend(more);
    let mut tail = SourceTail::open(path.clone(), 0).unwrap();
    assert_eq!(tail.runs(), source_runs(all.iter().cloned()));
    assert_eq!(tail.record_from(), Some(100));

    // Half a line, then the rest.
    let line = at(400, "b");
    let (a, b) = line.split_at(20);
    fs::File::options().append(true).open(&path).unwrap().write_all(a.as_bytes()).unwrap();
    tail.read_new().unwrap();
    assert_eq!(tail.runs(), source_runs(all.iter().cloned()));
    fs::File::options().append(true).open(&path).unwrap().write_all(format!("{b}\n").as_bytes()).unwrap();
    all.push(line);
    tail.read_new().unwrap();
    assert_eq!(tail.runs(), source_runs(all.iter().cloned()));

    // A lost hand-over, a jump back, then a rotation: the last lines of the old file arrive
    // with the rename, then a new file.
    let late = vec![r#"{"wall_ns":1,"kind":"source_unknown","block":500,"lost":2}"#.to_owned(), src(500, "a", ""), src(90, "a", r#","after":600"#)];
    append_lines(&path, &late);
    all.extend(late);
    fs::rename(&path, &old).unwrap();
    let fresh = vec![at(700, "a"), src(800, "b", r#","start":true"#)];
    append_lines(&path, &fresh);
    all.extend(fresh);
    tail.read_new().unwrap();
    assert_eq!(tail.runs(), source_runs(all.iter().cloned()));
    assert_eq!(tail.record_from(), Some(90));
}

/// A rotation is seen by file identity: a new file already longer than the old one was is
/// read from its start.
#[test]
fn a_new_file_longer_than_the_old_one_is_read_from_its_start() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("output-main.events.jsonl");
    let mut all = vec![src(100, "a", r#","start":true"#), at(200, "a")];
    append_lines(&path, &all);
    let mut tail = SourceTail::open(path.clone(), 0).unwrap();
    let mut old = path.clone().into_os_string();
    old.push(".1");
    fs::rename(&path, &old).unwrap();
    let mut fresh = vec![src(300, "b", r#","start":true"#)];
    fresh.extend((0..40).map(|k| format!(r#"{{"wall_ns":1,"kind":"xruns","count":{k}}}"#)));
    fresh.push(at(900, "b"));
    append_lines(&path, &fresh);
    all.extend(fresh);
    tail.read_new().unwrap();
    assert_eq!(tail.runs(), source_runs(all.iter().cloned()));
}

#[test]
fn the_source_tail_lets_go_only_of_runs_that_ended() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("e.jsonl");
    let all = vec![src(100, "a", r#","start":true"#), at(150, "a"), src(200, "b", ""), at(300, "b"), src(1_000, "a", r#","after":400"#), at(1_100, "a")];
    append_lines(&path, &all);
    let runs = source_runs(all.iter().cloned());
    let mut tail = SourceTail::open(path.clone(), 0).unwrap();
    tail.forget_before(150);
    assert_eq!(tail.runs(), runs, "the run 100..200 reaches 150");
    tail.forget_before(450);
    assert_eq!(tail.runs(), runs[2..], "B ended at 400 (the jump's `after`)");
    // Opened with a keep_from: the same.
    assert_eq!(SourceTail::open(path, 450).unwrap().runs(), runs[2..]);
}

// --- a row is written once, whatever fails after it ----------------------------------------------

/// The rows are in the day file but the cursor cannot be saved (here: a folder stands where
/// its temporary file goes; on a station PC, a virus scanner holding the file). Each call
/// fails and works the same window out again a second later: the rows must not be appended
/// again. Once the cursor can be saved it moves, and every item stands in the record once.
#[test]
fn rows_are_not_written_again_while_the_cursor_cannot_be_saved() {
    let s = station();
    let mut rec = open(&s.dir, &s.events, s.l0);
    let tmp = s.dir.join("state/aired/cursor.json.tmp");
    fs::create_dir_all(&tmp).unwrap();
    for now in [s.l0 + 6_000, s.l0 + 6_100, s.l0 + 6_200] {
        assert!(rec.catch_up(now).is_err(), "the cursor was saved through a folder");
        assert_eq!(rec.cursor(), s.l0);
    }
    let after_failures = all_rows(&s.dir);
    assert!(!after_failures.is_empty(), "the test needs rows written before the failure");
    let mut ids = ids_complete(&after_failures);
    let n = ids.len();
    ids.dedup();
    assert_eq!(ids.len(), n, "rows written again: {after_failures:#?}");
    fs::remove_dir(&tmp).unwrap();
    drive(&mut rec, s.l0 + 6_300, s.l0 + 12_000);
    assert!(rec.cursor() > s.l0 + 6_000);
    assert_eq!(ids_complete(&all_rows(&s.dir)), ten(), "every item once");
}

// --- the clock set back ---------------------------------------------------------------------------

/// The clock was ahead and is set back: the cursor is in the future. The rows for the time
/// between were written while the clock was ahead; what plays now is not recorded. The record
/// says so with one gap line (and the `record-gap` alarm through `take_gap`), once per time
/// it happens, also across a restart, and goes on when the clock passes the cursor.
#[test]
fn a_clock_set_back_behind_the_cursor_leaves_one_gap_line() {
    let s = station();
    let ahead = s.l0 + 360_000;
    let mut rec = open(&s.dir, &s.events, ahead);
    assert_eq!(rec.cursor(), ahead);
    let _ = rec.take_gap();
    // Thirty seconds back is within what a late record is waited for: nothing yet.
    assert_eq!(rec.catch_up(ahead - 2_900).unwrap(), ahead);
    assert!(gap_lines(&s).is_empty());
    // An hour back.
    for now in [s.l0 + 100, s.l0 + 200, s.l0 + 300] {
        assert_eq!(rec.catch_up(now).unwrap(), ahead, "the cursor never moves back");
    }
    assert_eq!(gap_lines(&s), [(s.l0 + 100, ahead)]);
    assert_eq!(rec.take_gap(), Some((s.l0 + 100, ahead)));
    assert_eq!(rec.take_gap(), None);
    let line: Value = all_rows(&s.dir).iter().map(|l| serde_json::from_str::<Value>(l).unwrap()).find(|v| v["gap"] == true).unwrap();
    assert!(line["reason"].as_str().unwrap().contains("clock moved back"), "{line}");
    // The supervisor is restarted meanwhile: not written again.
    drop(rec);
    let mut rec = open(&s.dir, &s.events, s.l0 + 400);
    assert_eq!(rec.catch_up(s.l0 + 500).unwrap(), ahead);
    assert_eq!(gap_lines(&s).len(), 1, "{:?}", gap_lines(&s));
}
