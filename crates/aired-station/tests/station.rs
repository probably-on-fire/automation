//! One station's start decisions from the files an earlier supervisor (or a dead process) left,
//! with no Aired program to run: every start fails (a `died` with a reason), which shows that a
//! start was tried, and nothing real is ever started or signalled.

use aired_station::procs::{Kind, ProcState, child_record_path, spawning_marker_path};
use aired_station::settings::{self, Settings};
use aired_station::{Station, StationEvent};
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn wall_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64
}

/// Settings for one station `wtst` in `root` (runtime folder `run`, one null output).
fn settings(root: &Path) -> Settings {
    fs::create_dir_all(root.join("wtst/state")).unwrap();
    let text = r#"{"runtime_dir": "run", "stations": [{"id": "wtst", "dir": "wtst",
        "outputs": [{"name": "main", "backend": "null", "device": "Null Output"}]}]}"#;
    settings::parse(text, root).unwrap()
}

/// An engine status record (the engine's 64-byte format) naming `pid` with `heartbeat_ms`.
fn plant_status(state_dir: &Path, role: &str, pid: u32, heartbeat_ms: u64) {
    let mut b = vec![0u8; aired_engine::STATUS_SIZE];
    b[0..4].copy_from_slice(b"AIST");
    b[4..8].copy_from_slice(&1u32.to_le_bytes());
    b[8..16].copy_from_slice(&2u64.to_le_bytes());
    b[16..24].copy_from_slice(&7u64.to_le_bytes());
    b[24..28].copy_from_slice(&pid.to_le_bytes());
    b[40..48].copy_from_slice(&heartbeat_ms.to_le_bytes());
    fs::write(aired_engine::status_path(state_dir, role), b).unwrap();
    let st = aired_engine::read_status(state_dir, role).expect("planted record reads back");
    assert_eq!((st.pid, st.heartbeat_ms), (pid, heartbeat_ms));
}

/// A station that is stopped (every process it started stopped) when the test ends, however
/// it ends.
#[cfg(unix)]
struct Stopping(Station);

#[cfg(unix)]
impl Drop for Stopping {
    fn drop(&mut self) {
        self.0.stop();
    }
}

fn of<'a>(events: &'a [StationEvent], kind: &Kind) -> Vec<&'a StationEvent> {
    events.iter().filter(|e| e.kind() == Some(kind)).collect()
}

fn tried_to_start(events: &[StationEvent], kind: &Kind) -> bool {
    of(events, kind).iter().any(|e| matches!(e, StationEvent::Died { code: None, .. }))
}

#[test]
fn a_status_record_naming_another_program_is_ignored() {
    let tmp = tempfile::tempdir().unwrap();
    let s = settings(tmp.path());
    let state = tmp.path().join("wtst/state");
    // This test process is alive but is not aired-engine; one heartbeat fresh, one stale.
    plant_status(&state, "a", std::process::id(), wall_ms());
    plant_status(&state, "b", std::process::id(), wall_ms() - 60_000);
    let no_programs = tempfile::tempdir().unwrap();
    let mut st = Station::start(&s.stations[0], &s, no_programs.path());
    let events = st.tick(Instant::now());
    for kind in [Kind::EngineA, Kind::EngineB] {
        assert!(!of(&events, &kind).iter().any(|e| matches!(e, StationEvent::Unknown { .. })), "{events:?}");
        assert!(tried_to_start(&events, &kind), "{kind} was not started: {events:?}");
    }
}

#[test]
fn a_young_spawning_marker_is_waited_for_and_an_old_one_removed() {
    let tmp = tempfile::tempdir().unwrap();
    let s = settings(tmp.path());
    let rt = &s.runtime_dir;
    let young = spawning_marker_path(rt, "wtst", &Kind::EngineA);
    let old = spawning_marker_path(rt, "wtst", &Kind::EngineB);
    fs::create_dir_all(young.parent().unwrap()).unwrap();
    fs::write(&young, format!("{}\n", wall_ms() - 5_000)).unwrap();
    fs::write(&old, format!("{}\n", wall_ms() - 40_000)).unwrap();

    let no_programs = tempfile::tempdir().unwrap();
    let t0 = Instant::now();
    let mut st = Station::start(&s.stations[0], &s, no_programs.path());
    let events = st.tick(t0);
    // The old marker: removed, the engine started (here: tried).
    assert!(tried_to_start(&events, &Kind::EngineB), "{events:?}");
    assert!(!old.exists());
    // The young one: nothing started, nothing reported, until the marker is 30 s old.
    assert!(of(&events, &Kind::EngineA).is_empty(), "{events:?}");
    let a = st.procs().iter().find(|p| p.kind() == &Kind::EngineA).unwrap();
    assert_eq!(a.state(), ProcState::WaitingForSpawn);
    assert!(young.exists());
    // Ticks a second apart (a longer gap would extend the wait by the time not watched).
    let mut later = Vec::new();
    for step in 1..=24 {
        later.extend(st.tick(t0 + Duration::from_secs(step)));
    }
    assert!(of(&later, &Kind::EngineA).is_empty(), "{later:?}");
    // By 26 s after the start the marker is over 30 s old.
    let mut events = st.tick(t0 + Duration::from_secs(25));
    events.extend(st.tick(t0 + Duration::from_secs(26)));
    assert!(tried_to_start(&events, &Kind::EngineA), "{events:?}");
    assert!(!young.exists());
}

#[test]
fn a_failed_start_leaves_no_marker_and_no_record() {
    let tmp = tempfile::tempdir().unwrap();
    let s = settings(tmp.path());
    let no_programs = tempfile::tempdir().unwrap();
    let mut st = Station::start(&s.stations[0], &s, no_programs.path());
    let events = st.tick(Instant::now());
    for kind in [Kind::Output("main".into()), Kind::EngineA, Kind::EngineB, Kind::Fallback, Kind::Library] {
        assert!(tried_to_start(&events, &kind), "{events:?}");
        assert!(!spawning_marker_path(&s.runtime_dir, "wtst", &kind).exists(), "{kind}");
        assert!(!child_record_path(&s.runtime_dir, "wtst", &kind).exists(), "{kind}");
    }
}

/// A child record that cannot be written is reported, and the process is supervised anyway.
#[cfg(unix)]
#[test]
fn a_child_record_that_cannot_be_written_is_reported() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let s = settings(tmp.path());
    // A stand-in library: a script that sleeps (its own child, stopped by `stop` below).
    let bin = tempfile::tempdir().unwrap();
    let lib = bin.path().join("aired-library");
    fs::write(&lib, "#!/bin/sh\nexec sleep 30\n").unwrap();
    fs::set_permissions(&lib, fs::Permissions::from_mode(0o755)).unwrap();
    // A folder where its record goes: the rename onto it fails.
    let record = child_record_path(&s.runtime_dir, "wtst", &Kind::Library);
    fs::create_dir_all(&record).unwrap();

    // Stopped by the guard if anything below panics.
    let mut st = Stopping(Station::start(&s.stations[0], &s, bin.path()));
    let events = st.0.tick(Instant::now());
    let lib_events = of(&events, &Kind::Library);
    let Some(StationEvent::Started { pid, .. }) = lib_events.first() else { panic!("{events:?}") };
    assert!(
        lib_events.iter().any(|e| matches!(e, StationEvent::RecordFailed { pid: p, error, .. } if p == pid && !error.is_empty())),
        "{events:?}"
    );
    let p = st.0.procs().iter().find(|p| p.kind() == &Kind::Library).unwrap();
    assert_eq!(p.pid(), Some(*pid));
    assert!(!spawning_marker_path(&s.runtime_dir, "wtst", &Kind::Library).exists());
    st.0.stop();
    assert!(!aired_station::os::alive(*pid));
}
