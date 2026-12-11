//! On-air commands against a real station folder (library index, published logs) with a
//! stand-in for the running station: its playhead is whatever the test says, and an engine
//! restart is only counted. Nothing is started.

use aired_library::{Index, scan_once};
use aired_log::{Item, Kind, Log, Segue, Timing, publish};
use aired_media::{Shape, tone, write_wav_i16};
use aired_render::{FRAMES_PER_BLOCK, Hold, Placed, Planner, Settings as RenderSettings, Stretch, read_holds, read_skips};
use aired_station::commands::{self, Command, CommandError, OnAir, RecentIds, Request, block_time};
use aired_station::settings::{self, StationSettings};
use serde_json::Value;
use std::collections::VecDeque;
use std::fs;
use std::path::Path;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};
use time::macros::datetime;
use time::OffsetDateTime;

const LOOKAHEAD: u64 = 30;

/// The log's first item.
const T0: OffsetDateTime = datetime!(2026-06-01 12:00:00 UTC);

fn frame(t: OffsetDateTime) -> u64 {
    (t.unix_timestamp_nanos() as u128 * 48 / 1_000_000) as u64
}

/// A tone of 3 s at -12 dBFS, then 1 s at -40 dBFS: quiet enough to be the segue run, loud
/// enough to be sound, so the next item starts about a second before this one ends.
fn write_song(path: &Path, freq_hz: f32) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let part = |body_ms, level_dbfs| Shape { lead_silence_ms: 0, body_ms, fade_out_ms: 0, tail_silence_ms: 0, freq_hz, level_dbfs };
    let mut samples = tone(48_000, 2, part(3_000, -12.0));
    samples.extend(tone(48_000, 2, part(1_000, -40.0)));
    write_wav_i16(path, 48_000, 2, &samples).unwrap();
    // The library takes a file in only once it has stood still for a while.
    let t = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    fs::File::options().write(true).open(path).unwrap().set_modified(t).unwrap();
}

fn item(i: usize, t: OffsetDateTime, timing: Timing) -> Item {
    Item {
        id: format!("i{i:03}"),
        kind: Kind::Song,
        audio: Some(if i % 2 == 0 { "music/one.wav".to_owned() } else { "music/two.wav".to_owned() }),
        time: t,
        timing,
        segue: Segue::Cue,
        droppable: false,
        hour: None,
        break_id: None,
        title: Some(format!("Song {i}")),
        artist: None,
        command: None,
    }
}

/// The station's log: i000 hard at T0, i001..i005 after it, i006 hard a minute later (it
/// closes the first stretch), i007..i009 after that.
fn log(id: &str) -> Log {
    let mut items: Vec<Item> = (0..6).map(|i| item(i, T0, if i == 0 { Timing::Hard } else { Timing::None })).collect();
    let t1 = T0 + time::Duration::minutes(1);
    items.extend((6..10).map(|i| item(i, t1, if i == 6 { Timing::Hard } else { Timing::None })));
    Log { station: id.into(), date: T0.date(), items }
}

/// A station folder `wtst` in `root`: two songs, scanned as of a day before the log, the log
/// published, and its settings.
fn station(root: &Path) -> StationSettings {
    let dir = root.join("wtst");
    write_song(&dir.join("audio/music/one.wav"), 440.0);
    write_song(&dir.join("audio/music/two.wav"), 330.0);
    fs::create_dir_all(dir.join("logs")).unwrap();
    let mut ix = Index::open_rw(&dir).unwrap();
    let scanned_at = (T0 - time::Duration::days(1)).unix_timestamp_nanos() as u64;
    let report = scan_once(&dir, &mut ix, Some(scanned_at));
    assert!(report.rejected.is_empty() && report.errors.is_empty(), "{report:?}");
    drop(ix);
    publish(&dir.join("state"), &log("wtst"), 0).unwrap();
    let text = r#"{"runtime_dir": "run", "stations": [{"id": "wtst", "dir": "wtst",
        "outputs": [{"name": "main", "backend": "null", "device": "x"}]}]}"#;
    settings::parse(text, root).unwrap().stations.remove(0)
}

/// The running station as a command sees it: the playheads the test gives, in turn (the last
/// one again after that), and the engine restarts asked for.
struct Fake {
    settings: StationSettings,
    playheads: VecDeque<Option<u64>>,
    last: Option<u64>,
    restarts: usize,
    floor: u64,
    clock_moved: usize,
    /// How long each look at the playhead takes.
    delay: Duration,
}

impl Fake {
    fn new(settings: &StationSettings, playheads: &[Option<u64>]) -> Fake {
        Fake {
            settings: settings.clone(),
            playheads: playheads.iter().copied().collect(),
            last: None,
            restarts: 0,
            floor: 0,
            clock_moved: 0,
            delay: Duration::ZERO,
        }
    }

    /// The playhead that makes a command's from_block `from`.
    fn at(settings: &StationSettings, from: u64) -> Fake {
        Fake::new(settings, &[Some(from - LOOKAHEAD - commands::COMMAND_MARGIN_BLOCKS)])
    }
}

impl OnAir for Fake {
    fn station_settings(&self) -> &StationSettings {
        &self.settings
    }

    fn last_from_block(&mut self) -> &mut u64 {
        &mut self.floor
    }

    fn playhead(&mut self) -> Option<u64> {
        std::thread::sleep(self.delay);
        if let Some(p) = self.playheads.pop_front() {
            self.last = p;
        }
        self.last
    }

    fn restart_engines(&mut self) {
        self.restarts += 1;
    }

    fn clock_moved_back(&mut self) {
        self.clock_moved += 1;
    }
}

fn req(command: Command) -> Request {
    Request { command, who: "Sam".into(), source: "api".into(), reason: "a test".into(), request_id: None }
}

fn first_stretch(st: &StationSettings) -> Stretch {
    let render = RenderSettings { target_lufs: st.target_lufs, ..RenderSettings::default() };
    let mut planner = Planner::open(&st.dir, render).unwrap();
    planner.stretch_holding(frame(T0)).unwrap().expect("a stretch at the log's first item")
}

fn placed<'a>(s: &'a Stretch, id: &str) -> &'a Placed {
    s.timeline.placed.iter().find(|p| p.item_id == id).unwrap_or_else(|| panic!("{id} is not placed"))
}

fn skips(st: &StationSettings) -> Vec<(String, u64)> {
    read_skips(&st.dir.join("state")).unwrap().into_iter().map(|s| (s.item_id, s.from_block)).collect()
}

fn audit(st: &StationSettings) -> Vec<Value> {
    let text = fs::read_to_string(st.dir.join("state").join(commands::AUDIT_FILE)).unwrap_or_default();
    text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

/// A skip names the main item on air at from_block's first frame: the item itself up to its
/// segue point (the next item has not started), the next item from that point on (the old one
/// is only ending under it). Both sides of i001's segue point, each in a station of its own.
#[test]
fn skip_names_the_item_at_from_block() {
    for side in ["before", "after"] {
        let tmp = tempfile::tempdir().unwrap();
        let st = station(tmp.path());
        let s = first_stretch(&st);
        let (one, two) = (placed(&s, "i001"), placed(&s, "i002"));
        assert!(two.start_frame < one.end_frame(), "the songs overlap at the segue: {one:?} {two:?}");
        let segue = two.start_frame;
        let (from, want) = match side {
            // The last block whose first frame is before the segue point.
            "before" => ((segue - 1) / FRAMES_PER_BLOCK, "i001"),
            // The first block whose first frame is at or after it (i001 still sounds there).
            _ => (segue.div_ceil(FRAMES_PER_BLOCK), "i002"),
        };
        assert!(from * FRAMES_PER_BLOCK < one.end_frame() && from * FRAMES_PER_BLOCK >= one.start_frame);
        let mut fake = Fake::at(&st, from);
        let done = commands::run(&mut fake, &req(Command::Skip)).unwrap();
        assert_eq!(done.from_block, from);
        assert_eq!(done.heard_at, block_time(from));
        assert_eq!(skips(&st), vec![(want.to_owned(), from)], "{side} the segue point");
        assert!(done.detail.contains(want), "{}", done.detail);
        assert_eq!(fake.restarts, 0);
    }
}

/// Play now skips every item that would sound between from_block and the chosen one, all at
/// from_block, and the timeline then starts the chosen item at from_block.
#[test]
fn play_now_skips_everything_before() {
    let tmp = tempfile::tempdir().unwrap();
    let st = station(tmp.path());
    let s = first_stretch(&st);
    let one = placed(&s, "i001");
    // Two seconds into i001: i000 has ended, i002 has not started.
    let from = (one.start_frame + 96_000) / FRAMES_PER_BLOCK;
    assert!(placed(&s, "i000").end_frame() <= from * FRAMES_PER_BLOCK);
    let mut fake = Fake::at(&st, from);
    let done = commands::run(&mut fake, &req(Command::PlayNow { item_id: "i004".into(), log_date: T0.date() })).unwrap();
    assert_eq!(done.from_block, from);
    let want: Vec<(String, u64)> = ["i001", "i002", "i003"].iter().map(|id| ((*id).to_owned(), from)).collect();
    assert_eq!(skips(&st), want);
    let after = first_stretch(&st);
    let start = placed(&after, "i004").start_frame;
    let at = from * FRAMES_PER_BLOCK;
    assert!(start >= at && start - at <= 4_800, "i004 starts {} ms after from_block", (start - at) / 48);
    for id in ["i002", "i003"] {
        assert!(after.timeline.placed.iter().all(|p| p.item_id != id), "{id} still plays");
    }
}

/// Play now refuses an item outside the stretch on air (after its next hard item) and one that
/// has already started; nothing is written either time.
#[test]
fn play_now_refuses_other_stretch() {
    let tmp = tempfile::tempdir().unwrap();
    let st = station(tmp.path());
    let s = first_stretch(&st);
    let from = (placed(&s, "i001").start_frame + 48_000) / FRAMES_PER_BLOCK;
    for (id, date) in [("i007", T0.date()), ("i001", T0.date()), ("i004", T0.date().next_day().unwrap()), ("nope", T0.date())] {
        let mut fake = Fake::at(&st, from);
        let e = commands::run(&mut fake, &req(Command::PlayNow { item_id: id.into(), log_date: date })).unwrap_err();
        assert!(matches!(e, CommandError::UnknownItem(_)), "{id}: {e:?}");
    }
    assert!(skips(&st).is_empty());
}

#[test]
fn stop_twice_is_already_stopped() {
    let tmp = tempfile::tempdir().unwrap();
    let st = station(tmp.path());
    let from = frame(T0) / FRAMES_PER_BLOCK + 500;
    let mut fake = Fake::at(&st, from);
    assert_eq!(commands::run(&mut fake, &req(Command::Stop)).unwrap().from_block, from);
    assert_eq!(commands::run(&mut fake, &req(Command::Stop)), Err(CommandError::AlreadyStopped));
    assert_eq!(commands::run(&mut fake, &req(Command::Resume)).unwrap().from_block, from);
    assert_eq!(commands::run(&mut fake, &req(Command::Resume)), Err(CommandError::NotStopped));
    let holds: Vec<(Hold, u64)> = read_holds(&st.dir.join("state")).unwrap().into_iter().map(|h| (h.kind, h.from_block)).collect();
    assert_eq!(holds, vec![(Hold::Stop, from), (Hold::Resume, from)]);
    assert_eq!(fake.restarts, 0);
}

#[test]
fn reload_refuses_invalid_log() {
    let tmp = tempfile::tempdir().unwrap();
    let st = station(tmp.path());
    let date = T0.date();
    let file = st.dir.join("logs").join("2026-06-01.json");
    let playhead = frame(T0) / FRAMES_PER_BLOCK;
    let run = |c: Command| commands::run(&mut Fake::new(&st, &[Some(playhead)]), &req(c));
    assert_eq!(run(Command::ReloadLog { date: Some(date) }), Err(CommandError::NoSuchLog));
    fs::write(&file, "{ not a log").unwrap();
    assert!(matches!(run(Command::ReloadLog { date: Some(date) }), Err(CommandError::InvalidLog(_))));
    fs::write(&file, aired_log::to_json(&log("other"))).unwrap();
    match run(Command::ReloadLog { date: Some(date) }) {
        Err(CommandError::InvalidLog(why)) => assert!(why.contains("other"), "{why}"),
        r => panic!("{r:?}"),
    }
    assert_eq!(aired_log::read_published(&st.dir.join("state")).unwrap().len(), 1, "nothing was published");
    // A valid one is published from the playhead + look-ahead + 2 s.
    let mut changed = log("wtst");
    changed.items[1].title = Some("Changed".into());
    fs::write(&file, aired_log::to_json(&changed)).unwrap();
    let done = run(Command::ReloadLog { date: Some(date) }).unwrap();
    assert_eq!(done.from_block, playhead + LOOKAHEAD + 200);
    assert!(done.detail.contains("version 2"), "{}", done.detail);
    assert!(!done.unchanged);
    let again = run(Command::ReloadLog { date: Some(date) }).unwrap();
    assert!(again.detail.contains("already the one in use"), "{}", again.detail);
    assert!(again.unchanged);
}

/// A reload that names no date takes the station's current log date: of the logs in force, the
/// one whose item is scheduled nearest now; with none in force, the date in the newest log's
/// offset; none at all before any log is published.
#[test]
fn reload_without_a_date_takes_the_stations_current_date() {
    let tmp = tempfile::tempdir().unwrap();
    let st = station(tmp.path());
    let state = st.dir.join("state");
    assert_eq!(commands::current_log_date(&state, T0), Some(T0.date()));
    // The next day's log (in a -05:00 offset, its first item at 00:30 local).
    let mut next = log("wtst");
    let local = datetime!(2026-06-02 00:30:00 -5);
    next.date = local.date();
    for (n, i) in next.items.iter_mut().enumerate() {
        i.time = local;
        i.timing = if n == 0 { Timing::Hard } else { Timing::None };
    }
    publish(&state, &next, 0).unwrap();
    // The first day's items have started and the second's not: the first day's log is on air,
    // even when the second's first item is nearer.
    assert_eq!(commands::current_log_date(&state, T0 + time::Duration::hours(3)), Some(T0.date()));
    assert_eq!(commands::current_log_date(&state, local - time::Duration::minutes(10)), Some(T0.date()));
    // Once the second day's first item has started, its log.
    assert_eq!(commands::current_log_date(&state, local + time::Duration::minutes(1)), Some(local.date()));
    // Before any item has started, the nearest one's log.
    assert_eq!(commands::current_log_date(&state, T0 - time::Duration::hours(1)), Some(T0.date()));
    // Nothing in force before block 1: the newest log's offset (-05:00) gives the date.
    let fresh = tempfile::tempdir().unwrap();
    publish(fresh.path(), &next, u64::MAX).unwrap();
    assert_eq!(commands::current_log_date(fresh.path(), datetime!(2026-06-03 03:00:00 UTC)), Some(time::macros::date!(2026-06-02)));
    assert_eq!(commands::current_log_date(tempfile::tempdir().unwrap().path(), T0), None);
    // Carried out with no date: the file of the current date is loaded (the wall clock, long
    // after both, is nearest the second day's items).
    let mut changed = next.clone();
    changed.items[1].title = Some("Changed".into());
    fs::write(st.dir.join("logs").join("2026-06-02.json"), aired_log::to_json(&changed)).unwrap();
    let playhead = frame(T0) / FRAMES_PER_BLOCK;
    let done = commands::run(&mut Fake::new(&st, &[Some(playhead)]), &req(Command::ReloadLog { date: None })).unwrap();
    assert!(done.detail.contains("2026-06-02") && !done.unchanged, "{}", done.detail);
    let lines = audit(&st);
    assert_eq!(lines.last().unwrap()["args"]["date"], Value::Null);
}

/// Just before local midnight, Reload still means the log on air: the last item of the day has
/// started, and the next day's first item (nearer) has not.
#[test]
fn current_log_date_just_before_local_midnight() {
    let tmp = tempfile::tempdir().unwrap();
    let day = |date_time: OffsetDateTime| {
        let mut l = log("wtst");
        l.date = date_time.date();
        for (n, i) in l.items.iter_mut().enumerate() {
            i.time = date_time;
            i.timing = if n == 0 { Timing::Hard } else { Timing::None };
        }
        publish(tmp.path(), &l, 0).unwrap();
    };
    day(datetime!(2026-06-01 23:50:00 -5));
    day(datetime!(2026-06-02 00:00:00 -5));
    let first = time::macros::date!(2026-06-01);
    let second = time::macros::date!(2026-06-02);
    assert_eq!(commands::current_log_date(tmp.path(), datetime!(2026-06-01 23:59:00 -5)), Some(first));
    assert_eq!(commands::current_log_date(tmp.path(), datetime!(2026-06-01 23:59:59 -5)), Some(first));
    assert_eq!(commands::current_log_date(tmp.path(), datetime!(2026-06-02 00:00:00 -5)), Some(second));
    assert_eq!(commands::current_log_date(tmp.path(), datetime!(2026-06-01 23:00:00 -5)), Some(first));
}

/// Every command received is one audit line, done or refused; `who` and `reason` are stored
/// as JSON strings cut to 200 characters, a control character refuses the command.
#[test]
fn every_command_is_audited() {
    let tmp = tempfile::tempdir().unwrap();
    let st = station(tmp.path());
    let from = frame(T0) / FRAMES_PER_BLOCK + 500;
    let mut playing = Fake::at(&st, from);
    let mut silent = Fake::new(&st, &[None]);
    commands::run(&mut playing, &req(Command::Stop)).unwrap();
    assert_eq!(commands::run(&mut playing, &req(Command::Stop)), Err(CommandError::AlreadyStopped));
    assert_eq!(commands::run(&mut silent, &req(Command::Resume)), Err(CommandError::NothingPlaying));
    let mut sneaky = req(Command::Resume);
    sneaky.who = "Sam\n{\"forged\":true}".into();
    assert!(matches!(commands::run(&mut playing, &sneaky), Err(CommandError::BadRequest(_))));
    let mut long = req(Command::Resume);
    long.reason = "x".repeat(201);
    assert!(matches!(commands::run(&mut playing, &long), Err(CommandError::BadRequest(_))));
    let mut none = req(Command::Resume);
    none.reason = String::new();
    assert!(matches!(commands::run(&mut playing, &none), Err(CommandError::BadRequest(_))));
    let lines = audit(&st);
    assert_eq!(lines.len(), 6, "{lines:#?}");
    let results: Vec<&str> = lines.iter().map(|l| l["result"].as_str().unwrap()).collect();
    assert_eq!(results, ["done", "refused", "refused", "refused", "refused", "refused"]);
    assert_eq!(lines[0]["command"], "stop");
    assert_eq!(lines[0]["from_block"], from);
    assert_eq!(lines[0]["who"], "Sam");
    assert_eq!(lines[0]["source"], "api");
    assert_eq!(lines[0]["reason"], "a test");
    assert_eq!(lines[0]["station"], "wtst");
    assert_eq!(lines[1]["error"], "the station is already stopped");
    assert!(lines[2]["error"].as_str().unwrap().contains("nothing is playing"));
    // The forged line stayed inside its own JSON string.
    assert_eq!(lines[3]["who"], "Sam\n{\"forged\":true}");
    assert_eq!(lines[4]["reason"].as_str().unwrap().chars().count(), 200);
    assert!(lines.iter().all(|l| OffsetDateTime::parse(l["time"].as_str().unwrap(), &time::format_description::well_known::Rfc3339).is_ok()));
}

/// The playhead moved 200 ms (20 blocks) between choosing from_block and the record being
/// written (the supervisor was held up): an engine may have rendered a block the record
/// changes, so the engines are restarted. Without the stall, nothing is restarted.
#[test]
fn stale_playhead_restarts_engines() {
    let tmp = tempfile::tempdir().unwrap();
    let st = station(tmp.path());
    let s = first_stretch(&st);
    let p = (placed(&s, "i001").start_frame + 48_000) / FRAMES_PER_BLOCK;
    let mut on_time = Fake::new(&st, &[Some(p), Some(p + 1)]);
    let done = commands::run(&mut on_time, &req(Command::Skip)).unwrap();
    assert_eq!(on_time.restarts, 0, "{}", done.detail);
    // (The playhead is read for planning, again just before the record is written, and once
    // more after it.)
    let mut stalled = Fake::new(&st, &[Some(p + 100), Some(p + 100), Some(p + 120)]);
    let done = commands::run(&mut stalled, &req(Command::Skip)).unwrap();
    assert_eq!(stalled.restarts, 1);
    assert!(done.detail.contains("restarted"), "{}", done.detail);
    // A stop changes blocks from its fade on, 5 blocks before from_block: 4 blocks of stall
    // are enough there (a skip needs 9).
    let mut stop = Fake::new(&st, &[Some(p + 1_000), Some(p + 1_000), Some(p + 1_000 + 4)]);
    commands::run(&mut stop, &req(Command::Stop)).unwrap();
    assert_eq!(stop.restarts, 1);
    let mut resume = Fake::new(&st, &[Some(p + 2_000), Some(p + 2_000), Some(p + 2_000 + 2)]);
    commands::run(&mut resume, &req(Command::Resume)).unwrap();
    assert_eq!(resume.restarts, 0);
}

#[test]
fn item_ids_are_checked() {
    for ok in ["i001", "a_b-c", "x+fill2", &"a".repeat(96)] {
        assert!(commands::valid_item_id(ok), "{ok}");
    }
    for bad in ["", "../etc", "a/b", "a b", "a%2Fb", "é", &"a".repeat(97)] {
        assert!(!commands::valid_item_id(bad), "{bad}");
    }
}


/// Planning that took long enough for the playhead to move on is done again at the new
/// from_block before anything is written: no restart, and the record is at the later block.
#[test]
fn playhead_is_read_again_after_planning() {
    let tmp = tempfile::tempdir().unwrap();
    let st = station(tmp.path());
    let s = first_stretch(&st);
    let p = (placed(&s, "i001").start_frame + 48_000) / FRAMES_PER_BLOCK;
    let mut fake = Fake::new(&st, &[Some(p), Some(p + 50)]);
    let done = commands::run(&mut fake, &req(Command::Skip)).unwrap();
    let want = p + 50 + LOOKAHEAD + commands::COMMAND_MARGIN_BLOCKS;
    assert_eq!(done.from_block, want);
    assert_eq!(skips(&st), vec![("i001".to_owned(), want)]);
    assert_eq!(fake.restarts, 0, "{}", done.detail);
}

/// from_block never goes back before an earlier command's, while that is within 2 s of the
/// block computed now.
#[test]
fn from_block_never_goes_backwards() {
    let tmp = tempfile::tempdir().unwrap();
    let st = station(tmp.path());
    let p = frame(T0) / FRAMES_PER_BLOCK + 500;
    let computed = p + LOOKAHEAD + commands::COMMAND_MARGIN_BLOCKS;
    let mut fake = Fake::at(&st, computed);
    fake.floor = computed + 150;
    let done = commands::run(&mut fake, &req(Command::Stop)).unwrap();
    assert_eq!(done.from_block, computed + 150);
    // A playhead that went back a little (another output took over) does not take it back.
    fake.playheads.push_back(Some(p - 40));
    let done = commands::run(&mut fake, &req(Command::Resume)).unwrap();
    assert_eq!(done.from_block, computed + 150);
    fake.playheads.push_back(Some(p + 6_000));
    let done = commands::run(&mut fake, &req(Command::Stop)).unwrap();
    assert_eq!(done.from_block, p + 6_000 + LOOKAHEAD + commands::COMMAND_MARGIN_BLOCKS);
    assert_eq!(fake.floor, done.from_block);
    assert_eq!(fake.clock_moved, 0);
}

/// After the clock stepped back (the floor is more than 2 s past the block computed now), the
/// floor is dropped: the command takes effect now, says why, and the station is told (for its
/// `clock-moved-back` alarm).
#[test]
fn a_clock_step_back_drops_the_floor() {
    let tmp = tempfile::tempdir().unwrap();
    let st = station(tmp.path());
    let p = frame(T0) / FRAMES_PER_BLOCK + 500;
    let computed = p + LOOKAHEAD + commands::COMMAND_MARGIN_BLOCKS;
    let mut fake = Fake::at(&st, computed);
    // An hour ahead: the clock moved back an hour since the last command.
    fake.floor = computed + 360_000;
    let done = commands::run(&mut fake, &req(Command::Stop)).unwrap();
    assert_eq!(done.from_block, computed);
    assert!(done.detail.contains("clock moved back"), "{}", done.detail);
    assert_eq!(fake.clock_moved, 1);
    assert_eq!(fake.floor, computed, "the floor starts again from this command");
    // Just past the 2 s: dropped too; just within: kept.
    let mut fake = Fake::at(&st, computed);
    fake.floor = computed + 201;
    assert_eq!(commands::run(&mut fake, &req(Command::Resume)).unwrap().from_block, computed);
    assert_eq!(fake.clock_moved, 1);
    let mut fake = Fake::at(&st, computed);
    fake.floor = computed + 200;
    assert_eq!(commands::run(&mut fake, &req(Command::Stop)).unwrap().from_block, computed + 200);
    assert_eq!(fake.clock_moved, 0);
}

/// Loading a log identical to the one in use changes nothing: it says so, asks for no engine
/// restart (however far the playhead is past that version's from_block), and is audited.
#[test]
fn an_unchanged_reload_is_a_clean_no_op() {
    let tmp = tempfile::tempdir().unwrap();
    let st = station(tmp.path());
    let date = T0.date();
    fs::write(st.dir.join("logs").join("2026-06-01.json"), aired_log::to_json(&log("wtst"))).unwrap();
    let playhead = frame(T0) / FRAMES_PER_BLOCK + 100_000;
    let mut fake = Fake::new(&st, &[Some(playhead), Some(playhead + 50)]);
    let done = commands::run(&mut fake, &req(Command::ReloadLog { date: Some(date) })).unwrap();
    assert!(done.detail.contains("already the one in use") && done.detail.contains("version 1"), "{}", done.detail);
    assert_eq!(fake.restarts, 0, "a no-op reload restarted the engines");
    assert_eq!(aired_log::read_published(&st.dir.join("state")).unwrap().len(), 1);
    let lines = audit(&st);
    assert_eq!((lines.len(), lines[0]["result"].as_str()), (1, Some("done")));
}

/// A log is loaded with no output playing, from the wall clock's block (as the log folder
/// does); the other commands still need something playing.
#[test]
fn reload_works_with_nothing_playing() {
    let tmp = tempfile::tempdir().unwrap();
    let st = station(tmp.path());
    let mut changed = log("wtst");
    changed.items[1].title = Some("Changed".into());
    fs::write(st.dir.join("logs").join("2026-06-01.json"), aired_log::to_json(&changed)).unwrap();
    let wall = || aired_ring::wall_ns() / 10_000_000;
    let before = wall();
    let done = commands::run(&mut Fake::new(&st, &[None]), &req(Command::ReloadLog { date: Some(T0.date()) })).unwrap();
    let after = wall();
    assert!((before + LOOKAHEAD + 200..=after + LOOKAHEAD + 200).contains(&done.from_block), "{} not near {before}", done.from_block);
    assert_eq!(commands::run(&mut Fake::new(&st, &[None]), &req(Command::Skip)), Err(CommandError::NothingPlaying));
}

/// A command the API gave up on (the main loop did not take it within the wait) is never
/// carried out, only audited as expired.
#[test]
fn abandoned_command_never_runs_and_is_audited_expired() {
    let tmp = tempfile::tempdir().unwrap();
    let st = station(tmp.path());
    let s = first_stretch(&st);
    let p = (placed(&s, "i001").start_frame + 48_000) / FRAMES_PER_BLOCK;
    let (tx, rx) = channel();
    let began = Instant::now();
    let answer = commands::send_and_wait(&tx, 0, req(Command::Skip), Duration::from_millis(100));
    assert_eq!(answer, Err(CommandError::NoAnswer));
    assert!(began.elapsed() < Duration::from_secs(1));
    assert!(answer.unwrap_err().to_string().starts_with("not carried out"));
    // The main loop gets to it late.
    let msg = rx.recv().unwrap();
    commands::handle(&mut Fake::at(&st, p), &mut RecentIds::default(), msg);
    assert!(skips(&st).is_empty(), "an abandoned command was carried out");
    let lines = audit(&st);
    assert_eq!(lines.len(), 1, "{lines:#?}");
    assert_eq!((lines[0]["result"].as_str(), lines[0]["command"].as_str()), (Some("expired"), Some("skip")));
}

/// A command the main loop took before the wait ran out is waited for, however long it takes.
#[test]
fn claimed_command_is_waited_for() {
    let tmp = tempfile::tempdir().unwrap();
    let st = station(tmp.path());
    let s = first_stretch(&st);
    let p = (placed(&s, "i001").start_frame + 48_000) / FRAMES_PER_BLOCK;
    let (tx, rx) = channel();
    let main = std::thread::spawn(move || {
        let msg = rx.recv().unwrap();
        let mut fake = Fake::at(&st, p);
        // Carrying it out takes longer than the API waits for it to be taken.
        fake.delay = Duration::from_millis(150);
        commands::handle(&mut fake, &mut RecentIds::default(), msg);
        st
    });
    let answer = commands::send_and_wait(&tx, 0, req(Command::Skip), Duration::from_millis(100));
    let st = main.join().unwrap();
    let done = answer.unwrap();
    assert_eq!(skips(&st), vec![("i001".to_owned(), done.from_block)]);
    assert_eq!(audit(&st)[0]["result"], "done");
}

/// The same request id again (within 10 minutes) gets the first answer back, marked
/// duplicate, and is not carried out again; another id is.
#[test]
fn duplicate_request_id_returns_the_first_result() {
    let tmp = tempfile::tempdir().unwrap();
    let st = station(tmp.path());
    let p = frame(T0) / FRAMES_PER_BLOCK + 500;
    let mut fake = Fake::at(&st, p);
    let mut recent = RecentIds::default();
    let send = |fake: &mut Fake, recent: &mut RecentIds, id: &str, command: Command| {
        let (tx, rx) = channel();
        let (reply, answer) = channel();
        let mut r = req(command);
        r.request_id = Some(id.to_owned());
        let state = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(commands::PENDING));
        tx.send(commands::CommandMsg { station: 0, request: r, state, reply }).unwrap();
        commands::handle(fake, recent, rx.recv().unwrap());
        answer.recv().unwrap()
    };
    let first = send(&mut fake, &mut recent, "op-1", Command::Stop).unwrap();
    assert!(!first.duplicate);
    fake.playheads.push_back(Some(p + 300));
    let again = send(&mut fake, &mut recent, "op-1", Command::Stop).unwrap();
    assert!(again.duplicate);
    assert_eq!(again.from_block, first.from_block);
    let holds = read_holds(&st.dir.join("state")).unwrap();
    assert_eq!(holds.len(), 1, "the duplicate was carried out: {holds:?}");
    // A refusal is remembered too; another id is carried out.
    assert_eq!(send(&mut fake, &mut recent, "op-2", Command::Stop), Err(CommandError::AlreadyStopped));
    assert_eq!(send(&mut fake, &mut recent, "op-2", Command::Stop), Err(CommandError::AlreadyStopped));
    assert!(send(&mut fake, &mut recent, "op-3", Command::Resume).is_ok());
    let results: Vec<String> = audit(&st).iter().map(|l| l["result"].as_str().unwrap().to_owned()).collect();
    assert_eq!(results, ["done", "duplicate", "refused", "refused", "done"]);
    assert!(audit(&st).iter().all(|l| l["request_id"].is_string()));
}

/// An audit line cut short (a crash mid-write) never runs into the next one; errors are cut
/// to 300 characters.
#[test]
fn audit_lines_never_merge_and_errors_are_capped() {
    let tmp = tempfile::tempdir().unwrap();
    let st = station(tmp.path());
    let state = st.dir.join("state");
    fs::write(state.join(commands::AUDIT_FILE), "{\"time\":\"2026-").unwrap();
    let entry = |error: String| commands::AuditEntry {
        station: "wtst",
        command: Some("skip"),
        args: serde_json::json!({}),
        who: "Sam",
        source: "api",
        reason: "x",
        request_id: None,
        result: commands::AuditResult::Refused(error),
    };
    commands::write_audit(&state, &entry("x".repeat(1000))).unwrap();
    let text = fs::read_to_string(state.join(commands::AUDIT_FILE)).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    let line: Value = serde_json::from_str(lines[1]).unwrap();
    assert_eq!(line["error"].as_str().unwrap().chars().count(), 300);
}
