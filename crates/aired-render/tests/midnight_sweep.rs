//! The planner over days and time zones: a sweep.
//!
//! Hand-made rules for "which logs does a frame read, and what happens at a UTC midnight"
//! have each been right for one half of the world and wrong for the other. So this does not
//! test one shape: for every whole-hour UTC offset from −12 to +14, a set of half- and
//! quarter-hour offsets, and zones whose offset changes by an hour on one of the judged days
//! (a daylight-saving change, both ways), and for each of several log shapes over fourteen
//! consecutive local dates, it checks, across every UTC midnight and every local midnight of
//! the four judged days:
//!
//! 1. every hard item starts exactly at its time: the stretch before it ends there (nothing
//!    runs on through it) and the hard item's own stretch starts there, from the beginning of
//!    its file (it is not joined part-way). A log with no hard item at all is started at its
//!    first item's time as if that item were hard, so its first item is checked the same way;
//! 2. nothing on air is cut or jumped at a UTC midnight, nor at a local midnight where no
//!    hard item is due: the item on air in the last frame before is the same item, placed at
//!    the same frame, in the first frame after;
//! 3. a planner made fresh just after the midnight, and one whose cache was dropped, give the
//!    same answers as one that was asked its way through the days, around the midnight.
//!
//! A second sweep (`publish_*`) hands the next day's log in while a day is on air, at several
//! moments, and checks that its first hard item still starts on time, that nothing before the
//! version's `from_block` changes, that no item is jumped, and that planners agree.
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
/// The date whose length is 23 or 25 hours in a zone with a daylight-saving change.
const DST_DAY: i64 = 11;
/// How far a day's log runs over its day.
const OVER_S: i64 = 40;
/// How far short of its day an under-running log ends (fill bridges the rest).
const UNDER_S: i64 = 300;
/// The "hour" file is 37 s short of an hour, so that no item of a day begins or ends on a
/// whole, half or quarter hour but the first: a UTC midnight then falls inside an item,
/// never between two.
const HOUR_FILE_S: u64 = 3_563;

/// A time zone: minutes east of UTC, and for a zone with a daylight-saving change the
/// minutes added from the date after `DST_DAY` on (so that day is an hour short or long).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Zone {
    base_min: i64,
    dst_min: i64,
}

impl Zone {
    const fn fixed(base_min: i64) -> Zone {
        Zone { base_min, dst_min: 0 }
    }

    fn offset_min(self, day: i64) -> i64 {
        self.base_min + if day > DST_DAY { self.dst_min } else { 0 }
    }

    /// Local midnight of the date `day` days after `FIRST`, as a UTC instant.
    fn midnight(self, day: i64) -> OffsetDateTime {
        (FIRST + Duration::days(day)).midnight().assume_utc() - Duration::minutes(self.offset_min(day))
    }

    /// The length of that local date in seconds (24 hours, or 23 or 25).
    fn day_len(self, day: i64) -> i64 {
        (self.midnight(day + 1) - self.midnight(day)).whole_seconds()
    }

    fn name(self) -> String {
        let (h, m) = (self.base_min.abs() / 60, self.base_min.abs() % 60);
        let sign = if self.base_min < 0 { '-' } else { '+' };
        let dst = match self.dst_min {
            0 => String::new(),
            d => format!(" (clocks {} an hour)", if d > 0 { "forward" } else { "back" }),
        };
        format!("UTC{sign}{h}:{m:02}{dst}")
    }
}

/// Every zone swept: the 27 whole hours, the half and quarter hours in use (Newfoundland,
/// India, Nepal, central Australia, Chatham), and six with a daylight-saving change.
fn zones() -> Vec<Zone> {
    let mut out: Vec<Zone> = (-12..=14).map(|h| Zone::fixed(h * 60)).collect();
    out.extend([-210, 330, 345, 570, 765].map(Zone::fixed));
    out.extend([(-300, 60), (60, 60), (600, 60), (-240, -60), (120, -60), (-210, 60)].map(|(base_min, dst_min)| Zone { base_min, dst_min }));
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape_ {
    /// One hard item, the first of each log, at local midnight; untimed items after it that
    /// run 40 s over the day (what `import-playlist` makes).
    FirstItemHard,
    /// A hard item every hour, each followed by an untimed item that runs 40 s over the hour.
    Hourly,
    /// One hard item a day, at this local hour; untimed items before and after it.
    OneHardAt(u8),
    /// As `FirstItemHard`, with no log at all for one date: fill bridges the day.
    MissingDay,
    /// No hard item at all; each day runs 40 s over.
    NoHard,
    /// As `FirstItemHard`, each day five minutes short: fill bridges to the next day.
    UnderRun,
    /// No hard item at all, each day five minutes short.
    NoHardUnderRun,
}

impl Shape_ {
    fn under(self) -> bool {
        matches!(self, Shape_::UnderRun | Shape_::NoHardUnderRun)
    }
}

fn frame(t: OffsetDateTime) -> u64 {
    (t.unix_timestamp_nanos() as u128 * u128::from(FPS) / 1_000_000_000) as u64
}

/// Local midnight of local date `d` at UTC offset `offset_h` hours, as a UTC instant.
fn local_midnight_h(d: Date, offset_h: i64) -> OffsetDateTime {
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

/// The seconds of the file that ends a day of `day_len` seconds, `over` seconds over it
/// (negative: short of it).
fn last_file_s(day_len: i64, over: i64) -> u64 {
    let hours = day_len / 3_600 - 1;
    (day_len + over - hours * HOUR_FILE_S as i64 - 5 * 600) as u64
}

/// The log of the date `day` days after `FIRST`: items from local midnight for the whole
/// local day, plus 40 s (or less five minutes).
fn log_of(shape: Shape_, zone: Zone, day: i64) -> Log {
    let t0 = zone.midnight(day);
    let len = zone.day_len(day);
    let hours = len / 3_600;
    let mut items = Vec::new();
    match shape {
        Shape_::Hourly => {
            for h in 0..hours {
                let th = t0 + Duration::hours(h);
                items.push(item(format!("h{h:02}"), "music/m29.wav", th, Timing::Hard));
                items.push(item(format!("h{h:02}n"), "music/m31over.wav", th + Duration::minutes(29), Timing::None));
            }
        }
        _ => {
            let hard_at = match shape {
                Shape_::FirstItemHard | Shape_::MissingDay | Shape_::UnderRun => Some(0),
                Shape_::OneHardAt(h) => Some(i64::from(h)),
                _ => None,
            };
            for h in 0..hours - 1 {
                let timing = if hard_at == Some(h) { Timing::Hard } else { Timing::None };
                items.push(item(format!("i{h:02}"), "music/hour.wav", t0 + Duration::hours(h), timing));
            }
            let t = t0 + Duration::hours(hours - 1);
            for k in 0..5i64 {
                items.push(item(format!("m{k}"), "music/m10.wav", t + Duration::minutes(10 * k), Timing::None));
            }
            let over = if shape.under() { -UNDER_S } else { OVER_S };
            let last = format!("music/last{}.wav", last_file_s(len, over));
            items.push(item("last".into(), &last, t + Duration::minutes(50), Timing::None));
        }
    }
    Log { station: "sweep".into(), date: FIRST + Duration::days(day), items }
}

/// The items of `log` that start a stretch at their time: its hard items, or, when it has
/// none, its first item.
fn hard_items(log: &Log) -> Vec<(String, Date, OffsetDateTime)> {
    let real: Vec<_> = log.items.iter().filter(|x| x.timing == Timing::Hard).collect();
    let all = if real.is_empty() { log.items.iter().take(1).collect() } else { real };
    all.into_iter().map(|x| (x.id.clone(), log.date, x.time)).collect()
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
        let mut rows: Vec<(String, u64)> = [
            ("music/hour.wav", HOUR_FILE_S),
            ("music/m10.wav", 600),
            // (Not on a half or quarter hour: a UTC midnight in such a zone falls inside an item.)
            ("music/m29.wav", 1_741),
            ("music/m31over.wav", 3_600 - 1_741 + OVER_S as u64),
            ("fill/f600.wav", 600),
            ("fill/f60.wav", 60),
            ("fill/f7.wav", 7),
            ("fill/f1.wav", 1),
        ]
        .map(|(p, s)| (p.to_string(), s))
        .to_vec();
        for len in [82_800, 86_400, 90_000] {
            for over in [OVER_S, -UNDER_S] {
                let s = last_file_s(len, over);
                rows.push((format!("music/last{s}.wav"), s));
            }
        }
        for (i, (path, seconds)) in rows.iter().enumerate() {
            ix.commit(&row(path, *seconds), Some(EARLY_NS + i as u64)).unwrap();
        }
        Lib { _tmp: tmp, dir }
    }

    /// Publishes the logs of `shape` in `zone` for the first `days` dates (replacing whatever
    /// was published).
    fn publish(&self, shape: Shape_, zone: Zone, days: i64) {
        let state = self.dir.join("state");
        let _ = fs::remove_dir_all(&state);
        for i in 0..days {
            if shape == Shape_::MissingDay && i == MISSING {
                continue;
            }
            publish(&state, &log_of(shape, zone, i), 0).unwrap();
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
    /// Checks that failed, in words.
    failures: Vec<String>,
    utc_midnights: u32,
    local_midnights: u32,
    hard_items: u32,
}

/// Check 1 for one hard item (`id` of log `d`, due at `t`), into `failures`.
///
/// `known_before`: the item's version was in force before its block, so the stretch before it
/// was planned to end there. (A version in force only from the item's own block cuts what is
/// on air there without a fade, and there may be nothing on air before it.)
fn check_hard_start(p: &mut Planner, id: &str, d: Date, t: OffsetDateTime, known_before: bool, failures: &mut Vec<String>) {
    let hf = frame(t);
    match p.stretch_at_frame(hf).unwrap() {
        Some(tl) => {
            let first = tl.placed.iter().find(|x| x.item_id == *id && x.log_date == d);
            if tl.from_frame != hf || !first.is_some_and(|x| x.start_frame == hf && x.file_from == 0) {
                failures.push(format!("hard item {id} of {d} ({t}) does not start a stretch at its time: stretch from {}, placed {first:?}", tl.from_frame));
            }
        }
        None => failures.push(format!("nothing on air at hard item {id} of {d} ({t})")),
    }
    match p.stretch_holding(hf).unwrap() {
        Some(s) if s.from_frame == hf => {}
        other => failures.push(format!("hard item {id} of {d} ({t}) is joined part-way: {:?}", other.map(|s| s.from_frame))),
    }
    match p.stretch_holding(hf - 1).unwrap() {
        Some(s) if s.to_frame == hf && (!known_before || (s.timeline.to_frame == hf && s.timeline.placed.iter().all(|x| x.end_frame() <= hf))) => {}
        Some(s) => failures.push(format!(
            "the stretch before hard item {id} of {d} ({t}) runs on through it, to frame {} (planned to {}, {} s late)",
            s.to_frame,
            s.timeline.to_frame,
            (s.timeline.to_frame.saturating_sub(hf)) / FPS
        )),
        None if !known_before => {}
        // Allowed only where the logs leave nothing before it; they never do here.
        None => failures.push(format!("nothing on air just before hard item {id} of {d} ({t})")),
    }
}

/// Runs the checks for one shape in one zone.
fn check(lib: &Lib, shape: Shape_, zone: Zone) -> Seen {
    lib.publish(shape, zone, DAYS);
    let mut seen = Seen::default();
    let from = zone.midnight(JUDGED_FROM);
    let to = zone.midnight(JUDGED_TO);
    let hards: Vec<(String, Date, OffsetDateTime)> = (0..DAYS)
        .filter(|i| !(shape == Shape_::MissingDay && *i == MISSING))
        .flat_map(|i| hard_items(&log_of(shape, zone, i)))
        .filter(|(_, _, t)| *t > from && *t <= to)
        .collect();
    let is_hard_time = |t: OffsetDateTime| hards.iter().any(|(_, _, h)| *h == t);
    let utc_midnights: Vec<OffsetDateTime> =
        (0..=DAYS + 1).map(|i| (FIRST + Duration::days(i)).midnight().assume_utc()).filter(|t| *t > from && *t < to).collect();
    let local_midnights: Vec<OffsetDateTime> =
        (JUDGED_FROM + 1..JUDGED_TO).map(|i| zone.midnight(i)).filter(|t| !utc_midnights.contains(t)).collect();

    // The planner that runs through: asked in order of time, every 30 minutes and around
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
    for (id, d, t) in &hards {
        seen.hard_items += 1;
        check_hard_start(&mut ran, id, *d, *t, true, &mut seen.failures);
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
            let which = if utc { "UTC" } else { "local" };
            seen.failures.push(format!("at the {which} midnight {m}: on air before {a:?}, after {b:?}"));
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
fn assert_clean(shape: Shape_) {
    let lib = Lib::new();
    let mut failed = Vec::new();
    for zone in zones() {
        let seen = check(&lib, shape, zone);
        eprintln!(
            "SWEEP {shape:?} {}: {} ({} hard starts, {} UTC midnights, {} local midnights)",
            zone.name(),
            if seen.failures.is_empty() { "pass" } else { "FAIL" },
            seen.hard_items,
            seen.utc_midnights,
            seen.local_midnights,
        );
        for f in seen.failures.iter().take(3) {
            eprintln!("    {f}");
        }
        if !seen.failures.is_empty() {
            failed.push(zone.name());
        }
    }
    assert!(failed.is_empty(), "{shape:?} fails in {failed:?} (see the SWEEP lines)");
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

/// Logs with no hard item at all: each is started at its first item's time, as if that item
/// were hard, so the station plays on across every UTC and local midnight like any other.
#[test]
fn no_hard_item_at_all_every_zone() {
    assert_clean(Shape_::NoHard);
}

#[test]
fn an_under_running_day_every_zone() {
    assert_clean(Shape_::UnderRun);
}

#[test]
fn an_under_running_day_with_no_hard_item_every_zone() {
    assert_clean(Shape_::NoHardUnderRun);
}

// --- a log handed in while the day before it is on air --------------------------------------

/// The day on air when the next day's log is handed in.
const ON_AIR_DAY: i64 = 10;

/// When the next day's log is published, relative to its first hard item at time H.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum When {
    /// In force from 23 hours before H.
    Early,
    /// From 12 hours before.
    MidDay,
    /// From one minute before.
    MinuteBefore,
    /// From 20 ms before: inside the fade that ends the day.
    InsideTheFade,
    /// From the block of H itself.
    AtIt,
    /// From 200 ms after H: the log was handed in with H already inside the look-ahead, so
    /// H's audio was rendered before the version could be in force.
    TooLate,
}

impl When {
    fn from_block(self, h: OffsetDateTime) -> u64 {
        let hb = frame(h) / FPB;
        match self {
            When::Early => hb - 23 * 360_000,
            When::MidDay => hb - 12 * 360_000,
            When::MinuteBefore => hb - 6_000,
            When::InsideTheFade => hb - 2,
            When::AtIt => hb,
            When::TooLate => hb + 20,
        }
    }
}

/// Everything sounding at `f` as the renderer mixes it: (item, date, file, the frame it was
/// placed at, the first file frame, the gain's bits, and how far into its fade-out `f` is).
type Sounding = Vec<(String, Date, String, u64, u64, u32, Option<(u64, u32)>)>;

fn sounding(p: &mut Planner, f: u64) -> Sounding {
    let Some(st) = p.stretch_holding(f).unwrap() else { return Vec::new() };
    let mut out: Sounding = st
        .timeline
        .placed
        .iter()
        .filter(|x| x.start_frame <= f && f < x.end_frame())
        .map(|x| {
            let fade = x.fade_out.filter(|(at, _)| f >= *at).map(|(at, len)| (f - at, len));
            (x.item_id.clone(), x.log_date, x.store_file.clone(), x.start_frame, x.file_from, x.gain.to_bits(), fade)
        })
        .collect();
    out.sort();
    out
}

/// Hands the log of the day after `ON_AIR_DAY` in at `when`; returns what failed.
fn check_publish(lib: &Lib, shape: Shape_, zone: Zone, when: When) -> Vec<String> {
    let mut failures = Vec::new();
    lib.publish(shape, zone, ON_AIR_DAY + 1);
    let next = log_of(shape, zone, ON_AIR_DAY + 1);
    let (hard_id, hard_date, h) = hard_items(&next).remove(0);
    let midnight = zone.midnight(ON_AIR_DAY + 1);
    let from_block = when.from_block(h);
    let pf = from_block * FPB;
    let hf = frame(h);

    // The frames asked: every 10 minutes from 26 hours before the next local midnight to
    // 3 hours after the hard item, and around the instants that matter.
    let mut frames: Vec<u64> = Vec::new();
    let mut t = midnight - Duration::hours(26);
    while t < h + Duration::hours(3) {
        frames.push(frame(t));
        t += Duration::minutes(10);
    }
    for f in [pf, hf, frame(midnight)] {
        frames.extend([f - 2_400, f - 480, f - 1, f, f + 1, f + 479, f + 480]);
    }
    frames.sort_unstable();
    frames.dedup();

    // A planner on air before the log is handed in: what it said about the frames before
    // the version is in force must stay true (those blocks may have been rendered).
    let mut ran = lib.planner();
    let before: Vec<(u64, Sounding)> = frames.iter().filter(|f| **f < pf).map(|&f| (f, sounding(&mut ran, f))).collect();
    publish(&lib.dir.join("state"), &next, from_block).unwrap();
    assert!(ran.refresh());
    for (f, was) in &before {
        let now = sounding(&mut ran, *f);
        if now != *was {
            failures.push(format!("frame {f} ({} frames before the version is in force) changed: was {was:?}, now {now:?}", pf - f));
            break;
        }
    }
    let mut through = Vec::new();
    for &f in &frames {
        through.push((sounding(&mut ran, f), key(ran.stretch_holding(f).unwrap())));
    }

    // A planner started after, asked first past the publish, and the first with its cache
    // dropped, agree with the one that ran through.
    let mut fresh = lib.planner();
    let _ = fresh.stretch_holding(pf + 1).unwrap();
    ran.drop_cache();
    for (i, &f) in frames.iter().enumerate() {
        let a = (sounding(&mut fresh, f), key(fresh.stretch_holding(f).unwrap()));
        let b = (sounding(&mut ran, f), key(ran.stretch_holding(f).unwrap()));
        let d = |k: &Option<(u64, u64, Arc<aired_render::Timeline>)>| k.as_ref().map(|k| (k.0, k.1, k.2.from_frame, k.2.to_frame));
        if a.0 != b.0 || !same(&a.1, &b.1) {
            failures.push(format!("frame {f} ({:+} from the publish): fresh {:?}, after a dropped cache {:?}", f as i64 - pf as i64, d(&a.1), d(&b.1)));
            break;
        }
        if a.0 != through[i].0 || !same(&a.1, &through[i].1) {
            failures.push(format!("frame {f} ({:+} from the publish): fresh {:?}, ran through {:?}", f as i64 - pf as i64, d(&a.1), d(&through[i].1)));
            break;
        }
    }

    // Nothing is jumped: from the first frame of the version to an hour past the hard item,
    // wherever one stretch hands over to the next, whatever is sounding plays on or ended
    // there by itself, and whatever is new starts from its beginning. (A hard item cuts, and
    // after silence a stretch may be joined part-way; a log handed in too late for its hard
    // item is joined part-way by its nature, and is not judged here.)
    let hard_frames: Vec<u64> =
        (ON_AIR_DAY..=ON_AIR_DAY + 1).flat_map(|i| hard_items(&log_of(shape, zone, i))).map(|x| frame(x.2)).collect();
    let end = frame(h + Duration::hours(1));
    let mut b = pf;
    while b < end && when != When::TooLate {
        if let Some(tl) = ran.stretch_at_frame(b - 1).unwrap().filter(|_| !hard_frames.contains(&b)) {
            let now = sounding(&mut ran, b);
            let was: Vec<_> = tl.placed.iter().filter(|x| x.start_frame < b && b - 1 < x.end_frame()).collect();
            let plays_on = |x: &aired_render::Placed| now.iter().any(|n| (&n.0, n.1, n.3, n.4) == (&x.item_id, x.log_date, x.start_frame, x.file_from));
            let cut = was.iter().find(|x| x.end_frame() > b && !plays_on(x));
            let joined = now.iter().find(|n| n.3 != b && !was.iter().any(|x| (&n.0, n.1, n.3, n.4) == (&x.item_id, x.log_date, x.start_frame, x.file_from)));
            if cut.is_some() || joined.is_some() {
                let s = (b as i64 - hf as i64) / FPS as i64;
                failures.push(format!("a jump at frame {b} ({s:+} s from the hard item): cut off {:?}, joined part-way {:?}", cut.map(|x| &x.item_id), joined.map(|n| &n.0)));
                break;
            }
        }
        b = match ran.stretch_holding(b).unwrap() {
            Some(st) => st.to_frame.max(b + 1),
            None => ran.no_stretch_until(b).unwrap().unwrap_or(b + 1),
        };
    }

    // The hard item starts on time, whenever its log was handed in before it.
    if when != When::TooLate {
        check_hard_start(&mut ran, &hard_id, hard_date, h, when != When::AtIt, &mut failures);
    }
    failures
}

fn assert_publish_clean(shape: Shape_) {
    let lib = Lib::new();
    let zones = [-480, -300, -210, 0, 60, 330, 600, 840].map(Zone::fixed);
    let whens = [When::Early, When::MidDay, When::MinuteBefore, When::InsideTheFade, When::AtIt, When::TooLate];
    let mut failed = Vec::new();
    for zone in zones {
        for when in whens {
            let failures = check_publish(&lib, shape, zone, when);
            eprintln!("PUBLISH {shape:?} {} {when:?}: {}", zone.name(), if failures.is_empty() { "pass" } else { "FAIL" });
            for f in failures.iter().take(3) {
                eprintln!("    {f}");
            }
            if !failures.is_empty() {
                failed.push((zone.name(), when));
            }
        }
    }
    assert!(failed.is_empty(), "{shape:?}: handing the next day's log in fails for {failed:?} (see the PUBLISH lines)");
}

#[test]
fn publish_next_day_first_item_hard() {
    assert_publish_clean(Shape_::FirstItemHard);
}

#[test]
fn publish_next_day_no_hard_item() {
    assert_publish_clean(Shape_::NoHard);
}

#[test]
fn publish_next_day_hard_item_every_hour() {
    assert_publish_clean(Shape_::Hourly);
}

#[test]
fn publish_next_day_one_hard_item_at_18() {
    assert_publish_clean(Shape_::OneHardAt(18));
}

#[test]
fn publish_next_day_under_running() {
    assert_publish_clean(Shape_::UnderRun);
}

#[test]
fn publish_next_day_under_running_no_hard_item() {
    assert_publish_clean(Shape_::NoHardUnderRun);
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
    rendered_blocks_agree(Timing::Hard);
}

/// The same with no hard item at all: each day's first item stands in for one.
#[test]
fn rendered_blocks_agree_across_midnights_with_no_hard_item() {
    rendered_blocks_agree(Timing::None);
}

fn rendered_blocks_agree(first: Timing) {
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
            let t0 = local_midnight_h(d, offset);
            let items = (0..per_day)
                .map(|k| {
                    // Scheduled where the chain puts it, kept inside the day for the log's rules.
                    let t = t0 + Duration::seconds((k * 86_399 / per_day).min(86_399));
                    item(format!("s{k:04}"), if k % 2 == 0 { "music/a.wav" } else { "music/b.wav" }, t, if k == 0 { first } else { Timing::None })
                })
                .collect();
            publish(&state, &Log { station: "sweep".into(), date: d, items }, 0).unwrap();
        }
        let utc_midnight = frame((FIRST + Duration::days(2)).midnight().assume_utc()) / FPB;
        let local = frame(local_midnight_h(FIRST + Duration::days(2), offset)) / FPB;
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
