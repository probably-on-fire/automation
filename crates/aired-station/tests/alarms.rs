//! Alarms (the active set and its history), the silence watch and the log folder, driven by
//! values and instants: nothing here sleeps or runs a process.

use aired_log::{Item, Kind, Log, Segue, Timing, to_json};
use aired_station::alarms::{ALARMS_FILE, Alarms, Severity, SilenceAction, SilenceWatch};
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
    let lines = history(dir.path());
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!((lines[1]["event"].as_str(), lines[1]["key"].as_str()), (Some("cleared"), Some("no-log")));
    assert_eq!(lines[1]["count"], 2);
    // Raised again after the clear: a new alarm, a new line.
    a.raise("no-log", Severity::Critical, "There is no log for now.");
    assert_eq!(a.active()[0].count, 1);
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
    assert_eq!(history(dir.path()).last().unwrap()["event"], "cleared");
}

#[test]
fn the_history_is_rotated_never_lost() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = Alarms::open(dir.path(), None);
    a.raise("k0", Severity::Info, "Something to note.");
    // Room for three lines a file: six lines rotate once.
    let line = fs::metadata(dir.path().join(ALARMS_FILE)).unwrap().len();
    a.set_history_limit(3 * line + 2);
    for i in 1..6 {
        a.raise(&format!("k{i}"), Severity::Info, "Something to note.");
    }
    let rotated = dir.path().join(format!("{ALARMS_FILE}.1"));
    let old = fs::read_to_string(&rotated).unwrap().lines().count();
    assert_eq!((old, history(dir.path()).len()), (3, 3));
    assert!(fs::metadata(dir.path().join(ALARMS_FILE)).unwrap().len() <= 3 * line + 2);
    // An alarm raised before the rotation and still active is found (and cleared) on start.
    drop(a);
    let _a = Alarms::open(dir.path(), None);
    let cleared = history(dir.path()).iter().filter(|l| l["reason"] == "supervisor restarted").count();
    assert_eq!(cleared, 6);
}

// --- the silence watch ------------------------------------------------------------------------

fn tick(w: &mut SilenceWatch, t0: Instant, from_s: u64, to_s: u64, peak: f32, engine: f32) -> Vec<(u64, SilenceAction)> {
    (from_s..to_s)
        .flat_map(|s| (0..10).map(move |k| s * 1000 + k * 100))
        .filter_map(|ms| match w.observe(peak, engine, t0 + Duration::from_millis(ms)) {
            SilenceAction::None => None,
            a => Some((ms, a)),
        })
        .collect()
}

#[test]
fn silence_forces_after_20_s_and_releases_after_2_s() {
    let t0 = Instant::now();
    let mut w = SilenceWatch::new(20, -60.0);
    assert_eq!(tick(&mut w, t0, 0, 5, -20.0, -20.0), []);
    // Silent from 5 s: forced once 20 s of it have passed, not before.
    let forced = tick(&mut w, t0, 5, 30, f32::NEG_INFINITY, f32::NEG_INFINITY);
    assert_eq!(forced, [(25_000, SilenceAction::ForceFallback)]);
    assert!(w.forced());
    // While forced, only the engines' own level counts: the output's (the fallback) does not.
    assert_eq!(tick(&mut w, t0, 30, 40, -20.0, -90.0), []);
    // The engines are audible again from 40 s: released 2 s later.
    let released = tick(&mut w, t0, 40, 45, -20.0, -20.0);
    assert_eq!(released, [(42_000, SilenceAction::Release)]);
    assert!(!w.forced());
    // Audible for under 2 s does not release.
    let mut w = SilenceWatch::new(20, -60.0);
    tick(&mut w, t0, 0, 21, -100.0, -100.0);
    assert!(w.forced());
    assert_eq!(tick(&mut w, t0, 21, 22, -20.0, -20.0), []);
    assert_eq!(tick(&mut w, t0, 22, 23, -20.0, -100.0), []);
    assert!(w.forced());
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
