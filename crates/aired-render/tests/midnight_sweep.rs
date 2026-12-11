//! The planner over days and time zones: a sweep.
//!
//! Two hand-made rules for "which logs does a frame read, and what happens at a UTC midnight"
//! have each been right for one half of the world and wrong for the other. So this does not
//! test one shape: for every whole-hour UTC offset from −12 to +14 and for each of several
//! log shapes over six consecutive local dates, it checks, across every UTC midnight and
//! every local midnight of the four middle days:
//!
//! 1. every hard item starts exactly at its time: the stretch before it ends there (nothing
//!    runs on through it) and the hard item's own stretch starts there, from the beginning of
//!    its file (it is not joined part-way);
//! 2. nothing on air is cut or jumped at a UTC midnight, nor at a local midnight where no
//!    hard item is due: the item on air in the last frame before is the same item, placed at
//!    the same frame, in the first frame after;
//! 3. a planner made fresh just after the midnight, and one whose cache was dropped, give the
//!    same answers as one that was asked its way through the days, around the midnight.
//!
//! The library is made of index rows only (an "hour" file, a ten-minute file, fill), so that
//! a day is 30 items and the whole sweep takes seconds. Blocks rendered from real audio are
//! compared in `rendered_blocks_agree_across_midnights` for a sample of zones.

use std::fs::{self, File};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration as StdDuration, SystemTime};

use aired_library::{Index, Row, Status, scan_once};
use aired_log::{Item, Kind, Log, Segue, Timing, publish};
use aired_media::{Analysis, CueSource, Shape, Tags, tone, write_wav_i16};
use aired_render::{FRAMES_PER_BLOCK, Planner, Renderer, Settings, Stretch};
use tempfile::TempDir;
use time::macros::date;
use time::{Date, Duration, OffsetDateTime};

const FPS: u64 = 48_000;
const FPB: u64 = FRAMES_PER_BLOCK;
/// Rows are effective long before any log here (2026-01-01T00:00:00Z).
const EARLY_NS: u64 = 1_767_225_600_000_000_000;
/// The first local date; logs are made for this and the 13 dates after it. The planner
/// follows changes back for 7 days, so a station must be older than that for its answers to
/// depend on where that look-back starts; the checks are made over the last days.
const FIRST: Date = date!(2026 - 06 - 01);
const DAYS: i64 = 14;
/// The checks run from local midnight of this date (counted from `FIRST`)...
const JUDGED_FROM: i64 = 9;
/// ...to local midnight of this one.
const JUDGED_TO: i64 = 13;
/// The date that has no log in the missing-day shape.
const MISSING: i64 = 10;
/// How far a day's log runs over its 24 hours.
const OVER_S: i64 = 40;
/// The "hour" file is 37 s short of an hour, so that no item of a day begins or ends on a
/// whole hour but the first: a UTC midnight (a whole hour in every zone here) then falls
/// inside an item, never between two.
const HOUR_FILE_S: u64 = 3_563;
/// The day's last file makes 23 "hours" and five ten-minute files up to 24 h and 40 s.
const LAST_FILE_S: u64 = 86_400 + OVER_S as u64 - 23 * HOUR_FILE_S - 5 * 600;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape_ {
    /// One hard item, the first of each log, at local midnight; untimed items after it that
    /// run 40 s over the day (what `import-playlist` makes).
    FirstItemHard,
    /// A hard item every hour, each followed by an untimed item that runs 40 s over the hour.
    Hourly,
    /// One hard item a day, at this local hour; untimed items before and after it.
    OneHardAt(u8),
    /// As `FirstItemHard`, with no log at all for the third date: fill bridges the day.
    MissingDay,
    /// No hard item at all.
    NoHard,
}

fn frame(t: OffsetDateTime) -> u64 {
    (t.unix_timestamp_nanos() as u128 * u128::from(FPS) / 1_000_000_000) as u64
}

/// Local midnight of local date `d` at UTC offset `offset_h` hours, as a UTC instant.
fn local_midnight(d: Date, offset_h: i64) -> OffsetDateTime {
    d.midnight().assume_utc() - Duration::hours(offset_h)
}

fn item(id: String, audio: &str, time: OffsetDateTime, timing: Timing) -> Item {
    Item {
        id,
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

/// The log of local date `d`: 24 hours of items from local midnight plus 40 s.
fn log_of(shape: Shape_, d: Date, offset_h: i64) -> Log {
    let t0 = local_midnight(d, offset_h);
    let mut items = Vec::new();
    match shape {
        Shape_::Hourly => {
            for h in 0..24i64 {
                let th = t0 + Duration::hours(h);
                items.push(item(format!("h{h:02}"), "music/m30.wav", th, Timing::Hard));
                items.push(item(format!("h{h:02}n"), "music/m30over.wav", th + Duration::minutes(30), Timing::None));
            }
        }
        _ => {
            let hard_at = match shape {
                Shape_::FirstItemHard | Shape_::MissingDay => Some(0),
                Shape_::OneHardAt(h) => Some(i64::from(h)),
                _ => None,
            };
            for h in 0..23i64 {
                let timing = if hard_at == Some(h) { Timing::Hard } else { Timing::None };
                items.push(item(format!("i{h:02}"), "music/hour.wav", t0 + Duration::hours(h), timing));
            }
            for k in 0..5i64 {
                items.push(item(format!("m{k}"), "music/m10.wav", t0 + Duration::hours(23) + Duration::minutes(10 * k), Timing::None));
            }
            items.push(item("last".into(), "music/last.wav", t0 + Duration::hours(23) + Duration::minutes(50), Timing::None));
        }
    }
    Log { station: "sweep".into(), date: d, items }
}

/// A row for a "file" that sounds for `seconds` and lets the next item start exactly at its
/// end (no overlap, so one item is on air at any frame).
fn row(path: &str, seconds: u64) -> Row {
    let frames = seconds * FPS;
    Row {
        path: path.into(),
        version: 0,
        effective_ns: 0,
        status: Status::Ok,
        size: seconds,
        mtime_ns: 1,
        category: path.split_once('/').map_or("", |(c, _)| c).into(),
        analysis: Some(Analysis {
            frames,
            cue_in: 0,
            segue_at: frames,
            cue_out: frames,
            intro_end: None,
            cue_source: CueSource::Detected,
            loudness_lufs: -18.0,
            peak: 0.5,
            tags: Tags::default(),
        }),
        store_file: Some(format!("{path}.store.wav")),
    }
}

/// A station folder whose library is index rows only.
struct Lib {
    _tmp: TempDir,
    dir: PathBuf,
}

impl Lib {
    fn new() -> Lib {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("sweep");
        fs::create_dir_all(&dir).unwrap();
        let mut ix = Index::open_rw(&dir).unwrap();
        let rows = [
            ("music/hour.wav", HOUR_FILE_S),
            ("music/m10.wav", 600),
            ("music/m30.wav", 1_800),
            ("music/m30over.wav", 1_800 + OVER_S as u64),
            ("music/last.wav", LAST_FILE_S),
            ("fill/f600.wav", 600),
            ("fill/f60.wav", 60),
            ("fill/f7.wav", 7),
            ("fill/f1.wav", 1),
        ];
        for (i, (path, seconds)) in rows.iter().enumerate() {
            ix.commit(&row(path, *seconds), Some(EARLY_NS + i as u64)).unwrap();
        }
        Lib { _tmp: tmp, dir }
    }

    /// Publishes the logs of `shape` at `offset_h` (replacing whatever was published).
    fn publish(&self, shape: Shape_, offset_h: i64) {
        let state = self.dir.join("state");
        let _ = fs::remove_dir_all(&state);
        for i in 0..DAYS {
            if shape == Shape_::MissingDay && i == MISSING {
                continue;
            }
            publish(&state, &log_of(shape, FIRST + Duration::days(i), offset_h), 0).unwrap();
        }
    }

    fn planner(&self) -> Planner {
        Planner::open(&self.dir, Settings::default()).unwrap()
    }
}

/// What is on air at `f`: (item id, log date, the frame it was placed at, the first file
/// frame played). None: nothing.
fn on_air(p: &mut Planner, f: u64) -> Option<(String, Date, u64, u64)> {
    let st = p.stretch_holding(f).unwrap()?;
    st.timeline
        .placed
        .iter()
        .filter(|x| x.start_frame <= f && f < x.end_frame())
        .max_by_key(|x| x.start_frame)
        .map(|x| (x.item_id.clone(), x.log_date, x.start_frame, x.file_from))
}

/// A stretch as compared between planners: its frames and its timeline.
fn key(s: Option<Stretch>) -> Option<(u64, u64, Arc<aired_render::Timeline>)> {
    s.map(|s| (s.from_frame, s.to_frame, s.timeline))
}

fn same(a: &Option<(u64, u64, Arc<aired_render::Timeline>)>, b: &Option<(u64, u64, Arc<aired_render::Timeline>)>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.0 == b.0 && a.1 == b.1 && *a.2 == *b.2,
        _ => false,
    }
}

/// What a zone showed for a shape.
#[derive(Default)]
struct Seen {
    /// Checks 1 to 3 that failed, in words.
    failures: Vec<String>,
    /// UTC and local midnights at which what is on air changed (recorded for `NoHard`).
    jumps_at_utc_midnight: u32,
    jumps_at_local_midnight: u32,
    utc_midnights: u32,
    local_midnights: u32,
}

/// Runs the checks for one shape in one zone.
fn check(lib: &Lib, shape: Shape_, offset_h: i64) -> Seen {
    lib.publish(shape, offset_h);
    let mut seen = Seen::default();
    let from = local_midnight(FIRST + Duration::days(JUDGED_FROM), offset_h);
    let to = local_midnight(FIRST + Duration::days(JUDGED_TO), offset_h);
    let hards: Vec<(String, Date, OffsetDateTime)> = (0..DAYS)
        .filter(|i| !(shape == Shape_::MissingDay && *i == MISSING))
        .flat_map(|i| {
            let l = log_of(shape, FIRST + Duration::days(i), offset_h);
            let d = l.date;
            l.items.into_iter().filter(|x| x.timing == Timing::Hard).map(move |x| (x.id, d, x.time))
        })
        .filter(|(_, _, t)| *t > from && *t <= to)
        .collect();
    let is_hard_time = |t: OffsetDateTime| hards.iter().any(|(_, _, h)| *h == t);
    let utc_midnights: Vec<OffsetDateTime> =
        (0..=DAYS + 1).map(|i| (FIRST + Duration::days(i)).midnight().assume_utc()).filter(|t| *t > from && *t < to).collect();
    let local_midnights: Vec<OffsetDateTime> =
        (JUDGED_FROM + 1..JUDGED_TO).map(|i| local_midnight(FIRST + Duration::days(i), offset_h)).filter(|t| !utc_midnights.contains(t)).collect();

    // The planner that runs through: asked in order of time, every 10 minutes and around
    // every instant that matters, as an engine on air asks.
    let mut ran = lib.planner();
    let mut instants: Vec<u64> = Vec::new();
    let mut t = from - Duration::hours(1);
    while t < to + Duration::hours(1) {
        instants.push(frame(t));
        t += Duration::minutes(30);
    }
    for m in utc_midnights.iter().chain(&local_midnights).chain(hards.iter().map(|h| &h.2)) {
        let f = frame(*m);
        instants.extend([f - 1, f, f + 1]);
    }
    instants.sort_unstable();
    instants.dedup();
    let mut answers: Vec<(u64, Option<(String, Date, u64, u64)>)> = Vec::new();
    for &f in &instants {
        answers.push((f, on_air(&mut ran, f)));
    }
    let at = |f: u64| answers.iter().find(|a| a.0 == f).map(|a| a.1.clone()).unwrap_or(None);

    // 1. Hard items start exactly at their time.
    if shape != Shape_::NoHard {
        for (id, d, t) in &hards {
            let hf = frame(*t);
            match ran.stretch_at_frame(hf).unwrap() {
                Some(tl) => {
                    let first = tl.placed.iter().find(|x| x.item_id == *id && x.log_date == *d);
                    if tl.from_frame != hf || !first.is_some_and(|x| x.start_frame == hf && x.file_from == 0) {
                        seen.failures.push(format!("hard item {id} of {d} ({t}) does not start a stretch at its time: stretch from {}, placed {first:?}", tl.from_frame));
                    }
                }
                None => seen.failures.push(format!("nothing on air at hard item {id} of {d} ({t})")),
            }
            match ran.stretch_holding(hf).unwrap() {
                Some(s) if s.from_frame == hf => {}
                other => seen.failures.push(format!("hard item {id} of {d} ({t}) is joined part-way: {:?}", other.map(|s| s.from_frame))),
            }
            match ran.stretch_at_frame(hf - 1).unwrap() {
                Some(tl) if tl.to_frame == hf && tl.placed.iter().all(|x| x.end_frame() <= hf) => {}
                Some(tl) => seen.failures.push(format!("the stretch before hard item {id} of {d} ({t}) runs on through it, to frame {} ({} s late)", tl.to_frame, (tl.to_frame.saturating_sub(hf)) / FPS)),
                // Allowed only where the logs leave nothing before it; they never do here.
                None => seen.failures.push(format!("nothing on air just before hard item {id} of {d} ({t})")),
            }
        }
    }

    // 2. Nothing is cut or jumped at a midnight where no hard item is due.
    let continuity = |m: OffsetDateTime, utc: bool, seen: &mut Seen| {
        let f = frame(m);
        if utc {
            seen.utc_midnights += 1;
        } else {
            seen.local_midnights += 1;
        }
        if is_hard_time(m) {
            return;
        }
        let (a, b) = (at(f - 1), at(f));
        let same_item = match (&a, &b) {
            (Some(a), Some(b)) => (&a.0, a.1, a.2) == (&b.0, b.1, b.2),
            _ => false,
        };
        if !same_item {
            if utc {
                seen.jumps_at_utc_midnight += 1;
            } else {
                seen.jumps_at_local_midnight += 1;
            }
            if shape != Shape_::NoHard {
                let which = if utc { "UTC" } else { "local" };
                seen.failures.push(format!("at the {which} midnight {m}: on air before {a:?}, after {b:?}"));
            }
        }
    };
    for m in &utc_midnights {
        continuity(*m, true, &mut seen);
    }
    for m in &local_midnights {
        continuity(*m, false, &mut seen);
    }

    // 3. A fresh planner, and one whose cache was dropped, agree with the one that ran through.
    for m in utc_midnights.iter().chain(&local_midnights) {
        let f = frame(*m);
        let frames: Vec<u64> = (0..=20).map(|k| f - 500 * FPB + k * 50 * FPB).chain([f - 1, f, f + 1]).collect();
        // (Fresh: asked first just after the midnight, then around it.)
        let mut fresh = lib.planner();
        let _ = fresh.stretch_holding(f + 1).unwrap();
        ran.drop_cache();
        let mut dropped: Vec<_> = Vec::new();
        for &x in &frames {
            dropped.push(key(ran.stretch_holding(x).unwrap()));
        }
        for (i, &x) in frames.iter().enumerate() {
            let a = key(fresh.stretch_holding(x).unwrap());
            if !same(&a, &dropped[i]) {
                let d = |k: &Option<(u64, u64, Arc<aired_render::Timeline>)>| k.as_ref().map(|k| (k.0, k.1, k.2.from_frame, k.2.to_frame));
                seen.failures.push(format!(
                    "around the midnight {m} (frame {:+}): fresh {:?}, after a dropped cache {:?}",
                    x as i64 - f as i64,
                    d(&a),
                    d(&dropped[i])
                ));
                break;
            }
        }
        // And the one that ran through said the same before its cache was dropped.
        for x in [f - 1, f, f + 1] {
            if at(x) != on_air(&mut fresh, x) {
                seen.failures.push(format!("around the midnight {m} (frame {:+}): ran through {:?}, fresh {:?}", x as i64 - f as i64, at(x), on_air(&mut fresh, x)));
                break;
            }
        }
    }
    seen
}

/// Every zone for one shape; prints one line per zone and fails if any zone failed.
fn sweep(shape: Shape_) -> Vec<(i64, Seen)> {
    let lib = Lib::new();
    let mut out = Vec::new();
    for offset in -12..=14i64 {
        let seen = check(&lib, shape, offset);
        eprintln!(
            "SWEEP {shape:?} UTC{offset:+}: {} ({} UTC midnights, {} jumps; {} local midnights, {} jumps)",
            if seen.failures.is_empty() { "pass" } else { "FAIL" },
            seen.utc_midnights,
            seen.jumps_at_utc_midnight,
            seen.local_midnights,
            seen.jumps_at_local_midnight
        );
        for f in seen.failures.iter().take(3) {
            eprintln!("    {f}");
        }
        out.push((offset, seen));
    }
    out
}

fn assert_clean(shape: Shape_) {
    let failed: Vec<i64> = sweep(shape).into_iter().filter(|(_, s)| !s.failures.is_empty()).map(|(o, _)| o).collect();
    assert!(failed.is_empty(), "{shape:?} fails at UTC offsets {failed:?} (see the SWEEP lines)");
}

#[test]
fn first_item_hard_every_zone() {
    assert_clean(Shape_::FirstItemHard);
}

#[test]
fn hard_item_every_hour_every_zone() {
    assert_clean(Shape_::Hourly);
}

#[test]
fn one_hard_item_at_18_local_every_zone() {
    assert_clean(Shape_::OneHardAt(18));
}

#[test]
fn one_hard_item_at_06_local_every_zone() {
    assert_clean(Shape_::OneHardAt(6));
}

#[test]
fn a_missing_day_bridged_by_fill_every_zone() {
    assert_clean(Shape_::MissingDay);
}

/// Logs with no hard item at all: NOT clean, and not required to be. This records what they
/// do, so that the documents can say it exactly.
///
/// A stretch with no hard item is timed from the first item of the oldest log read, and the
/// planner follows changes back from a base that moves on by a day at each UTC midnight; with
/// nothing fixed to converge on, the answers of two days' bases are out of step for good.
/// So, on a station older than the 7-day look-back, **at every UTC midnight, in every zone,
/// what is on air changes** (another item, or the same item at another position). The other
/// checks (a fresh planner and a dropped cache agree with one that ran through) hold: both
/// engines do the same, so no alarm is raised by the engines disagreeing. The supervisor
/// warns about such logs (`log-first-item-not-hard`).
#[test]
fn no_hard_item_at_all_jumps_at_every_utc_midnight_in_every_zone() {
    for (offset, seen) in sweep(Shape_::NoHard) {
        assert!(seen.failures.is_empty(), "UTC{offset:+}: planners disagree: {:?}", seen.failures);
        assert_eq!(seen.jumps_at_utc_midnight, seen.utc_midnights, "UTC{offset:+}: the recorded behaviour changed (fewer jumps is better: update this test and the documents)");
        assert_eq!(seen.jumps_at_local_midnight, 0, "UTC{offset:+}");
    }
}

// --- rendered blocks, from real audio, for a sample of zones --------------------------------

/// A station with real (tone) audio, scanned: two songs of about 20 s and fill.
fn real_station() -> (TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("sweep");
    for (rel, body_ms, hz) in [("music/a.wav", 19_600, 300.0), ("music/b.wav", 19_600, 400.0), ("fill/f.wav", 4_600, 600.0)] {
        let path = dir.join("audio").join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let shape = Shape { lead_silence_ms: 100, body_ms, fade_out_ms: 200, tail_silence_ms: 100, freq_hz: hz, level_dbfs: -12.0 };
        write_wav_i16(&path, 48_000, 2, &tone(48_000, 2, shape)).unwrap();
        let t = SystemTime::now() - StdDuration::from_secs(60);
        File::options().write(true).open(&path).unwrap().set_modified(t).unwrap();
    }
    let mut ix = Index::open_rw(&dir).unwrap();
    let report = scan_once(&dir, &mut ix, Some(EARLY_NS));
    assert!(report.rejected.is_empty() && report.errors.is_empty(), "{report:?}");
    (tmp, dir)
}

/// The import-playlist shape from real audio, in three zones: a hard first item at local
/// midnight and some 4,370 untimed songs that run about 40 s over the day. Around the UTC
/// midnight and the local midnight of the middle day, an engine that rendered its way through
/// and one started just after render the same blocks, every block is written, and the day's
/// hard item cuts the day before exactly at local midnight.
#[test]
fn rendered_blocks_agree_across_midnights() {
    let (_tmp, dir) = real_station();
    let adv = {
        let ix = Index::open_ro(&dir).unwrap();
        let a = ix.lookup("music/a.wav", u64::MAX).unwrap().unwrap().analysis.unwrap();
        a.segue_at - a.cue_in
    };
    let per_day = ((86_400 + OVER_S as u64) * FPS).div_ceil(adv) as i64;
    for offset in [-5i64, 1, 10] {
        let state = dir.join("state");
        let _ = fs::remove_dir_all(&state);
        for i in 0..5i64 {
            let d = FIRST + Duration::days(i);
            let t0 = local_midnight(d, offset);
            let items = (0..per_day)
                .map(|k| {
                    // Scheduled where the chain puts it, kept inside the day for the log's rules.
                    let t = t0 + Duration::seconds((k * 86_399 / per_day).min(86_399));
                    item(format!("s{k:04}"), if k % 2 == 0 { "music/a.wav" } else { "music/b.wav" }, t, if k == 0 { Timing::Hard } else { Timing::None })
                })
                .collect();
            publish(&state, &Log { station: "sweep".into(), date: d, items }, 0).unwrap();
        }
        let utc_midnight = frame((FIRST + Duration::days(2)).midnight().assume_utc()) / FPB;
        let local = frame(local_midnight(FIRST + Duration::days(2), offset)) / FPB;
        for (what, m) in [("UTC", utc_midnight), ("local", local)] {
            let mut through = Renderer::new(&dir, Settings::default()).unwrap();
            let mut out = vec![0.0f32; 960];
            let mut before = Vec::new();
            for k in m - 300..m {
                assert!(through.render_block(k, &mut out).unwrap(), "UTC{offset:+}, {what} midnight: block {k} not written");
                before.push(out.clone());
            }
            let mut late = Renderer::new(&dir, Settings::default()).unwrap();
            let mut other = vec![0.0f32; 960];
            for k in m..m + 300 {
                assert!(through.render_block(k, &mut out).unwrap(), "UTC{offset:+}, {what} midnight: block {k} not written");
                assert!(late.render_block(k, &mut other).unwrap());
                assert!(out == other, "UTC{offset:+}, {what} midnight: block {k} differs for an engine started after it");
            }
            // And one started long before renders the blocks before the midnight alike.
            let mut early = Renderer::new(&dir, Settings::default()).unwrap();
            assert!(early.render_block(m - 30_000, &mut other).unwrap());
            for (i, k) in (m - 300..m).enumerate() {
                assert!(early.render_block(k, &mut other).unwrap());
                assert!(other == before[i], "UTC{offset:+}, {what} midnight: block {k} differs");
            }
        }
        // The day's hard item starts exactly at local midnight, the day before cut there.
        let mut r = Renderer::new(&dir, Settings::default()).unwrap();
        let day = FIRST + Duration::days(2);
        assert_eq!(r.sounding(local), vec![(day, "s0000".to_string())], "UTC{offset:+}");
        let last = r.sounding(local - 1);
        assert!(last.iter().all(|(d, _)| *d == day.previous_day().unwrap()) && !last.is_empty(), "UTC{offset:+}: {last:?}");
    }
}
