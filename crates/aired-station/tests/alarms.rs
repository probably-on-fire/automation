//! Alarms (the active set and its history), the silence watch and the log folder, driven by
//! values and instants: nothing here sleeps or runs a process.

use aired_log::{Item, Kind, Log, Segue, Timing, to_json};
use aired_station::alarms::{
    ALARMS_FILE, AlarmOps, AlarmSink, Alarms, AudibleRun, LeaseWrite, Look, RELEASE_LEAD_BLOCKS, RETURN_BLOCKS, Seen, Severity,
    SilenceAction, SilenceGate, SilenceWatch, UNREADABLE_RELEASE_AFTER,
};
use aired_station::logs::{LogFolder, LogFolderEvent};
use serde_json::Value;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};
use time::OffsetDateTime;
use time::macros::{date, datetime};

fn history(state: &Path) -> Vec<Value> {
    let text = fs::read_to_string(state.join(ALARMS_FILE)).unwrap_or_default();
    text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

// --- alarms -----------------------------------------------------------------------------------

#[test]
fn raise_twice_counts_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = Alarms::open(dir.path(), Some("wtst"));
    a.raise("engine-down:a", Severity::Warning, "Engine A has stopped.");
    a.raise("engine-down:a", Severity::Warning, "Engine A has stopped.");
    let active = a.active();
    assert_eq!(active.len(), 1);
    assert_eq!((active[0].key.as_str(), active[0].count, active[0].cleared), ("engine-down:a", 2, None));
    assert_eq!(active[0].station.as_deref(), Some("wtst"));
    assert_eq!(active[0].severity, Severity::Warning);
    a.flush();
    let lines = history(dir.path());
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!((lines[0]["event"].as_str(), lines[0]["key"].as_str()), (Some("raised"), Some("engine-down:a")));
    assert_eq!(lines[0]["severity"], "warning");
    assert_eq!(lines[0]["text"], "Engine A has stopped.");
}

#[test]
fn clear_writes_history() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = Alarms::open(dir.path(), Some("wtst"));
    a.raise("no-log", Severity::Critical, "There is no log for now.");
    a.raise("no-log", Severity::Critical, "There is no log for now.");
    a.clear("no-log");
    // Clearing what is not active writes nothing.
    a.clear("no-log");
    a.clear("never-raised");
    assert!(a.active().is_empty());
    a.flush();
    let lines = history(dir.path());
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!((lines[1]["event"].as_str(), lines[1]["key"].as_str()), (Some("cleared"), Some("no-log")));
    assert_eq!(lines[1]["count"], 2);
    // Raised again after the clear: a new alarm, a new line.
    a.raise("no-log", Severity::Critical, "There is no log for now.");
    assert_eq!(a.active()[0].count, 1);
    a.flush();
    assert_eq!(history(dir.path()).len(), 3);
}

#[test]
fn alarms_left_active_by_a_supervisor_are_cleared_when_the_next_starts() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut a = Alarms::open(dir.path(), Some("wtst"));
        a.raise("disk-low", Severity::Critical, "Disk space is low.");
        a.raise("late-state", Severity::Warning, "A change came late.");
        a.clear("late-state");
    }
    let a = Alarms::open(dir.path(), Some("wtst"));
    assert!(a.active().is_empty());
    let lines = history(dir.path());
    assert_eq!(lines.len(), 4, "{lines:?}");
    assert_eq!((lines[3]["event"].as_str(), lines[3]["key"].as_str()), (Some("cleared"), Some("disk-low")));
    assert_eq!(lines[3]["reason"], "supervisor restarted");
    // Once cleared, a third start finds nothing to clear.
    drop(a);
    let _a = Alarms::open(dir.path(), Some("wtst"));
    assert_eq!(history(dir.path()).len(), 4);
}

#[test]
fn an_alarm_raised_for_a_while_clears_itself() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = Alarms::open(dir.path(), None);
    a.raise_for("clock-jump", Severity::Warning, "The clock jumped.", Duration::from_secs(3600));
    let now = OffsetDateTime::now_utc();
    a.expire(now + Duration::from_secs(3599));
    assert_eq!(a.active().len(), 1);
    a.expire(now + Duration::from_secs(3601));
    assert!(a.active().is_empty());
    a.flush();
    assert_eq!(history(dir.path()).last().unwrap()["event"], "cleared");
}

#[test]
fn the_history_is_rotated_never_lost() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = Alarms::open(dir.path(), None);
    a.raise("k0", Severity::Info, "Something to note.");
    a.flush();
    // Room for three lines a file: six lines rotate once. (Lines differ by a few bytes: the
    // time's fraction of a second is written without trailing zeros.)
    let line = fs::metadata(dir.path().join(ALARMS_FILE)).unwrap().len();
    let limit = 3 * line + line / 2;
    a.set_history_limit(limit);
    for i in 1..6 {
        a.raise(&format!("k{i}"), Severity::Info, "Something to note.");
    }
    a.flush();
    let rotated = dir.path().join(format!("{ALARMS_FILE}.1"));
    let old = fs::read_to_string(&rotated).unwrap().lines().count();
    assert_eq!((old, history(dir.path()).len()), (3, 3));
    assert!(fs::metadata(dir.path().join(ALARMS_FILE)).unwrap().len() <= limit);
    // An alarm raised before the rotation and still active is found (and cleared) on start.
    drop(a);
    let _a = Alarms::open(dir.path(), None);
    let cleared = history(dir.path()).iter().filter(|l| l["reason"] == "supervisor restarted").count();
    assert_eq!(cleared, 6);
}

#[test]
fn held_conditions_count_occurrences_not_looks() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = Alarms::open(dir.path(), Some("wtst"));
    // Seen on every look while it lasts: one occurrence, its text kept up to date.
    for gb in [1.9, 1.8, 1.7] {
        a.hold("disk-low", Severity::Critical, &format!("{gb} GB free."));
    }
    let active = a.active();
    assert_eq!((active[0].count, active[0].text.as_str()), (1, "1.7 GB free."));
    a.flush();
    assert_eq!(history(dir.path()).len(), 1);
    // Raised twice for real: counted, and held after that changes nothing.
    a.raise("disk-low", Severity::Critical, "1.6 GB free.");
    a.hold("disk-low", Severity::Critical, "1.5 GB free.");
    assert_eq!(a.active()[0].count, 2);
    // Held for a while: the while starts again, never counted.
    a.hold_for("clock-jump", Severity::Warning, "The clock jumped.", Duration::from_secs(10));
    a.hold_for("clock-jump", Severity::Warning, "The clock jumped.", Duration::from_secs(3_600));
    a.expire(OffsetDateTime::now_utc() + Duration::from_secs(60));
    assert!(a.is_active("clock-jump"));
    assert_eq!(a.active().iter().find(|x| x.key == "clock-jump").unwrap().count, 1);
}

#[test]
fn alarm_changes_reach_the_disk_only_when_written_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = Alarms::open(dir.path(), Some("wtst"));
    // Changes made elsewhere, applied later in the order they were made.
    let mut ops = AlarmOps::default();
    ops.raise("unknown-process:engine-a", Severity::Critical, "A copy runs.");
    ops.clear("unknown-process:engine-a");
    ops.raise_for("crash-loop:engine-b", Severity::Critical, "B keeps stopping.", Duration::from_secs(60));
    ops.hold("crash-loop:engine-b", Severity::Critical, "B keeps stopping.");
    assert!(a.active().is_empty());
    ops.apply(&mut a);
    assert!(ops.is_empty());
    assert_eq!(a.active().iter().map(|x| (x.key.as_str(), x.count)).collect::<Vec<_>>(), [("crash-loop:engine-b", 1)]);
    // Nothing on the disk until the writes are handed over and written.
    assert!(history(dir.path()).is_empty());
    let writes = a.take_writes();
    assert!(!writes.is_empty());
    assert!(a.take_writes().is_empty(), "handed over once");
    writes.write();
    let lines: Vec<(String, String)> = history(dir.path())
        .iter()
        .map(|l| (l["event"].as_str().unwrap().to_owned(), l["key"].as_str().unwrap().to_owned()))
        .collect();
    let want = [("raised", "unknown-process:engine-a"), ("cleared", "unknown-process:engine-a"), ("raised", "crash-loop:engine-b")];
    assert_eq!(lines, want.map(|(e, k)| (e.to_owned(), k.to_owned())));
    // What is still waiting when the set is dropped is written then.
    a.clear("crash-loop:engine-b");
    drop(a);
    assert_eq!(history(dir.path()).len(), 4);
}

#[test]
fn the_restart_clear_writes_the_real_count() {
    let dir = tempfile::tempdir().unwrap();
    {
        let mut a = Alarms::open(dir.path(), Some("wtst"));
        for _ in 0..37 {
            a.raise("crash-loop:engine-a", Severity::Critical, "Engine A keeps stopping.");
        }
        a.raise("no-log", Severity::Critical, "No log.");
    }
    let _a = Alarms::open(dir.path(), Some("wtst"));
    let lines = history(dir.path());
    let count = |key: &str| {
        lines
            .iter()
            .find(|l| l["key"] == key && l["reason"] == "supervisor restarted")
            .map(|l| l["count"].as_u64().unwrap())
    };
    assert_eq!((count("crash-loop:engine-a"), count("no-log")), (Some(37), Some(1)));
}

// --- the silence watch ------------------------------------------------------------------------

/// What the live watch gives the silence watch for an engine level in these tests: a level
/// at or above the threshold stands for a programme that goes on (a long run of audible
/// blocks, as long as any release asks for); below it, none.
fn run_for(engine: f32) -> u32 {
    if engine >= -60.0 { 200 } else { 0 }
}

fn tick(w: &mut SilenceWatch, t0: Instant, from_s: u64, to_s: u64, peak: f32, engine: f32) -> Vec<(u64, SilenceAction)> {
    (from_s..to_s)
        .flat_map(|s| (0..10).map(move |k| s * 1000 + k * 100))
        .filter_map(|ms| match w.observe(peak, Some(engine), run_for(engine), t0 + Duration::from_millis(ms)) {
            SilenceAction::None => None,
            a => Some((ms, a)),
        })
        .collect()
}

#[test]
fn silence_forces_after_20_s_and_releases_when_the_programme_is_back() {
    let t0 = Instant::now();
    let mut w = SilenceWatch::new(20, -60.0);
    assert_eq!(tick(&mut w, t0, 0, 5, -20.0, -20.0), []);
    // Silent from 5 s: forced once 20 s of it have passed, not before.
    let forced = tick(&mut w, t0, 5, 30, f32::NEG_INFINITY, f32::NEG_INFINITY);
    assert_eq!(forced, [(25_000, SilenceAction::ForceFallback)]);
    assert!(w.forced());
    // While forced, only the engines' own audio counts: the output's (the fallback) does not.
    assert_eq!(tick(&mut w, t0, 30, 40, -20.0, -90.0), []);
    // The engines are audible again from 40 s, and go on: released at that very look.
    let released = tick(&mut w, t0, 40, 45, -20.0, -20.0);
    assert_eq!(released, [(40_000, SilenceAction::Release)]);
    assert!(!w.forced());
}

/// Not the first loud block: the engines must have 10 audible blocks in a row (100 ms) with
/// nothing silent rendered after them. A level above the threshold with a shorter run (one
/// block, a click) releases nothing, however often it is seen.
#[test]
fn one_loud_block_or_a_click_does_not_release() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let mut w = SilenceWatch::new(20, -60.0);
    tick(&mut w, t0, 0, 21, -100.0, -100.0);
    assert!(w.forced());
    assert_eq!(w.blocks_to_release(), RETURN_BLOCKS);
    for (k, run) in [1u32, 1, 3, 9, 0, 9].into_iter().enumerate() {
        assert_eq!(w.observe(-20.0, Some(-6.0), run, at(21_000 + 100 * k as u64)), SilenceAction::None, "a run of {run} blocks");
    }
    assert!(w.forced());
    // The level itself must be there too (a run counted from blocks further ahead does not
    // release while what is about to air is silent).
    assert_eq!(w.observe(-20.0, Some(-100.0), 30, at(21_700)), SilenceAction::None);
    assert_eq!(w.observe(-20.0, None, 30, at(21_800)), SilenceAction::None);
    assert_eq!(w.observe(-20.0, Some(-6.0), 10, at(21_900)), SilenceAction::Release);
}

/// After a release the programme is on probation for 10 s: silence forces the fallback again
/// after as long as the programme had played since the release, at least 0.5 s and at most
/// 2 s (never `silence_seconds`). After the probation, a silence is a new one.
#[test]
fn silent_again_soon_after_a_release_forces_again_quickly() {
    let t0 = Instant::now();
    let mut w = SilenceWatch::new(20, -60.0);
    tick(&mut w, t0, 0, 21, -100.0, -100.0);
    assert!(w.forced());
    // The programme comes back at 21 s, plays 1 s...
    assert_eq!(tick(&mut w, t0, 21, 22, -20.0, -20.0), [(21_000, SilenceAction::Release)]);
    // ...and is silent from 22 s: forced again 1 s later, not 20. The output's own level
    // (still loud: its last second holds the fallback) does not delay it.
    assert_eq!(tick(&mut w, t0, 22, 30, -20.0, -100.0), [(23_000, SilenceAction::ForceFallback)]);
    // Back for 5 s from 30 s, silent from 35 s: 2 s, the most.
    assert_eq!(tick(&mut w, t0, 30, 35, -20.0, -20.0).len(), 1);
    assert_eq!(tick(&mut w, t0, 35, 40, -100.0, -100.0), [(37_000, SilenceAction::ForceFallback)]);
    // The programme comes back for good at 40 s and stays 12 s: the probation is over, and a
    // silence after it needs the full 20 s again.
    let back = tick(&mut w, t0, 40, 52, -20.0, -20.0);
    assert_eq!(back.len(), 1);
    assert_eq!(back[0].1, SilenceAction::Release);
    assert_eq!(tick(&mut w, t0, 52, 71, -100.0, -100.0), []);
    assert_eq!(tick(&mut w, t0, 71, 73, -100.0, -100.0), [(72_000, SilenceAction::ForceFallback)]);
    // During the probation, an engine level that cannot be read leaves it to the output's.
    let mut w = SilenceWatch::new(20, -60.0);
    tick(&mut w, t0, 0, 21, -100.0, -100.0);
    assert_eq!(tick(&mut w, t0, 21, 22, -20.0, -20.0), [(21_000, SilenceAction::Release)]);
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    for ms in (22_000..30_000).step_by(100) {
        assert_eq!(w.observe(-20.0, None, 0, at(ms)), SilenceAction::None, "forced at {ms} on an unreadable level");
    }
}

/// The station as the live watch sees it, block by block: `level(block)` is the engines'
/// audio (dBFS), rendered `lookahead` blocks ahead of the air; looks are 10 blocks apart.
/// Gives every action with its block, and the dead air: blocks on air while not forced in
/// which the engines were silent, counted only inside `[count_from, count_to)`.
fn simulate(
    w: &mut SilenceWatch,
    level: &dyn Fn(u64) -> f32,
    lookahead: u64,
    blocks: std::ops::Range<u64>,
    count: std::ops::Range<u64>,
) -> (Vec<(u64, SilenceAction)>, u64) {
    let t0 = Instant::now();
    let mut run = AudibleRun::default();
    let mut actions = Vec::new();
    let mut dead = 0;
    // What the output played in each of the last 100 blocks (its one-second window).
    let mut played: std::collections::VecDeque<f32> = std::collections::VecDeque::new();
    for p in blocks.step_by(10) {
        let ahead = (p..=p + RELEASE_LEAD_BLOCKS.min(lookahead - 1)).map(level).fold(f32::NEG_INFINITY, f32::max);
        let audible = if w.forced() {
            for b in run.next(p, 64)..p + lookahead {
                run.block(b, level(b) >= -60.0);
            }
            run.blocks(p)
        } else {
            run.reset();
            0
        };
        let out = played.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        match w.observe(out, Some(ahead), audible, t0 + Duration::from_millis(p * 10)) {
            SilenceAction::None => {}
            a => actions.push((p, a)),
        }
        // The ten blocks until the next look go on air as decided: the fallback (loud) while
        // forced, else the engines.
        for b in p..p + 10 {
            let on_air = if w.forced() { -12.0 } else { level(b) };
            if !w.forced() && level(b) < -60.0 && count.contains(&b) {
                dead += 1;
            }
            played.push_back(on_air);
            if played.len() > 100 {
                played.pop_front();
            }
        }
    }
    (actions, dead)
}

const QUIET: f32 = -100.0;
const LOUD: f32 = -20.0;

/// The rule the station needs. In a long silence with the fallback forced:
/// a loud block, clicks and sounds shorter than the engines' look-ahead never release it (no
/// dead air at all); the programme coming back releases it within a tenth of a second
/// before its first audible block, never after; a longer stray sound does release it, and
/// the dead air that follows is over in about half a second, not three.
#[test]
fn the_fallback_lets_go_only_for_the_programme_and_a_wrong_release_is_short() {
    for lookahead in [30u64, 50] {
        // Silent from block 0; clicks and short sounds from block 3 000 on, one every 3 s:
        // 1, 2, 5, 10 and 15 blocks long, at every phase of the look.
        let stray = |b: u64| {
            let k = b / 300;
            let len = [1u64, 2, 5, 10, 15][(k % 5) as usize];
            let from = k * 300 + 100 + k % 10;
            if b >= 3_000 && (from..from + len).contains(&b) { LOUD } else { QUIET }
        };
        let mut w = SilenceWatch::new(20, -60.0);
        let (actions, dead) = simulate(&mut w, &stray, lookahead, 0..30_000, 2_000..30_000);
        assert_eq!(actions, [(2_000, SilenceAction::ForceFallback)], "look-ahead {lookahead}");
        assert_eq!(dead, 0, "look-ahead {lookahead}");
        assert!(w.forced());

        // The programme comes back at block `back` and stays: released at the look that
        // finds it within 100 ms of the air, at every phase of the look.
        for phase in 0..10u64 {
            let back = 6_000 + phase;
            let returns = |b: u64| if b >= back { LOUD } else { QUIET };
            let mut w = SilenceWatch::new(20, -60.0);
            let (actions, dead) = simulate(&mut w, &returns, lookahead, 0..9_000, 2_000..9_000);
            assert_eq!(actions.len(), 2, "{actions:?}");
            let (at, action) = actions[1];
            assert_eq!(action, SilenceAction::Release);
            assert!(at <= back && back - at <= 10, "look-ahead {lookahead}, phase {phase}: released at {at}, the sound is at {back}");
            assert!(dead <= 10, "{dead} silent blocks on air");
        }
    }

    // A stray sound longer than the look-ahead (0.4 s here, every 10 s of a silence) does release:
    // nothing can tell it from the programme when it starts. The fallback is back half a
    // second after it ends, and after two such returns it holds through the third.
    let long_stray = |b: u64| if b >= 3_000 && (b - 3_000) % 1_000 < 40 { LOUD } else { QUIET };
    let mut w = SilenceWatch::new(20, -60.0);
    let (actions, dead) = simulate(&mut w, &long_stray, 30, 0..8_000, 2_000..8_000);
    let releases: Vec<u64> = actions.iter().filter(|a| a.1 == SilenceAction::Release).map(|a| a.0).collect();
    let forces: Vec<u64> = actions.iter().filter(|a| a.1 == SilenceAction::ForceFallback).map(|a| a.0).collect();
    assert_eq!(releases.len(), 2, "{actions:?}");
    assert_eq!(forces.len(), 3, "{actions:?}");
    for (release, force) in releases.iter().zip(&forces[1..]) {
        // The sound ends 40 blocks after it began; forced again within 0.6 s of that.
        let sound_from = (release / 1_000) * 1_000 + if release % 1_000 > 900 { 1_000 } else { 0 };
        let sound_end = sound_from + 40;
        assert!(*force >= sound_end && force - sound_end <= 60, "released {release}, sound over at {sound_end}, forced again at {force}");
    }
    assert!(dead <= 120, "{dead} blocks of dead air for two wrong releases");
    assert!(w.forced());
}

/// Short sounds in a long silence cannot switch the station to and fro for long: each time
/// the fallback is forced again during a probation, the engines must be audible longer
/// before it is released (0.25 s, 0.5 s, 1 s, then 2 s).
#[test]
fn each_return_to_the_fallback_makes_the_next_release_wait_longer() {
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    let mut w = SilenceWatch::new(20, -60.0);
    tick(&mut w, t0, 0, 21, -100.0, -100.0);
    let mut needed = vec![w.blocks_to_release()];
    let mut ms = 21_000u64;
    for _ in 0..5 {
        // A programme that goes on until released, then silence until forced again.
        let mut run = 0;
        while w.observe(-20.0, Some(-20.0), run, at(ms)) != SilenceAction::Release {
            ms += 100;
            run += 10;
        }
        ms += 100;
        while w.observe(-100.0, Some(-100.0), 0, at(ms)) != SilenceAction::ForceFallback {
            ms += 100;
        }
        ms += 100;
        needed.push(w.blocks_to_release());
    }
    assert_eq!(needed, [10, 25, 50, 100, 200, 200]);
}

#[test]
fn quiet_but_not_silent_does_nothing() {
    let t0 = Instant::now();
    let mut w = SilenceWatch::new(20, -60.0);
    assert_eq!(tick(&mut w, t0, 0, 60, -55.0, -55.0), []);
    // Silent for 19 s, then a moment of sound, then silent again: the count starts again.
    assert_eq!(tick(&mut w, t0, 60, 79, -80.0, -80.0), []);
    assert_eq!(tick(&mut w, t0, 79, 80, -30.0, -30.0), []);
    assert_eq!(tick(&mut w, t0, 80, 99, -80.0, -80.0), []);
    assert!(!w.forced());
    // Switched off (0 seconds): never forces.
    let mut off = SilenceWatch::new(0, -60.0);
    assert_eq!(tick(&mut off, t0, 0, 100, f32::NEG_INFINITY, f32::NEG_INFINITY), []);
}

#[test]
fn stopped_station_is_not_silence() {
    let t0 = Instant::now();
    let mut w = SilenceWatch::new(20, -60.0);
    // A stop: the supervisor pauses the watch every look instead of observing.
    for _ in 0..600 {
        assert_eq!(w.pause(), SilenceAction::None);
    }
    assert!(!w.forced());
    // Silence after a resume counts from the resume.
    assert_eq!(tick(&mut w, t0, 60, 79, -100.0, -100.0), []);
    // A stop while forced releases at once.
    tick(&mut w, t0, 79, 82, -100.0, -100.0);
    assert!(w.forced());
    assert_eq!(w.pause(), SilenceAction::Release);
    assert!(!w.forced());
    assert_eq!(w.pause(), SilenceAction::None);
}

/// The run of audible blocks as the live watch counts it.
#[test]
fn the_audible_run_counts_blocks_in_a_row_up_to_the_last_one_ready() {
    let mut r = AudibleRun::default();
    // Playhead 100, the engines have 100..130 ready: silent to 119, audible from 120.
    assert_eq!(r.next(100, 64), 100);
    for b in 100..130 {
        r.block(b, b >= 120);
    }
    // Ten audible blocks, but the first is 200 ms ahead: not yet.
    assert_eq!(r.blocks(100), 0);
    // A look later: 130..140 audible too; the run starts 100 ms ahead: it counts, all 20.
    assert_eq!(r.next(110, 64), 130);
    for b in 130..140 {
        r.block(b, true);
    }
    assert_eq!(r.blocks(110), 20);
    // A silent block ends it, whatever came before.
    r.block(140, false);
    assert_eq!(r.blocks(110), 0);
    r.block(141, true);
    assert_eq!(r.blocks(140), 1);
    // A block that does not follow the last one starts afresh.
    r.block(150, true);
    assert_eq!(r.blocks(150), 1);
    // The watch fell behind (the playhead passed what was looked at): from the playhead.
    assert_eq!(r.next(400, 64), 400);
    r.block(400, true);
    assert_eq!(r.blocks(400), 1);
    // A run that lies wholly behind the playhead (the engines stopped rendering) is none.
    assert_eq!(r.blocks(401), 0);
    // The playhead moved back a long way: afresh, from the playhead.
    assert_eq!(r.next(200, 64), 200);
    assert_eq!(r.blocks(200), 0);
}

// --- the silence gate: every decision of a look ------------------------------------------------

/// A look at `ms` after `t0`, the programme playing an engine and observable.
fn look(t0: Instant, ms: u64, peak: f32, engine: Option<f32>) -> Look {
    Look {
        stopped: false,
        stop_list_fresh: true,
        engine_source: true,
        observable: Seen::Yes,
        peak_db: peak,
        engine_peak_db: engine,
        engine_audible_blocks: engine.map_or(0, run_for),
        now: t0 + Duration::from_millis(ms),
    }
}

/// Looks every 100 ms from `from_ms` to `to_ms`, each made by `f`; the decisions that are
/// not (None, Leave), with their instants.
fn run(g: &mut SilenceGate, from_ms: u64, to_ms: u64, f: impl Fn(u64) -> Look) -> Vec<(u64, SilenceAction, LeaseWrite)> {
    (from_ms..to_ms)
        .step_by(100)
        .filter_map(|ms| match g.decide(&f(ms)) {
            (SilenceAction::None, LeaseWrite::Leave) => None,
            (a, l) => Some((ms, a, l)),
        })
        .collect()
}

const SILENT: f32 = f32::NEG_INFINITY;

/// Forces a gate with `seconds` of silence, at `seconds * 1000` ms.
fn forced_gate(t0: Instant, seconds: u32) -> SilenceGate {
    let mut g = SilenceGate::new(seconds, -60.0);
    let end = u64::from(seconds) * 1_000 + 100;
    let d = run(&mut g, 0, end, |ms| look(t0, ms, SILENT, Some(SILENT)));
    assert_eq!(d, [(end - 100, SilenceAction::ForceFallback, LeaseWrite::Renew)]);
    g
}

#[test]
fn gate_renews_the_lease_every_second_while_forced_and_releases_it() {
    let t0 = Instant::now();
    let mut g = forced_gate(t0, 20);
    // The output plays the fallback (not an engine) while forced: still judged, by the engines' level.
    let fallback = |ms| Look { engine_source: false, ..look(t0, ms, -20.0, Some(SILENT)) };
    let d = run(&mut g, 20_100, 23_000, fallback);
    assert_eq!(
        d,
        [(21_000, SilenceAction::None, LeaseWrite::Renew), (22_000, SilenceAction::None, LeaseWrite::Renew)]
    );
    // Engines audible again: released at that look, the lease set to 0.
    let d = run(&mut g, 23_000, 26_000, |ms| Look { engine_source: false, ..look(t0, ms, -20.0, Some(-20.0)) });
    assert_eq!(d, [(23_000, SilenceAction::Release, LeaseWrite::Release)], "{d:?}");
    assert!(!g.forced());
    assert_eq!(run(&mut g, 26_000, 30_000, |ms| look(t0, ms, -20.0, Some(-20.0))), []);
}

#[test]
fn gate_a_stop_is_never_silence_and_releases_at_once() {
    let t0 = Instant::now();
    let mut g = SilenceGate::new(20, -60.0);
    let stopped = |ms| Look { stopped: true, ..look(t0, ms, SILENT, None) };
    assert_eq!(run(&mut g, 0, 60_000, stopped), []);
    let mut g = forced_gate(t0, 20);
    assert_eq!(run(&mut g, 20_100, 20_200, stopped), [(20_100, SilenceAction::Release, LeaseWrite::Release)]);
    assert!(!g.forced());
}

#[test]
fn gate_a_source_other_than_an_engine_is_not_counted() {
    let t0 = Instant::now();
    let mut g = SilenceGate::new(20, -60.0);
    // The fallback or silence on the output (not forced): the on-fallback alarm's business.
    let other = |ms| Look { engine_source: false, ..look(t0, ms, SILENT, Some(SILENT)) };
    assert_eq!(run(&mut g, 0, 60_000, other), []);
    // Back on an engine: counted from there.
    let d = run(&mut g, 60_000, 80_100, |ms| look(t0, ms, SILENT, Some(SILENT)));
    assert_eq!(d, [(80_000, SilenceAction::ForceFallback, LeaseWrite::Renew)]);
}

#[test]
fn gate_an_output_not_seen_playing_is_not_judged() {
    let t0 = Instant::now();
    let mut g = SilenceGate::new(20, -60.0);
    let unseen = |ms| Look { observable: Seen::No, ..look(t0, ms, SILENT, None) };
    // A dead or stuck output keeps its last levels: never counted as silence.
    assert_eq!(run(&mut g, 0, 60_000, unseen), []);
    // 15 s silent, one look not seen, 15 s more: the count started again.
    assert_eq!(run(&mut g, 60_000, 75_000, |ms| look(t0, ms, SILENT, Some(SILENT))), []);
    assert_eq!(run(&mut g, 75_000, 75_100, unseen), []);
    assert_eq!(run(&mut g, 75_100, 90_000, |ms| look(t0, ms, SILENT, Some(SILENT))), []);
    // Forced, then the output is not seen playing: released at once, the lease set to 0.
    let mut g = forced_gate(t0, 20);
    assert_eq!(run(&mut g, 20_100, 20_200, unseen), [(20_100, SilenceAction::Release, LeaseWrite::Release)]);
    assert!(!g.forced());
    assert_eq!(run(&mut g, 20_200, 60_000, unseen), []);
}

#[test]
fn gate_an_unknown_level_is_not_silence() {
    let t0 = Instant::now();
    let mut g = SilenceGate::new(20, -60.0);
    assert_eq!(run(&mut g, 0, 60_000, |ms| look(t0, ms, f32::NAN, Some(SILENT))), []);
    // Forced: a NaN engine level is an unreadable one, never "audible".
    let mut g = forced_gate(t0, 20);
    let d = run(&mut g, 20_100, 25_000, |ms| look(t0, ms, -20.0, Some(f32::NAN)));
    assert!(d.iter().all(|x| x.1 == SilenceAction::None), "{d:?}");
    assert!(g.forced());
}

#[test]
fn gate_an_unreadable_engine_level_releases_after_10_s_and_counts_again() {
    let t0 = Instant::now();
    let mut g = forced_gate(t0, 20);
    let blind = |ms| look(t0, ms, SILENT, None);
    let ms_after = 20_100 + UNREADABLE_RELEASE_AFTER.as_millis() as u64;
    let d = run(&mut g, 20_100, ms_after + 200, blind);
    let released: Vec<_> = d.iter().filter(|x| x.1 != SilenceAction::None).collect();
    assert_eq!(released, [&(ms_after + 100, SilenceAction::Release, LeaseWrite::Release)], "{d:?}");
    // Still silent: forced again after another 20 s.
    let d = run(&mut g, ms_after + 200, ms_after + 20_400, blind);
    assert_eq!(d, [(ms_after + 20_200, SilenceAction::ForceFallback, LeaseWrite::Renew)]);
}

#[test]
fn gate_not_yet_known_counts_nothing_and_keeps_a_force() {
    let t0 = Instant::now();
    // Not forced: the first looks after a start (the playhead not seen moving yet) count nothing.
    let mut g = SilenceGate::new(1, -60.0);
    let unknown = |ms| Look { observable: Seen::NotYetKnown, ..look(t0, ms, f32::NAN, None) };
    assert_eq!(run(&mut g, 0, 5_000, unknown), []);
    // Resumed forced: kept and renewed every second, never released for it.
    let mut g = SilenceGate::new(20, -60.0);
    g.resume_forced();
    let d = run(&mut g, 0, 2_100, unknown);
    assert_eq!(
        d,
        [
            (0, SilenceAction::None, LeaseWrite::Renew),
            (1_000, SilenceAction::None, LeaseWrite::Renew),
            (2_000, SilenceAction::None, LeaseWrite::Renew)
        ]
    );
    assert!(g.forced());
    // Then seen not playing: released at once.
    let no = |ms| Look { observable: Seen::No, ..look(t0, ms, SILENT, None) };
    assert_eq!(run(&mut g, 2_100, 2_200, no), [(2_100, SilenceAction::Release, LeaseWrite::Release)]);
}

#[test]
fn gate_resumed_forced_renews_at_the_first_look() {
    let t0 = Instant::now();
    let mut g = SilenceGate::new(20, -60.0);
    g.resume_forced();
    assert!(g.forced());
    let fallback = |ms| Look { engine_source: false, ..look(t0, ms, -20.0, Some(SILENT)) };
    assert_eq!(run(&mut g, 0, 1_000, fallback), [(0, SilenceAction::None, LeaseWrite::Renew)]);
}

// --- the log folder ---------------------------------------------------------------------------

const DAY: time::Date = date!(2026 - 12 - 11);

fn log_for(station: &str, title: &str) -> Log {
    let items = (0..3)
        .map(|i| Item {
            id: format!("i{i}"),
            kind: Kind::Song,
            audio: Some("music/one.wav".into()),
            time: datetime!(2026-12-11 10:00 UTC),
            timing: if i == 0 { Timing::Hard } else { Timing::None },
            segue: Segue::Cue,
            droppable: false,
            hour: None,
            break_id: None,
            title: Some(format!("{title} {i}")),
            artist: None,
            command: None,
        })
        .collect();
    Log { station: station.into(), date: DAY, items }
}

fn folder() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("wtst");
    fs::create_dir_all(dir.join("logs")).unwrap();
    (tmp, dir)
}

#[test]
fn settled_valid_log_is_published_once() {
    let (_tmp, dir) = folder();
    let file = dir.join("logs/2026-12-11.json");
    fs::write(&file, to_json(&log_for("wtst", "First"))).unwrap();
    let before = fs::read(&file).unwrap();
    let mut f = LogFolder::new(&dir, "wtst");
    let t = 180_000_000_000;
    assert!(f.poll(t, t + 3, 30).is_empty(), "seen for the first time");
    assert!(f.poll(t + 499, t + 502, 30).is_empty(), "unchanged for under 5 s");
    let ev = f.poll(t + 500, t + 503, 30);
    let [LogFolderEvent::Published(p)] = ev.as_slice() else { panic!("{ev:?}") };
    assert_eq!((p.date, p.version, p.from_block), (DAY, 1, t + 503 + 30 + 200));
    assert!(f.poll(t + 600, t + 603, 30).is_empty(), "handled once");
    let list = aired_log::read_published(&dir.join("state")).unwrap();
    assert_eq!(list.len(), 1);
    // The file dropped in is never changed.
    assert_eq!(fs::read(&file).unwrap(), before);
    // A new folder memory (a supervisor restart) finds it already published: unchanged.
    let mut g = LogFolder::new(&dir, "wtst");
    assert!(g.poll(t + 700, t + 703, 30).is_empty());
    let ev = g.poll(t + 1_200, t + 1_203, 30);
    assert!(matches!(ev.as_slice(), [LogFolderEvent::Unchanged(p)] if p.version == 1), "{ev:?}");
    // An edit is published as the next version once it has settled.
    fs::write(&file, to_json(&log_for("wtst", "Second"))).unwrap();
    assert!(f.poll(t + 1_300, t + 1_303, 30).is_empty());
    let ev = f.poll(t + 1_800, t + 1_803, 30);
    assert!(matches!(ev.as_slice(), [LogFolderEvent::Published(p)] if p.version == 2), "{ev:?}");
}

#[test]
fn half_written_log_waits() {
    let (_tmp, dir) = folder();
    let file = dir.join("logs/2026-12-11.json");
    let text = to_json(&log_for("wtst", "Whole"));
    let (head, tail) = text.split_at(text.len() / 2);
    fs::write(&file, head).unwrap();
    let mut f = LogFolder::new(&dir, "wtst");
    let t = 180_000_000_000;
    assert!(f.poll(t, t, 30).is_empty());
    // The rest arrives 3 s later: the 5 s start again from there.
    fs::write(&file, format!("{head}{tail}")).unwrap();
    assert!(f.poll(t + 300, t + 300, 30).is_empty());
    assert!(f.poll(t + 600, t + 600, 30).is_empty(), "changed 3 s ago");
    let ev = f.poll(t + 800, t + 800, 30);
    assert!(matches!(ev.as_slice(), [LogFolderEvent::Published(_)]), "{ev:?}");
}

#[test]
fn wrong_station_log_is_invalid() {
    let (_tmp, dir) = folder();
    fs::write(dir.join("logs/2026-12-11.json"), to_json(&log_for("kxyz", "Other"))).unwrap();
    // A log whose date is not its file name, and a file that is not a log at all.
    fs::write(dir.join("logs/2026-12-12.json"), to_json(&log_for("wtst", "Misnamed"))).unwrap();
    fs::write(dir.join("logs/notes.json"), "not a log").unwrap();
    let mut f = LogFolder::new(&dir, "wtst");
    let t = 180_000_000_000;
    assert!(f.poll(t, t, 30).is_empty());
    let mut ev = f.poll(t + 500, t + 500, 30);
    ev.sort_by_key(|e| format!("{e:?}"));
    let invalid: Vec<(String, String)> = ev
        .iter()
        .map(|e| match e {
            LogFolderEvent::Invalid { file, reason } => (file.clone(), reason.clone()),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(invalid.len(), 3, "{invalid:?}");
    assert_eq!(invalid[0].0, "2026-12-11.json");
    assert!(invalid[0].1.contains("kxyz") && invalid[0].1.contains("wtst"), "{}", invalid[0].1);
    assert_eq!(invalid[1].0, "2026-12-12.json");
    assert!(invalid[1].1.contains("2026-12-11"), "{}", invalid[1].1);
    assert_eq!(invalid[2].0, "notes.json");
    // Reported once, not on every pass; nothing was published.
    assert!(f.poll(t + 1_000, t + 1_000, 30).is_empty());
    assert!(aired_log::read_published(&dir.join("state")).unwrap().is_empty());
}

#[test]
fn a_deleted_or_renamed_log_is_reported_gone() {
    let (_tmp, dir) = folder();
    fs::write(dir.join("logs/2026-12-11.json"), to_json(&log_for("kxyz", "Other"))).unwrap();
    fs::write(dir.join("logs/2026-12-12.json"), to_json(&log_for("wtst", "Misnamed"))).unwrap();
    let mut f = LogFolder::new(&dir, "wtst");
    let t = 180_000_000_000;
    assert!(f.poll(t, t, 30).is_empty());
    assert_eq!(f.poll(t + 500, t + 500, 30).len(), 2);
    // Staff delete one and rename the other.
    fs::remove_file(dir.join("logs/2026-12-11.json")).unwrap();
    fs::rename(dir.join("logs/2026-12-12.json"), dir.join("logs/old-2026-12-12.json")).unwrap();
    let mut ev = f.poll(t + 600, t + 600, 30);
    ev.sort_by_key(LogFolderEvent::file);
    assert_eq!(
        ev,
        [
            LogFolderEvent::Gone { file: "2026-12-11.json".into() },
            LogFolderEvent::Gone { file: "2026-12-12.json".into() },
        ]
    );
    assert!(f.poll(t + 700, t + 700, 30).is_empty(), "reported once");
    // The renamed file is a new file, judged once it has settled.
    let ev = f.poll(t + 1_100, t + 1_100, 30);
    assert!(matches!(ev.as_slice(), [LogFolderEvent::Invalid { file, .. }] if file == "old-2026-12-12.json"), "{ev:?}");
}

#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_read_reports_nothing_gone() {
    use std::os::unix::fs::PermissionsExt;
    let (_tmp, dir) = folder();
    fs::write(dir.join("logs/2026-12-11.json"), to_json(&log_for("kxyz", "Other"))).unwrap();
    let mut f = LogFolder::new(&dir, "wtst");
    let t = 180_000_000_000;
    assert!(f.poll(t, t, 30).is_empty());
    assert_eq!(f.poll(t + 500, t + 500, 30).len(), 1);
    let logs = dir.join("logs");
    fs::set_permissions(&logs, fs::Permissions::from_mode(0o000)).unwrap();
    let unreadable = fs::read_dir(&logs).is_err();
    let ev = f.poll(t + 600, t + 600, 30);
    fs::set_permissions(&logs, fs::Permissions::from_mode(0o755)).unwrap();
    if unreadable {
        assert!(ev.is_empty(), "a failed look reports nothing: {ev:?}");
    }
    // Tried again next time: the file is still there and still handled.
    assert!(f.poll(t + 700, t + 700, 30).is_empty());
    // A folder that is not there at all has no files: they are gone.
    fs::remove_dir_all(&logs).unwrap();
    assert_eq!(f.poll(t + 800, t + 800, 30), [LogFolderEvent::Gone { file: "2026-12-11.json".into() }]);
}

#[test]
fn a_file_too_large_to_be_a_log_is_not_read() {
    let (_tmp, dir) = folder();
    let file = dir.join("logs/2026-12-11.json");
    // Sparse: 21 MB long without writing it.
    fs::File::create(&file).unwrap().set_len(21 * 1024 * 1024).unwrap();
    let mut f = LogFolder::new(&dir, "wtst");
    let t = 180_000_000_000;
    assert!(f.poll(t, t, 30).is_empty());
    let ev = f.poll(t + 500, t + 500, 30);
    let [LogFolderEvent::Invalid { reason, .. }] = ev.as_slice() else { panic!("{ev:?}") };
    assert!(reason.contains("too large to be a log"), "{reason}");
}

/// The stop list is read from disk by another thread. While it has not been checked for a few
/// seconds (a slow or failing disk), a Stop may not have been seen: the silence is counted but
/// the fallback is never forced over what may be a deliberate stop.
#[test]
fn no_force_begins_on_a_stale_stop_list() {
    let t0 = Instant::now();
    let mut g = SilenceGate::new(20, -50.0);
    let stale = |ms| Look { stop_list_fresh: false, ..look(t0, ms, SILENT, Some(SILENT)) };
    assert!(run(&mut g, 0, 40_000, stale).is_empty(), "forced on a stale stop list");
    assert!(!g.forced());
    // Fresh again and not stopped: the silence has lasted, so the force begins on that look.
    let d = run(&mut g, 40_000, 40_100, |ms| look(t0, ms, SILENT, Some(SILENT)));
    assert_eq!(d, [(40_000, SilenceAction::ForceFallback, LeaseWrite::Renew)]);

    // The same, but the fresh list says the station is stopped: nothing, and the count is gone.
    let mut g = SilenceGate::new(20, -50.0);
    assert!(run(&mut g, 0, 40_000, stale).is_empty());
    let stopped = |ms| Look { stopped: true, ..look(t0, ms, SILENT, None) };
    assert!(run(&mut g, 40_000, 41_000, stopped).is_empty());
    // Back to the log, silent: 20 s are counted from here, not from before.
    let d = run(&mut g, 41_000, 62_000, |ms| look(t0, ms, SILENT, Some(SILENT)));
    assert_eq!(d.first().map(|x| x.0), Some(61_000), "{d:?}");

    // A force in place is not ended by a stale list.
    let mut g = SilenceGate::new(20, -50.0);
    run(&mut g, 0, 20_100, |ms| look(t0, ms, SILENT, Some(SILENT)));
    assert!(g.forced());
    let d = run(&mut g, 20_100, 30_000, stale);
    assert!(g.forced() && d.iter().all(|x| x.1 == SilenceAction::None), "{d:?}");
    // Sound during a stale spell ends the count.
    let mut g = SilenceGate::new(20, -50.0);
    run(&mut g, 0, 15_000, stale);
    run(&mut g, 15_000, 15_200, |ms| Look { stop_list_fresh: false, ..look(t0, ms, -20.0, Some(-20.0)) });
    assert!(run(&mut g, 15_200, 30_000, |ms| look(t0, ms, SILENT, Some(SILENT))).is_empty());
}
