//! Building the timeline: which item plays from which file frame at which program frame.

use std::fs;
use std::io::Write;

use aired_library::{Index, Row, Status};
use aired_log::{Item, Kind, Log, Segue, Timing};
use aired_media::{Analysis, CueSource, Tags, play_gain};
use aired_render::{
    DropReason, Dropped, FRAMES_PER_BLOCK, Outcome, Settings, Skip, Timeline, append_skip,
    read_skips, segment_containing, segment_for,
};
use tempfile::TempDir;
use time::macros::{date, datetime};
use time::{Date, OffsetDateTime, UtcOffset};

/// Every test file starts its sound 100 ms into the file.
const CUE_IN: u64 = 4_800;
const HARD_FADE: u64 = 50 * 48;
const SKIP_FADE: u64 = 20 * 48;
const DAY: Date = date!(2026 - 06 - 01);
/// Rows added with [`Lib::add`] are effective long before any test's segment.
const EARLY_NS: u64 = 1_767_225_600_000_000_000; // 2026-01-01T00:00:00Z

fn ms(v: u64) -> u64 {
    v * 48
}

fn frame(t: OffsetDateTime) -> u64 {
    (t.unix_timestamp_nanos() as u128 * 48_000 / 1_000_000_000) as u64
}

fn block(t: OffsetDateTime) -> u64 {
    (t.unix_timestamp_nanos() / 10_000_000) as u64
}

fn ns(t: OffsetDateTime) -> u64 {
    t.unix_timestamp_nanos() as u64
}

/// 2026-06-01 at the given UTC time.
fn at(h: u8, m: u8, s: u8) -> OffsetDateTime {
    DAY.with_hms(h, m, s).unwrap().assume_utc()
}

/// Frame of 10:00:00 + `v` ms.
fn t0(v: u64) -> u64 {
    frame(at(10, 0, 0)) + ms(v)
}

/// A real index in a temp dir, filled with hand-made analyses (no audio needed: the timeline
/// never looks at files, only at rows).
struct Lib {
    _tmp: TempDir,
    ix: Index,
    next_eff: u64,
}

impl Lib {
    fn new() -> Lib {
        let tmp = tempfile::tempdir().unwrap();
        let ix = Index::open_rw(tmp.path()).unwrap();
        Lib { _tmp: tmp, ix, next_eff: EARLY_NS }
    }

    fn row(path: &str, adv_ms: u64, tail_ms: u64, loudness: f64, peak: f32, size: u64) -> Row {
        let segue_at = CUE_IN + ms(adv_ms);
        let cue_out = segue_at + ms(tail_ms);
        Row {
            path: path.into(),
            version: 0,
            effective_ns: 0,
            status: Status::Ok,
            size,
            mtime_ns: 1,
            category: path.split_once('/').map_or("", |(c, _)| c).into(),
            analysis: Some(Analysis {
                frames: cue_out + 4_800,
                cue_in: CUE_IN,
                segue_at,
                cue_out,
                intro_end: None,
                cue_source: CueSource::Detected,
                loudness_lufs: loudness,
                peak,
                tags: Tags::default(),
            }),
            // Size stands in for the store file's identity, so a test can tell versions apart.
            store_file: Some(format!("{path}.{size}.wav")),
        }
    }

    /// An ok row whose next item starts `adv_ms` after its cue-in and whose sound runs on
    /// `tail_ms` more, effective long ago.
    fn add(&mut self, path: &str, adv_ms: u64, tail_ms: u64) {
        let eff = self.next_eff;
        self.next_eff += 1;
        self.ix.commit(&Lib::row(path, adv_ms, tail_ms, -20.0, 0.5, 1_000), Some(eff)).unwrap();
    }

    fn add_at(&mut self, path: &str, adv_ms: u64, size: u64, eff_ns: u64) {
        self.ix.commit(&Lib::row(path, adv_ms, 0, -20.0, 0.5, size), Some(eff_ns)).unwrap();
    }

    fn add_loud(&mut self, path: &str, adv_ms: u64, loudness: f64, peak: f32) {
        let eff = self.next_eff;
        self.next_eff += 1;
        self.ix.commit(&Lib::row(path, adv_ms, 0, loudness, peak, 1_000), Some(eff)).unwrap();
    }

    fn reject(&mut self, path: &str) {
        let eff = self.next_eff;
        self.next_eff += 1;
        let row = Row {
            status: Status::Rejected("decode error".into()),
            analysis: None,
            ..Lib::row(path, 1, 0, -20.0, 0.5, 1_000)
        };
        self.ix.commit(&row, Some(eff)).unwrap();
    }
}

fn song(id: &str, audio: &str, time: OffsetDateTime, timing: Timing) -> Item {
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

fn hard(id: &str, audio: &str, time: OffsetDateTime) -> Item {
    song(id, audio, time, Timing::Hard)
}

fn none(id: &str, audio: &str, time: OffsetDateTime) -> Item {
    song(id, audio, time, Timing::None)
}

fn droppable(mut i: Item) -> Item {
    i.droppable = true;
    i
}

fn cut(mut i: Item) -> Item {
    i.segue = Segue::Cut;
    i
}

fn log(date: Date, items: Vec<Item>) -> Log {
    Log { station: "test".into(), date, items }
}

fn render_with(
    b: u64,
    logs: &[Log],
    lib: &Lib,
    skips: &[Skip],
    settings: &Settings,
) -> Option<Timeline> {
    segment_for(b, logs, &lib.ix, skips, settings).unwrap()
}

fn render(b: u64, logs: &[Log], lib: &Lib) -> Option<Timeline> {
    render_with(b, logs, lib, &[], &Settings::default())
}

/// What a timeline plays before frame `at`: every placed item that starts before it, with its
/// file span clipped at `at` and only a fade that starts before it.
#[allow(clippy::type_complexity)]
fn audio_before(
    tl: &Timeline,
    at: u64,
) -> Vec<(String, Date, String, u64, u64, u64, u64, f32, Option<(u64, u32)>)> {
    tl.placed
        .iter()
        .filter(|p| p.start_frame < at)
        .map(|p| {
            let to = p.file_to.min(p.file_from + (at - p.start_frame));
            let fade = p.fade_out.filter(|f| f.0 < at);
            let id = p.item_id.clone();
            let path = p.path.clone();
            (id, p.log_date, path, p.version, p.start_frame, p.file_from, to, p.gain, fade)
        })
        .collect()
}

fn render_skips(b: u64, logs: &[Log], lib: &Lib, skips: &[Skip]) -> Option<Timeline> {
    render_with(b, logs, lib, skips, &Settings::default())
}

/// (item id, start frame) of every placed item.
fn starts(tl: &Timeline) -> Vec<(String, u64)> {
    tl.placed.iter().map(|p| (p.item_id.clone(), p.start_frame)).collect()
}

fn dropped(tl: &Timeline) -> Vec<(String, DropReason)> {
    tl.dropped.iter().map(|d: &Dropped| (d.item_id.clone(), d.reason.clone())).collect()
}

fn s(id: &str, f: u64) -> (String, u64) {
    (id.to_string(), f)
}

#[test]
fn chains_on_segue_points() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 60_000, 2_000);
    lib.add("songs/b.wav", 30_000, 2_000);
    lib.add("songs/c.wav", 210_000, 0);
    lib.add("songs/d.wav", 10_000, 0);
    let logs = [log(DAY, vec![
        hard("A", "songs/a.wav", at(10, 0, 0)),
        none("B", "songs/b.wav", at(10, 1, 0)),
        none("C", "songs/c.wav", at(10, 1, 30)),
        hard("D", "songs/d.wav", at(10, 5, 0)),
    ])];
    let tl = render(block(at(10, 1, 0)), &logs, &lib).unwrap();
    assert_eq!(starts(&tl), vec![s("A", t0(0)), s("B", t0(60_000)), s("C", t0(90_000))]);
    let spans: Vec<_> = tl.placed.iter().map(|p| (p.file_from, p.file_to, p.fade_out)).collect();
    assert_eq!(spans, vec![
        (CUE_IN, CUE_IN + ms(62_000), None),
        (CUE_IN, CUE_IN + ms(32_000), None),
        (CUE_IN, CUE_IN + ms(210_000), None),
    ]);
    assert!(tl.placed.iter().all(|p| p.outcome == Outcome::AsScheduled));
    assert_eq!(tl.placed[1].path, "songs/b.wav");
    assert_eq!(tl.placed[1].log_date, DAY);
    assert_eq!((tl.placed[1].version, tl.placed[1].store_file.as_str()), (1, "songs/b.wav.1000.wav"));
    assert!(tl.dropped.is_empty());
    assert_eq!((tl.from_frame, tl.to_frame), (t0(0), t0(300_000)));
}

#[test]
fn cut_segue_waits_for_cue_out() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 60_000, 2_000);
    lib.add("songs/b.wav", 238_000, 0);
    let logs = [log(DAY, vec![
        cut(hard("A", "songs/a.wav", at(10, 0, 0))),
        none("B", "songs/b.wav", at(10, 1, 0)),
        hard("D", "songs/b.wav", at(10, 5, 0)),
    ])];
    let tl = render(block(at(10, 0, 0)), &logs, &lib).unwrap();
    assert_eq!(starts(&tl), vec![s("A", t0(0)), s("B", t0(62_000))]);
    assert_eq!(tl.placed[1].fade_out, None);
    assert_eq!(tl.to_frame, t0(300_000));
}

#[test]
fn gain_comes_from_index() {
    let mut lib = Lib::new();
    lib.add_loud("songs/quiet.wav", 100_000, -26.0, 0.25);
    lib.add_loud("songs/loud.wav", 200_000, -10.0, 0.95);
    let logs = [log(DAY, vec![
        hard("A", "songs/quiet.wav", at(10, 0, 0)),
        none("B", "songs/loud.wav", at(10, 1, 0)),
        hard("C", "songs/quiet.wav", at(10, 5, 0)),
    ])];
    let tl = render(block(at(10, 0, 0)), &logs, &lib).unwrap();
    assert_eq!(tl.placed[0].gain, play_gain(-26.0, 0.25, -18.0));
    assert_eq!(tl.placed[1].gain, play_gain(-10.0, 0.95, -18.0));
    assert!(tl.placed[0].gain > 1.0 && tl.placed[1].gain < 1.0);
    let quieter = Settings { target_lufs: -23.0, ..Settings::default() };
    let tl = render_with(block(at(10, 0, 0)), &logs, &lib, &[], &quieter).unwrap();
    assert_eq!(tl.placed[0].gain, play_gain(-26.0, 0.25, -23.0));
}

#[test]
fn drops_droppable_items_latest_first_to_land() {
    let mut lib = Lib::new();
    for p in ["a", "b", "c", "d", "e", "f"] {
        lib.add(&format!("songs/{p}.wav"), 60_000, 0);
    }
    let logs = [log(DAY, vec![
        hard("A", "songs/a.wav", at(10, 0, 0)),
        droppable(none("B", "songs/b.wav", at(10, 0, 30))),
        none("C", "songs/c.wav", at(10, 0, 40)),
        droppable(none("D", "songs/d.wav", at(10, 0, 50))),
        droppable(none("E", "songs/e.wav", at(10, 0, 55))),
        none("F", "songs/f.wav", at(10, 0, 58)),
        hard("G", "songs/a.wav", at(10, 4, 0)),
    ])];
    let tl = render(block(at(10, 2, 0)), &logs, &lib).unwrap();
    assert_eq!(starts(&tl), vec![
        s("A", t0(0)),
        s("B", t0(60_000)),
        s("C", t0(120_000)),
        s("F", t0(180_000)),
    ]);
    assert_eq!(dropped(&tl), vec![
        ("D".into(), DropReason::Droppable),
        ("E".into(), DropReason::Droppable),
    ]);
    assert!(tl.placed.iter().all(|p| p.fade_out.is_none()));
    assert_eq!(tl.to_frame, t0(240_000));
}

#[test]
fn adds_best_fitting_fill_to_land() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 200_000, 0);
    let fills =
        [("f30", 30_000), ("f40", 40_000), ("f45", 45_000), ("f60", 60_000), ("f120", 120_000)];
    for (p, len) in fills {
        lib.add(&format!("fill/{p}.wav"), len, 0);
    }
    let logs = [log(DAY, vec![
        hard("A", "songs/a.wav", at(10, 0, 0)),
        hard("B", "songs/a.wav", at(10, 5, 0)),
    ])];
    let tl = render(block(at(10, 0, 0)), &logs, &lib).unwrap();
    assert_eq!(starts(&tl), vec![
        s("A", t0(0)),
        s("A+fill1", t0(200_000)),
        s("A+fill2", t0(260_000)),
    ]);
    let paths: Vec<_> = tl.placed.iter().map(|p| p.path.as_str()).collect();
    assert_eq!(paths, ["songs/a.wav", "fill/f60.wav", "fill/f40.wav"]);
    assert_eq!(tl.placed[1].outcome, Outcome::Fill);
    assert_eq!(tl.placed[2].outcome, Outcome::Fill);
    assert_eq!(tl.placed[2].log_date, DAY);
    assert!(tl.placed.iter().all(|p| p.fade_out.is_none()));
    assert_eq!(tl.to_frame, t0(300_000));
}

#[test]
fn fill_choice_is_stable_across_calls_and_start_blocks() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 200_000, 0);
    for p in ["x", "y", "z"] {
        lib.add(&format!("fill/{p}.wav"), 20_000, 0);
    }
    let logs = [log(DAY, vec![
        hard("A", "songs/a.wav", at(10, 0, 0)),
        hard("B", "songs/a.wav", at(10, 5, 0)),
    ])];
    let first = render(block(at(10, 0, 0)), &logs, &lib).unwrap();
    let fills: Vec<_> = first.placed[1..].iter().map(|p| p.path.clone()).collect();
    assert_eq!(fills.len(), 5);
    let order = ["fill/x.wav", "fill/y.wav", "fill/z.wav"];
    for pair in fills.windows(2) {
        assert_ne!(pair[0], pair[1], "the same fill twice running");
        // Equal lengths: each pick is the next file after the previous one, in path order.
        let i = order.iter().position(|p| *p == pair[0]).unwrap();
        assert_eq!(pair[1], order[(i + 1) % 3]);
    }
    let mut b = block(at(10, 0, 0));
    while b < block(at(10, 5, 0)) {
        assert_eq!(render(b, &logs, &lib).unwrap(), first, "block {b}");
        b += 6_000;
    }
    assert_eq!(render(block(at(10, 4, 59)), &logs, &lib).unwrap(), first);
    assert_eq!(render(block(at(10, 0, 0)), &logs, &lib).unwrap(), first);
}

#[test]
fn final_fill_is_cut_at_hard_time() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 250_000, 0);
    lib.add("fill/long.wav", 80_000, 0);
    let logs = [log(DAY, vec![
        hard("A", "songs/a.wav", at(10, 0, 0)),
        hard("B", "songs/a.wav", at(10, 5, 0)),
    ])];
    let tl = render(block(at(10, 0, 0)), &logs, &lib).unwrap();
    assert_eq!(starts(&tl), vec![s("A", t0(0)), s("A+fill1", t0(250_000))]);
    let f = &tl.placed[1];
    assert_eq!(f.path, "fill/long.wav");
    assert_eq!((f.file_from, f.file_to), (CUE_IN, CUE_IN + ms(50_000)));
    assert_eq!(f.fade_out, Some((t0(300_000) - HARD_FADE, HARD_FADE as u32)));
    assert_eq!(f.outcome, Outcome::Cut);
    assert_eq!(tl.to_frame, t0(300_000));
}

#[test]
fn hard_event_cuts_both_overlapping_items() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 200_000, 0);
    lib.add("songs/b.wav", 99_000, 10_000);
    lib.add("songs/c.wav", 1_000, 10_000);
    let logs = [log(DAY, vec![
        hard("A", "songs/a.wav", at(10, 0, 0)),
        none("B", "songs/b.wav", at(10, 3, 0)),
        none("C", "songs/c.wav", at(10, 4, 0)),
        hard("D", "songs/a.wav", at(10, 5, 0)),
    ])];
    let tl = render(block(at(10, 0, 0)), &logs, &lib).unwrap();
    assert_eq!(starts(&tl), vec![s("A", t0(0)), s("B", t0(200_000)), s("C", t0(299_000))]);
    let h = t0(300_000);
    let fade = Some((h - HARD_FADE, HARD_FADE as u32));
    assert_eq!((tl.placed[0].file_to, tl.placed[0].fade_out), (CUE_IN + ms(200_000), None));
    assert_eq!((tl.placed[1].file_to, tl.placed[1].fade_out), (CUE_IN + ms(100_000), fade));
    assert_eq!((tl.placed[2].file_to, tl.placed[2].fade_out), (CUE_IN + ms(1_000), fade));
    assert_eq!(tl.placed[0].outcome, Outcome::AsScheduled);
    assert_eq!(tl.placed[1].outcome, Outcome::Cut);
    assert_eq!(tl.placed[2].outcome, Outcome::Cut);
    assert_eq!(tl.to_frame, h);
}

#[test]
fn overrun_within_tolerance_is_only_faded() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 200_000, 0);
    lib.add("songs/b.wav", 101_000, 0);
    let logs = [log(DAY, vec![
        hard("A", "songs/a.wav", at(10, 0, 0)),
        droppable(none("B", "songs/b.wav", at(10, 3, 0))),
        hard("D", "songs/a.wav", at(10, 5, 0)),
    ])];
    let tl = render(block(at(10, 0, 0)), &logs, &lib).unwrap();
    assert!(tl.dropped.is_empty());
    assert_eq!(starts(&tl), vec![s("A", t0(0)), s("B", t0(200_000))]);
    let b = &tl.placed[1];
    assert_eq!(b.file_to, CUE_IN + ms(100_000));
    assert_eq!(b.fade_out, Some((t0(300_000) - HARD_FADE, HARD_FADE as u32)));
    assert_eq!(b.outcome, Outcome::Cut);
}

#[test]
fn soft_item_waits_for_its_time_with_fill() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 100_000, 0);
    lib.add("songs/a119.wav", 119_000, 0);
    lib.add("songs/s.wav", 180_000, 0);
    lib.add("fill/x.wav", 20_000, 0);
    let logs = [log(DAY, vec![
        hard("A", "songs/a.wav", at(10, 0, 0)),
        song("S", "songs/s.wav", at(10, 2, 0), Timing::Soft),
        hard("B", "songs/a.wav", at(10, 5, 0)),
    ])];
    let tl = render(block(at(10, 0, 0)), &logs, &lib).unwrap();
    assert_eq!(starts(&tl), vec![s("A", t0(0)), s("A+fill1", t0(100_000)), s("S", t0(120_000))]);
    assert_eq!(tl.placed[1].outcome, Outcome::Fill);
    assert_eq!(tl.placed[2].outcome, Outcome::AsScheduled);

    // One second early is within tolerance: no fill, and the soft item still waits.
    let logs = [log(DAY, vec![
        hard("A", "songs/a119.wav", at(10, 0, 0)),
        song("S", "songs/s.wav", at(10, 2, 0), Timing::Soft),
        hard("B", "songs/a.wav", at(10, 5, 0)),
    ])];
    let tl = render(block(at(10, 0, 0)), &logs, &lib).unwrap();
    assert_eq!(starts(&tl), vec![s("A", t0(0)), s("S", t0(120_000))]);
}

#[test]
fn soft_item_late_drops_items_before_it() {
    let mut lib = Lib::new();
    for p in ["a", "b", "c", "d"] {
        lib.add(&format!("songs/{p}.wav"), 60_000, 0);
    }
    lib.add("songs/s.wav", 120_000, 0);
    let logs = [log(DAY, vec![
        hard("A", "songs/a.wav", at(10, 0, 0)),
        none("B", "songs/b.wav", at(10, 1, 0)),
        none("C", "songs/c.wav", at(10, 1, 10)),
        none("D", "songs/d.wav", at(10, 1, 20)),
        song("S", "songs/s.wav", at(10, 2, 10), Timing::Soft),
        hard("H", "songs/a.wav", at(10, 5, 0)),
    ])];
    let tl = render(block(at(10, 0, 0)), &logs, &lib).unwrap();
    assert_eq!(starts(&tl), vec![
        s("A", t0(0)),
        s("B", t0(60_000)),
        s("C", t0(120_000)),
        s("S", t0(180_000)),
    ]);
    assert_eq!(dropped(&tl), vec![("D".into(), DropReason::SoftOverrun)]);
    assert_eq!(tl.to_frame, t0(300_000));
}

#[test]
fn missing_file_gets_standin() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 100_000, 0);
    lib.add("songs/c.wav", 150_000, 0);
    lib.add("fill/x.wav", 50_000, 0);
    lib.reject("songs/bad.wav");
    let logs = [log(DAY, vec![
        hard("A", "songs/a.wav", at(10, 0, 0)),
        none("B", "songs/missing.wav", at(10, 1, 0)),
        none("C", "songs/c.wav", at(10, 2, 0)),
        hard("D", "songs/a.wav", at(10, 5, 0)),
        none("E", "songs/bad.wav", at(10, 5, 1)),
        none("F", "songs/a.wav", at(10, 5, 2)),
        hard("G", "songs/a.wav", at(10, 9, 10)),
    ])];
    let tl = render(block(at(10, 0, 0)), &logs, &lib).unwrap();
    assert_eq!(starts(&tl), vec![s("A", t0(0)), s("B", t0(100_000)), s("C", t0(150_000))]);
    let b = &tl.placed[1];
    assert_eq!(b.path, "fill/x.wav");
    assert_eq!(b.outcome, Outcome::StandIn { for_item: "B".into() });
    assert!(tl.dropped.is_empty());
    // A rejected row is missing too.
    let tl = render(block(at(10, 5, 0)), &logs, &lib).unwrap();
    assert_eq!(tl.placed[1].item_id, "E");
    assert_eq!(tl.placed[1].outcome, Outcome::StandIn { for_item: "E".into() });
}

#[test]
fn ok_row_without_a_store_file_is_not_playable() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 100_000, 0);
    lib.add("fill/x.wav", 50_000, 0);
    let mut odd = Lib::row("songs/odd.wav", 60_000, 0, -20.0, 0.5, 1_000);
    odd.store_file = None;
    lib.ix.commit(&odd, Some(EARLY_NS + 5)).unwrap();
    let logs = [log(DAY, vec![
        hard("A", "songs/a.wav", at(10, 0, 0)),
        none("B", "songs/odd.wav", at(10, 1, 0)),
        hard("C", "songs/a.wav", at(10, 5, 0)),
    ])];
    let tl = render(block(at(10, 0, 0)), &logs, &lib).unwrap();
    assert_eq!(tl.placed[1].path, "fill/x.wav");
    assert_eq!(tl.placed[1].outcome, Outcome::StandIn { for_item: "B".into() });
}

#[test]
fn missing_hard_item_plays_standin_on_time() {
    let mut lib = Lib::new();
    lib.add("songs/b.wav", 199_993, 0);
    lib.add("fill/x.wav", 100_000, 0);
    // 7 ms past the second: the scheduled frame is not a whole number of blocks.
    let a_time = datetime!(2026-06-01 10:00:00.007 UTC);
    let logs = [log(DAY, vec![
        hard("A", "songs/gone.wav", a_time),
        none("B", "songs/b.wav", at(10, 1, 0)),
        hard("C", "songs/b.wav", at(10, 5, 0)),
    ])];
    let tl = render(block(at(10, 0, 0)), &logs, &lib).unwrap();
    let a = t0(0) + 336;
    assert_eq!(frame(a_time), a);
    assert_eq!(starts(&tl), vec![s("A", a), s("B", a + ms(100_000))]);
    assert_eq!(tl.placed[0].path, "fill/x.wav");
    assert_eq!(tl.placed[0].outcome, Outcome::StandIn { for_item: "A".into() });
    assert_eq!(tl.placed[0].file_from, CUE_IN);
    assert_eq!(tl.from_frame, a);
    assert_eq!(tl.to_frame, t0(300_000));
    assert!(tl.placed.iter().all(|p| p.fade_out.is_none()));
}

#[test]
fn empty_fill_category_leaves_gap() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 100_000, 0);
    let logs = [log(DAY, vec![
        hard("A", "songs/a.wav", at(10, 0, 0)),
        none("B", "songs/missing.wav", at(10, 1, 0)),
        none("C", "songs/a.wav", at(10, 2, 0)),
        hard("D", "songs/a.wav", at(10, 5, 0)),
    ])];
    let tl = render(block(at(10, 0, 0)), &logs, &lib).unwrap();
    assert_eq!(starts(&tl), vec![s("A", t0(0)), s("C", t0(100_000))]);
    assert_eq!(dropped(&tl), vec![("B".into(), DropReason::Missing)]);
    // C ends at 200 s; 200..300 s is a gap.
    assert_eq!(tl.placed[1].file_to, CUE_IN + ms(100_000));
    assert_eq!(tl.to_frame, t0(300_000));
}

#[test]
fn file_added_less_than_60s_before_is_missing() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 100_000, 0);
    lib.add("fill/x.wav", 50_000, 0);
    let anchor = ns(at(10, 0, 0));
    lib.add_at("songs/at60.wav", 100_000, 1_000, anchor - 60_000_000_000);
    lib.add_at("songs/at59.wav", 50_000, 1_000, anchor - 59_000_000_000);
    let logs = [log(DAY, vec![
        hard("A", "songs/a.wav", at(10, 0, 0)),
        none("B", "songs/at60.wav", at(10, 1, 0)),
        none("C", "songs/at59.wav", at(10, 2, 0)),
        hard("D", "songs/a.wav", at(10, 5, 0)),
    ])];
    let tl = render(block(at(10, 3, 0)), &logs, &lib).unwrap();
    let b = &tl.placed[1];
    assert_eq!((b.item_id.as_str(), b.path.as_str()), ("B", "songs/at60.wav"));
    assert_eq!(tl.placed[1].outcome, Outcome::AsScheduled);
    assert_eq!((tl.placed[2].item_id.as_str(), tl.placed[2].path.as_str()), ("C", "fill/x.wav"));
    assert_eq!(tl.placed[2].outcome, Outcome::StandIn { for_item: "C".into() });
}

#[test]
fn replaced_file_is_standin_until_new_row_effective() {
    let mut lib = Lib::new();
    lib.add("songs/top.wav", 60_000, 0);
    lib.add("fill/x.wav", 100_000, 0);
    lib.add_at("songs/song.wav", 100_000, 1_000, EARLY_NS + 100);
    // The file goes at 10:30 and a new one (2000 bytes) is measured at 11:30.
    lib.ix.mark_removed("songs/song.wav", Some(ns(at(10, 30, 0)))).unwrap();
    lib.add_at("songs/song.wav", 100_000, 2_000, ns(at(11, 30, 0)));
    let logs = [log(DAY, vec![
        hard("H1", "songs/top.wav", at(10, 0, 0)),
        none("B", "songs/song.wav", at(10, 1, 0)),
        hard("H2", "songs/top.wav", at(11, 0, 0)),
        none("C", "songs/song.wav", at(11, 1, 0)),
        hard("H3", "songs/top.wav", at(12, 0, 0)),
        none("D", "songs/song.wav", at(12, 1, 0)),
        hard("H4", "songs/top.wav", at(13, 0, 0)),
    ])];
    // As of 09:59 the old row is the newest: it plays, although the index now says removed.
    let ten = render(block(at(10, 40, 0)), &logs, &lib).unwrap();
    assert_eq!(ten.placed[1].item_id, "B");
    assert_eq!((ten.placed[1].path.as_str(), ten.placed[1].version), ("songs/song.wav", 1));
    assert_eq!(ten.placed[1].outcome, Outcome::AsScheduled);
    // As of 10:59 the newest row is "removed": a stand-in.
    let eleven = render(block(at(11, 0, 0)), &logs, &lib).unwrap();
    assert_eq!(eleven.placed[1].item_id, "C");
    assert_eq!(eleven.placed[1].path, "fill/x.wav");
    assert_eq!(eleven.placed[1].outcome, Outcome::StandIn { for_item: "C".into() });
    // As of 11:59 the new file's row is in effect.
    let twelve = render(block(at(12, 0, 0)), &logs, &lib).unwrap();
    assert_eq!(twelve.placed[1].path, "songs/song.wav");
    assert_eq!((twelve.placed[1].version, twelve.placed[1].store_file.as_str()), (3, "songs/song.wav.2000.wav"));
    assert_eq!(twelve.placed[1].outcome, Outcome::AsScheduled);
}

#[test]
fn command_items_take_no_time() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 100_000, 0);
    lib.add("songs/b.wav", 200_000, 0);
    let mut x = none("X", "", at(10, 1, 40));
    x.kind = Kind::Command;
    x.audio = None;
    x.command = Some("relay 1 on".into());
    let logs = [log(DAY, vec![
        hard("A", "songs/a.wav", at(10, 0, 0)),
        x,
        none("B", "songs/b.wav", at(10, 1, 41)),
        hard("C", "songs/a.wav", at(10, 5, 0)),
    ])];
    let tl = render(block(at(10, 0, 0)), &logs, &lib).unwrap();
    assert_eq!(starts(&tl), vec![s("A", t0(0)), s("B", t0(100_000))]);
    assert!(tl.dropped.is_empty());
    assert_eq!(tl.to_frame, t0(300_000));
}

#[test]
fn segment_crosses_midnight_into_next_log() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 200_000, 0);
    lib.add("songs/b.wav", 100_000, 0);
    lib.add("songs/c.wav", 300_000, 0);
    let day2 = date!(2026 - 06 - 02);
    let logs = [
        log(DAY, vec![
            hard("A", "songs/a.wav", at(23, 55, 0)),
            none("B", "songs/b.wav", at(23, 58, 0)),
        ]),
        log(day2, vec![
            none("C", "songs/c.wav", day2.midnight().assume_utc()),
            hard("D", "songs/a.wav", day2.with_hms(0, 5, 0).unwrap().assume_utc()),
        ]),
    ];
    let before = render(block(at(23, 56, 0)), &logs, &lib).unwrap();
    let after = render(block(day2.with_hms(0, 2, 0).unwrap().assume_utc()), &logs, &lib).unwrap();
    assert_eq!(before, after);
    let midnight = frame(day2.midnight().assume_utc());
    assert_eq!(starts(&before), vec![
        s("A", frame(at(23, 55, 0))),
        s("B", frame(at(23, 55, 0)) + ms(200_000)),
        s("C", midnight),
    ]);
    assert_eq!(before.placed[0].log_date, DAY);
    assert_eq!(before.placed[2].log_date, day2);
    assert_eq!(before.to_frame, midnight + ms(300_000));
}

#[test]
fn no_log_returns_none() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 100_000, 0);
    assert_eq!(render(block(at(10, 0, 0)), &[], &lib), None);
    let logs = [log(DAY, vec![hard("A", "songs/a.wav", at(10, 0, 0))])];
    assert_eq!(render(block(at(9, 59, 59)), &logs, &lib), None);
    assert!(render(block(at(10, 1, 39)), &logs, &lib).is_some());
    // The last item ends at 10:01:40 and nothing follows it.
    assert_eq!(render(block(at(10, 1, 40)), &logs, &lib), None);
}

#[test]
fn no_hard_item_uses_first_item_as_anchor() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 100_000, 0);
    lib.add("songs/b.wav", 50_000, 0);
    // Effective 30 s before the first item: too late for its segment.
    lib.add_at("songs/late.wav", 50_000, 1_000, ns(at(9, 59, 30)));
    let logs = [log(DAY, vec![
        none("A", "songs/a.wav", at(10, 0, 0)),
        none("B", "songs/b.wav", at(10, 0, 30)),
        none("C", "songs/late.wav", at(10, 1, 0)),
    ])];
    let tl = render(block(at(10, 1, 0)), &logs, &lib).unwrap();
    assert_eq!(starts(&tl), vec![s("A", t0(0)), s("B", t0(100_000))]);
    assert_eq!(dropped(&tl), vec![("C".into(), DropReason::Missing)]);
    assert_eq!((tl.from_frame, tl.to_frame), (t0(0), t0(150_000)));
    assert_eq!(render(block(at(10, 0, 0)), &logs, &lib).unwrap(), tl);
}

#[test]
fn skip_ends_item_and_pulls_rest_forward() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 100_000, 0);
    lib.add("fill/x.wav", 50_000, 0);
    let logs = [log(DAY, vec![
        hard("A", "songs/a.wav", at(10, 0, 0)),
        none("B", "songs/a.wav", at(10, 1, 0)),
        none("C", "songs/a.wav", at(10, 2, 0)),
        hard("D", "songs/a.wav", at(10, 5, 0)),
    ])];
    let base = render(block(at(10, 0, 0)), &logs, &lib).unwrap();
    assert_eq!(starts(&base), vec![s("A", t0(0)), s("B", t0(100_000)), s("C", t0(200_000))]);
    let skip = Skip { log_date: DAY, item_id: "B".into(), from_block: block(at(10, 2, 30)) };
    let tl = render_skips(block(at(10, 2, 30)), &logs, &lib, std::slice::from_ref(&skip)).unwrap();
    assert_eq!(starts(&tl), vec![
        s("A", t0(0)),
        s("B", t0(100_000)),
        s("C", t0(150_000)),
        s("C+fill1", t0(250_000)),
    ]);
    let b = &tl.placed[1];
    assert_eq!(b.file_to, CUE_IN + ms(50_000) + SKIP_FADE);
    assert_eq!(b.fade_out, Some((t0(150_000), SKIP_FADE as u32)));
    assert_eq!(b.outcome, Outcome::Cut);
    assert_eq!(tl.to_frame, t0(300_000));
    // The same answer for any block of the segment, before or after the skip.
    assert_eq!(render_skips(block(at(10, 0, 0)), &logs, &lib, &[skip]).unwrap(), tl);

    // What played before the skip is not re-planned: B, dropped to land, stays dropped.
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 60_000, 0);
    lib.add("fill/x.wav", 30_000, 0);
    let logs = [log(DAY, vec![
        hard("A", "songs/a.wav", at(10, 0, 0)),
        droppable(none("B", "songs/a.wav", at(10, 0, 10))),
        none("C", "songs/a.wav", at(10, 0, 20)),
        droppable(none("D", "songs/a.wav", at(10, 0, 30))),
        none("E", "songs/a.wav", at(10, 0, 40)),
        hard("F", "songs/a.wav", at(10, 3, 0)),
    ])];
    let base = render(block(at(10, 0, 0)), &logs, &lib).unwrap();
    assert_eq!(starts(&base), vec![s("A", t0(0)), s("C", t0(60_000)), s("E", t0(120_000))]);
    let skip = Skip { log_date: DAY, item_id: "C".into(), from_block: block(at(10, 1, 30)) };
    let tl = render_skips(block(at(10, 1, 30)), &logs, &lib, &[skip]).unwrap();
    assert_eq!(starts(&tl), vec![
        s("A", t0(0)),
        s("C", t0(60_000)),
        s("E", t0(90_000)),
        s("E+fill1", t0(150_000)),
    ]);
    assert_eq!(dropped(&tl), vec![
        ("B".into(), DropReason::Droppable),
        ("D".into(), DropReason::Droppable),
    ]);
}

#[test]
fn skip_for_other_day_is_ignored() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 100_000, 0);
    lib.add("fill/x.wav", 50_000, 0);
    let logs = [log(DAY, vec![
        hard("A", "songs/a.wav", at(10, 0, 0)),
        none("B", "songs/a.wav", at(10, 1, 0)),
        none("C", "songs/a.wav", at(10, 2, 0)),
        hard("D", "songs/a.wav", at(10, 5, 0)),
    ])];
    let base = render(block(at(10, 0, 0)), &logs, &lib).unwrap();
    let skip = Skip {
        log_date: date!(2026 - 05 - 31),
        item_id: "B".into(),
        from_block: block(at(10, 2, 30)),
    };
    assert_eq!(render_skips(block(at(10, 0, 0)), &logs, &lib, &[skip]).unwrap(), base);
}

#[test]
fn dst_25_hour_day_segments_are_continuous() {
    let mut lib = Lib::new();
    lib.add("songs/hour.wav", 3_600_000, 0);
    // New York, 2026-11-01: clocks go back from 02:00 EDT to 01:00 EST (06:00 UTC).
    let day = date!(2026 - 11 - 01);
    let first = day.with_hms(4, 0, 0).unwrap().assume_utc();
    let edt = UtcOffset::from_hms(-4, 0, 0).unwrap();
    let est = UtcOffset::from_hms(-5, 0, 0).unwrap();
    let items: Vec<Item> = (0..25)
        .map(|h| {
            let utc = first + time::Duration::hours(h);
            let change = day.with_hms(6, 0, 0).unwrap().assume_utc();
            let local = utc.to_offset(if utc < change { edt } else { est });
            hard(&format!("H{h:02}"), "songs/hour.wav", local)
        })
        .collect();
    assert_eq!(items[24].time.date(), day);
    let logs = [log(day, items)];
    let mut b = block(first);
    let mut prev_to = frame(first);
    let mut segments = 0;
    while let Some(tl) = render(b, &logs, &lib) {
        assert_eq!(tl.from_frame, prev_to, "segment {segments} starts where the last one ended");
        assert_eq!(tl.placed.len(), 1);
        assert_eq!(tl.placed[0].start_frame, tl.from_frame);
        prev_to = tl.to_frame;
        b = tl.to_frame / FRAMES_PER_BLOCK;
        segments += 1;
    }
    assert_eq!(segments, 25);
    assert_eq!(prev_to - frame(first), 25 * 3_600 * 48_000);
}

#[test]
fn skips_file_round_trips_and_ignores_bad_lines() {
    let tmp = tempfile::tempdir().unwrap();
    assert!(read_skips(tmp.path()).unwrap().is_empty());
    let a = Skip { log_date: DAY, item_id: "B".into(), from_block: 178_000_000_000 };
    let b = Skip { log_date: date!(2026 - 06 - 02), item_id: "C+fill2".into(), from_block: 5 };
    append_skip(tmp.path(), &a).unwrap();
    let file = tmp.path().join("skips.jsonl");
    let mut f = fs::OpenOptions::new().append(true).open(&file).unwrap();
    f.write_all(b"not json\n").unwrap();
    f.write_all(b"{\"log_date\":\"2026-13-01\",\"item_id\":\"X\",\"from_block\":1}\n").unwrap();
    // A writer that died mid-line: the half line is ignored, and the next append still counts.
    f.write_all(b"{\"log_date\":\"2026-06-01\",\"item_id\":\"Y\",\"fr").unwrap();
    drop(f);
    assert_eq!(read_skips(tmp.path()).unwrap(), vec![a.clone()]);
    append_skip(tmp.path(), &b).unwrap();
    assert_eq!(read_skips(tmp.path()).unwrap(), vec![a, b]);
}

#[test]
fn skip_naming_an_item_that_is_not_placed_changes_nothing() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 60_000, 0);
    let logs = [log(DAY, vec![
        hard("A", "songs/a.wav", at(10, 0, 0)),
        none("P", "songs/a.wav", at(10, 0, 10)),
        none("N1", "songs/a.wav", at(10, 0, 20)),
        none("K", "songs/a.wav", at(10, 0, 30)),
        song("S", "songs/a.wav", at(10, 1, 40), Timing::Soft),
        hard("H", "songs/a.wav", at(10, 3, 0)),
    ])];
    let base = render(block(at(10, 0, 0)), &logs, &lib).unwrap();
    assert_eq!(starts(&base), vec![s("A", t0(0)), s("P", t0(60_000)), s("S", t0(120_000))]);
    assert_eq!(dropped(&base), vec![
        ("N1".into(), DropReason::SoftOverrun),
        ("K".into(), DropReason::SoftOverrun),
    ]);
    // K (and N1) were dropped when S came late: skipping them must not bring N1 back.
    for id in ["K", "N1"] {
        let skip = Skip { log_date: DAY, item_id: id.into(), from_block: block(at(10, 2, 30)) };
        assert_eq!(render_skips(block(at(10, 2, 30)), &logs, &lib, &[skip]).unwrap(), base);
    }
}

#[test]
fn skip_on_fill_item_refills_from_the_skip() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 200_000, 0);
    let fills =
        [("f30", 30_000), ("f40", 40_000), ("f45", 45_000), ("f60", 60_000), ("f120", 120_000)];
    for (p, len) in fills {
        lib.add(&format!("fill/{p}.wav"), len, 0);
    }
    let logs = [log(DAY, vec![
        hard("A", "songs/a.wav", at(10, 0, 0)),
        hard("B", "songs/a.wav", at(10, 5, 0)),
    ])];
    let base = render(block(at(10, 0, 0)), &logs, &lib).unwrap();
    let at_frame = t0(230_000);
    let skip = Skip { log_date: DAY, item_id: "A+fill1".into(), from_block: at_frame / 480 };
    let tl = render_skips(block(at(10, 0, 0)), &logs, &lib, &[skip]).unwrap();
    assert_eq!(audio_before(&tl, at_frame), audio_before(&base, at_frame));
    let f1 = &tl.placed[1];
    assert_eq!((f1.item_id.as_str(), f1.path.as_str()), ("A+fill1", "fill/f60.wav"));
    assert_eq!(f1.file_to, CUE_IN + ms(30_000) + SKIP_FADE);
    assert_eq!(f1.fade_out, Some((at_frame, SKIP_FADE as u32)));
    // 70 s left: f45 (f60 was the last pick), then nothing fits 25 s: the shortest, cut.
    assert_eq!(starts(&tl)[2..], [s("A+fill2", at_frame), s("A+fill3", t0(275_000))]);
    assert_eq!(tl.placed[2].path, "fill/f45.wav");
    assert_eq!(tl.placed[3].path, "fill/f30.wav");
    assert_eq!(tl.placed[3].outcome, Outcome::Cut);
}

#[test]
fn skip_before_item_starts_drops_it() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 100_000, 0);
    lib.add("fill/x.wav", 100_000, 0);
    let logs = [log(DAY, vec![
        hard("A", "songs/a.wav", at(10, 0, 0)),
        none("B", "songs/a.wav", at(10, 1, 0)),
        none("C", "songs/a.wav", at(10, 2, 0)),
        hard("D", "songs/a.wav", at(10, 5, 0)),
    ])];
    let base = render(block(at(10, 0, 0)), &logs, &lib).unwrap();
    let at_frame = t0(150_000);
    let skip = Skip { log_date: DAY, item_id: "C".into(), from_block: at_frame / 480 };
    let tl = render_skips(block(at(10, 0, 0)), &logs, &lib, &[skip]).unwrap();
    assert_eq!(audio_before(&tl, at_frame), audio_before(&base, at_frame));
    assert_eq!(starts(&tl), vec![s("A", t0(0)), s("B", t0(100_000)), s("B+fill1", t0(200_000))]);
    assert_eq!(dropped(&tl), vec![("C".into(), DropReason::Skipped)]);
}

#[test]
fn skip_in_the_tail_cuts_only_the_tail() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 100_000, 0);
    lib.add("songs/b.wav", 100_000, 10_000);
    let logs = [log(DAY, vec![
        hard("A", "songs/a.wav", at(10, 0, 0)),
        none("B", "songs/b.wav", at(10, 1, 0)),
        none("C", "songs/a.wav", at(10, 2, 0)),
        hard("D", "songs/a.wav", at(10, 5, 0)),
    ])];
    let base = render(block(at(10, 0, 0)), &logs, &lib).unwrap();
    let at_frame = t0(205_000);
    let skip = Skip { log_date: DAY, item_id: "B".into(), from_block: at_frame / 480 };
    let tl = render_skips(block(at(10, 0, 0)), &logs, &lib, &[skip]).unwrap();
    assert_eq!(audio_before(&tl, at_frame), audio_before(&base, at_frame));
    assert_eq!(tl.placed[1].file_to, CUE_IN + ms(105_000) + SKIP_FADE);
    assert_eq!(tl.placed[1].fade_out, Some((at_frame, SKIP_FADE as u32)));
    assert_eq!(tl.placed[2], base.placed[2]);
    assert_eq!(tl.placed.len(), base.placed.len());
}

#[test]
fn hard_item_off_block_boundary_splits_segments_at_its_frame() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 300_000, 0);
    let b_time = datetime!(2026-06-01 10:05:00.007 UTC);
    let logs = [log(DAY, vec![
        hard("A", "songs/a.wav", at(10, 0, 0)),
        hard("B", "songs/a.wav", b_time),
    ])];
    let h = frame(b_time);
    assert_eq!(h, t0(300_000) + 336);
    let b = h / FRAMES_PER_BLOCK;
    let before = render(b - 1, &logs, &lib).unwrap();
    let after = render(b, &logs, &lib).unwrap();
    assert_eq!((before.from_frame, before.to_frame), (t0(0), h));
    assert_eq!(after.from_frame, h);
    assert_eq!(after.placed[0].start_frame, h);
    // Every frame belongs to the segment that holds it.
    let set = Settings::default();
    assert_eq!(segment_containing(h - 1, &logs, &lib.ix, &[], &set).unwrap(), Some(before));
    assert_eq!(segment_containing(h, &logs, &lib.ix, &[], &set).unwrap(), Some(after));
}

#[test]
fn hard_items_3ms_apart_each_get_a_segment() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 300_000, 0);
    let t1 = datetime!(2026-06-01 10:05:00.002 UTC);
    let t2 = datetime!(2026-06-01 10:05:00.005 UTC);
    let logs = [log(DAY, vec![
        hard("A", "songs/a.wav", at(10, 0, 0)),
        hard("B", "songs/a.wav", t1),
        hard("C", "songs/a.wav", t2),
    ])];
    let (h1, h2) = (frame(t1), frame(t2));
    assert_eq!(h1 / FRAMES_PER_BLOCK, h2 / FRAMES_PER_BLOCK, "both in one block");
    let b = h2 / FRAMES_PER_BLOCK;
    let set = Settings::default();
    let first = render(b - 1, &logs, &lib).unwrap();
    let last = render(b, &logs, &lib).unwrap();
    let middle = segment_containing(h2 - 1, &logs, &lib.ix, &[], &set).unwrap().unwrap();
    assert_eq!(first.to_frame, h1);
    assert_eq!((middle.from_frame, middle.to_frame), (h1, h2));
    assert_eq!(last.from_frame, h2);
    assert_eq!(segment_containing(h1, &logs, &lib.ix, &[], &set).unwrap(), Some(middle.clone()));
    let bp = &middle.placed[0];
    assert_eq!((bp.item_id.as_str(), bp.start_frame), ("B", h1));
    assert_eq!(bp.file_to, CUE_IN + (h2 - h1));
    assert_eq!(bp.outcome, Outcome::Cut);
}

#[test]
fn overlapping_logs_interleave_by_time() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 60_000, 0);
    let day2 = date!(2026 - 06 - 02);
    // Tomorrow's log starts with a soft item timed before today's last hard item.
    let logs = [
        log(DAY, vec![
            hard("A", "songs/a.wav", at(23, 58, 0)),
            none("B", "songs/a.wav", at(23, 58, 30)),
        ]),
        log(day2, vec![
            song("S", "songs/a.wav", at(23, 57, 0), Timing::Soft),
            hard("H", "songs/a.wav", day2.with_hms(0, 3, 0).unwrap().assume_utc()),
        ]),
    ];
    let a = frame(at(23, 58, 0));
    let tl = render(block(at(23, 58, 30)), &logs, &lib).unwrap();
    assert_eq!(starts(&tl), vec![s("A", a), s("B", a + ms(60_000))]);
    assert!(tl.dropped.is_empty());
    assert_eq!(tl.from_frame, a);
    // S comes first in time: with no hard item before it, it anchors the segment up to A.
    let early = render(block(at(23, 57, 30)), &logs, &lib).unwrap();
    assert_eq!(starts(&early), vec![s("S", frame(at(23, 57, 0)))]);
    assert_eq!((early.placed[0].log_date, early.to_frame), (day2, a));
}

#[test]
fn logs_of_the_same_date_give_the_same_timeline_in_any_order() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 100_000, 0);
    lib.add("songs/b.wav", 50_000, 0);
    let one = log(DAY, vec![hard("A", "songs/a.wav", at(10, 0, 0))]);
    let two = log(DAY, vec![
        hard("B", "songs/b.wav", at(10, 0, 50)),
        none("C", "songs/a.wav", at(10, 1, 0)),
    ]);
    // Only the log with the lower fnv is used.
    let used = if one.fnv() < two.fnv() { one.clone() } else { two.clone() };
    let ab = [one.clone(), two.clone()];
    let ba = [two, one];
    for t in [at(10, 0, 0), at(10, 0, 50), at(10, 1, 0), at(10, 1, 30)] {
        let alone = render(block(t), std::slice::from_ref(&used), &lib);
        assert_eq!(render(block(t), &ab, &lib), alone);
        assert_eq!(render(block(t), &ba, &lib), alone);
    }
}

#[test]
fn standin_choice_does_not_depend_on_closing_item() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 100_000, 0);
    for p in ["x", "y", "z", "w", "v"] {
        lib.add(&format!("fill/{p}.wav"), 50_000, 0);
    }
    let open =
        vec![hard("A", "songs/a.wav", at(10, 0, 0)), none("B", "songs/gone.wav", at(10, 1, 0))];
    let mut closed = open.clone();
    closed.push(hard("C", "songs/a.wav", at(14, 0, 0)));
    let open = render(block(at(10, 0, 0)), &[log(DAY, open)], &lib).unwrap();
    let closed = render(block(at(10, 0, 0)), &[log(DAY, closed)], &lib).unwrap();
    assert_eq!(open.placed[1], closed.placed[1]);
}

#[test]
fn hard_items_out_of_order_across_logs_partition_the_timeline() {
    let mut lib = Lib::new();
    lib.add("songs/a.wav", 100_000, 0);
    lib.add("songs/c.wav", 300_000, 0);
    let day2 = date!(2026 - 06 - 02);
    // Hard frames 100 and 300 in one log, then 200 in the next log.
    let logs = [
        log(DAY, vec![
            hard("H1", "songs/a.wav", at(10, 0, 0)),
            hard("H3", "songs/c.wav", at(10, 10, 0)),
        ]),
        log(day2, vec![hard("H2", "songs/a.wav", at(10, 5, 0))]),
    ];
    let span = |t: OffsetDateTime| {
        let tl = render(block(t), &logs, &lib).unwrap();
        (tl.placed[0].item_id.clone(), tl.from_frame, tl.to_frame)
    };
    assert_eq!(span(at(10, 2, 30)), ("H1".into(), t0(0), t0(300_000)));
    assert_eq!(span(at(10, 7, 30)), ("H2".into(), t0(300_000), t0(600_000)));
    assert_eq!(span(at(10, 12, 30)), ("H3".into(), t0(600_000), t0(900_000)));
    let mut b = block(at(10, 0, 0));
    while let Some(tl) = render(b, &logs, &lib) {
        let last = b * FRAMES_PER_BLOCK + FRAMES_PER_BLOCK - 1;
        assert!(tl.from_frame <= last && last < tl.to_frame, "block {b}");
        assert!(tl.dropped.is_empty(), "nothing dropped as an inverted segment");
        b += 100;
    }
    assert_eq!(b * FRAMES_PER_BLOCK, t0(900_000));
}

/// A simple LCG, so the generated logs are the same on every run.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, below: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % below
    }
}

#[test]
fn generated_overlapping_logs_tile_exactly() {
    let mut lib = Lib::new();
    for (i, secs) in [30, 45, 70, 95, 120, 150].into_iter().enumerate() {
        lib.add(&format!("songs/s{i}.wav"), secs * 1_000, 1_500);
    }
    for (i, secs) in [8, 15, 25].into_iter().enumerate() {
        lib.add(&format!("fill/f{i}.wav"), secs * 1_000, 0);
    }
    let mut rng = Lcg(20_261_204);
    let day2 = date!(2026 - 06 - 02);
    // Today's log runs 23:00 to about 01:00; tomorrow's starts at 23:30, so they overlap.
    let mut make = |date: Date, from: OffsetDateTime, prefix: &str| {
        let mut t = from;
        let items = (0..60)
            .map(|n| {
                t += time::Duration::milliseconds((rng.next(150_000) + 1) as i64);
                let timing = match rng.next(6) {
                    0 => Timing::Hard,
                    1 => Timing::Soft,
                    _ => Timing::None,
                };
                let audio = format!("songs/s{}.wav", rng.next(6));
                let mut i = song(&format!("{prefix}{n}"), &audio, t, timing);
                i.droppable = rng.next(3) == 0;
                if rng.next(5) == 0 {
                    i.audio = Some("songs/missing.wav".into());
                }
                i
            })
            .collect();
        log(date, items)
    };
    let logs = [make(DAY, at(23, 0, 0), "a"), make(day2, at(23, 30, 0), "b")];
    let first = logs.iter().flat_map(|l| &l.items).map(|i| frame(i.time)).min().unwrap();
    let set = Settings::default();
    let containing = |f: u64| segment_containing(f, &logs, &lib.ix, &[], &set).unwrap();
    assert_eq!(containing(first - 1), None);
    // Walk segment by segment: each starts exactly where the last ended, holds every block
    // whose last frame lies inside it (checked every 5 s), and nothing in it is inverted.
    let mut f = first;
    let mut segments = 0;
    while let Some(tl) = containing(f) {
        assert_eq!(tl.from_frame, f, "segments tile");
        assert!(tl.from_frame < tl.to_frame, "an empty or inverted segment was returned");
        for p in &tl.placed {
            let end = p.start_frame + (p.file_to - p.file_from);
            assert!(p.start_frame >= tl.from_frame && end <= tl.to_frame);
        }
        assert_eq!(containing(tl.to_frame - 1).as_ref(), Some(&tl));
        let mut b = tl.from_frame.div_ceil(FRAMES_PER_BLOCK);
        while b * FRAMES_PER_BLOCK + FRAMES_PER_BLOCK - 1 < tl.to_frame {
            assert_eq!(render(b, &logs, &lib).as_ref(), Some(&tl), "block {b}");
            b += 500;
        }
        f = tl.to_frame;
        segments += 1;
    }
    assert!(segments > 10, "only {segments} segments");
}
