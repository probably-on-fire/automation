//! Crash records and the skips they lead to: an item is skipped only after two crash episodes
//! while it was being decoded within ten minutes. Both engines dying in one event is one
//! episode; a run that started after an episode began and then died on the item opens another.

use std::fs;
use std::path::Path;
use std::sync::{Arc, Barrier};

use aired_engine::{
    CRASH_WINDOW_NS, CRASHES_FILE, CrashRecord, INFLIGHT_SIZE, InflightRecord, KILLS_FILE, SKIP_DELAY_BLOCKS,
    append_crash, episodes, inflight_path, mark_deliberate_kill, read_crashes, record_crash_and_decide,
};
use aired_render::{SKIPS_FILE, Skip, append_skip, read_skips};
use aired_ring::wall_ns;
use time::Date;
use time::macros::date;

const DAY: Date = date!(2026 - 06 - 01);

fn state() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

/// Run `run_id` of this role died inside a decoder call for `id`.
fn died_decoding(dir: &Path, role: &str, run_id: u64, id: &str) {
    let mut rec = InflightRecord::open(dir, role).unwrap();
    rec.start_run(run_id);
    rec.begin(DAY, id);
}

fn skip(id: &str, from_block: u64) -> Skip {
    Skip { log_date: DAY, item_id: id.into(), from_block }
}

/// A crash record of a run that started a second before it was recorded.
fn crash(role: &str, run_id: u64, id: &str, wall_ns: u64) -> CrashRecord {
    let run_started_ns = wall_ns.saturating_sub(1_000_000_000);
    CrashRecord { role: role.into(), log_date: DAY, item_id: id.into(), run_id, wall_ns, run_started_ns }
}

fn skips(dir: &Path) -> Vec<Skip> {
    read_skips(dir).unwrap()
}

#[test]
fn one_crash_records_but_does_not_skip() {
    let dir = state();
    died_decoding(dir.path(), "a", 11, "x");
    let before = wall_ns();
    assert_eq!(record_crash_and_decide(dir.path(), "a", 1_000).unwrap(), vec![]);
    let crashes = read_crashes(dir.path());
    assert_eq!(crashes.len(), 1);
    let c = &crashes[0];
    assert_eq!((c.role.as_str(), c.log_date, c.item_id.as_str(), c.run_id), ("a", DAY, "x", 11));
    assert!(c.wall_ns >= before && c.wall_ns <= wall_ns());
    assert!(skips(dir.path()).is_empty());
    // The record is idle now, under a new run: deciding again records nothing more.
    let rec = InflightRecord::open(dir.path(), "a").unwrap();
    assert_eq!(rec.decoding(), None);
    assert_ne!(rec.run_id(), 11);
    drop(rec);
    assert_eq!(record_crash_and_decide(dir.path(), "a", 1_000).unwrap(), vec![]);
    assert_eq!(read_crashes(dir.path()).len(), 1);
}

/// Both engines killed at once while decoding one item (KillBoth, a power cut, a supervisor
/// killing both): one episode, no skip. Their restarted runs dying on it again: a second
/// episode, and the item is skipped.
#[test]
fn both_roles_killed_at_once_is_one_episode() {
    let dir = state();
    died_decoding(dir.path(), "a", 1, "x");
    died_decoding(dir.path(), "b", 2, "x");
    assert_eq!(record_crash_and_decide(dir.path(), "a", 1_000).unwrap(), vec![]);
    assert_eq!(record_crash_and_decide(dir.path(), "b", 1_000).unwrap(), vec![]);
    assert_eq!(read_crashes(dir.path()).len(), 2);
    assert!(skips(dir.path()).is_empty());
    // The restarted runs (which took their records over after recording) die on x again.
    died_decoding(dir.path(), "a", 3, "x");
    died_decoding(dir.path(), "b", 4, "x");
    let want = vec![skip("x", 3_000 + SKIP_DELAY_BLOCKS)];
    assert_eq!(record_crash_and_decide(dir.path(), "a", 3_000).unwrap(), want);
    assert_eq!(record_crash_and_decide(dir.path(), "b", 3_000).unwrap(), vec![], "already skipped");
    assert_eq!(skips(dir.path()), want);
}

#[test]
fn episode_rule() {
    let r = |wall_ns, run_started_ns| CrashRecord {
        role: "a".into(),
        log_date: DAY,
        item_id: "x".into(),
        run_id: wall_ns,
        wall_ns,
        run_started_ns,
    };
    let (a, b, c, d) = (r(100, 10), r(101, 20), r(200, 150), r(201, 100));
    assert_eq!(episodes(&[]), 0);
    assert_eq!(episodes(&[&a]), 1);
    // Both started before the first record: one event.
    assert_eq!(episodes(&[&b, &a]), 1);
    // A run that started after the first record was written: a new episode.
    assert_eq!(episodes(&[&a, &b, &c]), 2);
    // Started at the very moment the episode opened: not after it.
    assert_eq!(episodes(&[&a, &d]), 1);
    // Episodes chain: each new one is judged against the record that opened the one before.
    assert_eq!(episodes(&[&a, &c, &r(300, 199), &r(400, 250)]), 3);
}

/// An engine killed during a later run's catch-up of another engine's crash.
#[test]
fn both_roles_crashing_on_item_skips_it() {
    let dir = state();
    died_decoding(dir.path(), "a", 1, "x");
    assert_eq!(record_crash_and_decide(dir.path(), "a", 1_000).unwrap(), vec![]);
    // b's run started after a's crash was recorded.
    died_decoding(dir.path(), "b", 2, "x");
    let want = vec![skip("x", 2_000 + SKIP_DELAY_BLOCKS)];
    assert_eq!(record_crash_and_decide(dir.path(), "b", 2_000).unwrap(), want);
    assert_eq!(skips(dir.path()), want);
}

#[test]
fn same_role_twice_skips_it() {
    let dir = state();
    died_decoding(dir.path(), "a", 1, "x");
    assert_eq!(record_crash_and_decide(dir.path(), "a", 1_000).unwrap(), vec![]);
    died_decoding(dir.path(), "a", 2, "y");
    assert_eq!(record_crash_and_decide(dir.path(), "a", 2_000).unwrap(), vec![]);
    died_decoding(dir.path(), "a", 3, "x");
    let want = vec![skip("x", 3_000 + SKIP_DELAY_BLOCKS)];
    assert_eq!(record_crash_and_decide(dir.path(), "a", 3_000).unwrap(), want);
    assert_eq!(skips(dir.path()), want);
}

#[test]
fn retried_check_counts_one_crash_once() {
    let dir = state();
    died_decoding(dir.path(), "a", 7, "x");
    record_crash_and_decide(dir.path(), "a", 1_000).unwrap();
    // As if that check had failed before setting the record idle, and is retried.
    died_decoding(dir.path(), "a", 7, "x");
    assert_eq!(record_crash_and_decide(dir.path(), "a", 1_100).unwrap(), vec![]);
    assert_eq!(read_crashes(dir.path()).len(), 1);
    assert!(skips(dir.path()).is_empty());

    // A check that fails for real (the skip list cannot be written) leaves the record as it
    // was; the retry neither counts the crash again nor misses the skip.
    died_decoding(dir.path(), "b", 8, "x");
    fs::create_dir(dir.path().join(SKIPS_FILE)).unwrap();
    assert!(record_crash_and_decide(dir.path(), "b", 2_000).is_err());
    assert!(InflightRecord::open(dir.path(), "b").unwrap().decoding().is_some());
    fs::remove_dir(dir.path().join(SKIPS_FILE)).unwrap();
    assert_eq!(record_crash_and_decide(dir.path(), "b", 2_000).unwrap(), vec![skip("x", 2_000 + SKIP_DELAY_BLOCKS)]);
    assert_eq!(read_crashes(dir.path()).len(), 2);
}

#[test]
fn old_crash_outside_window_does_not_count() {
    let dir = state();
    let old = wall_ns() - CRASH_WINDOW_NS - 60_000_000_000;
    append_crash(dir.path(), &crash("b", 1, "x", old)).unwrap();
    append_crash(dir.path(), &crash("a", 2, "x", old)).unwrap();
    died_decoding(dir.path(), "a", 3, "x");
    assert_eq!(record_crash_and_decide(dir.path(), "a", 1_000).unwrap(), vec![]);
    assert!(skips(dir.path()).is_empty());
    assert_eq!(read_crashes(dir.path()).len(), 3);
}

#[test]
fn crash_from_the_future_does_not_count() {
    let dir = state();
    // Recorded before the clock was stepped back an hour.
    append_crash(dir.path(), &crash("b", 1, "x", wall_ns() + 3_600_000_000_000)).unwrap();
    died_decoding(dir.path(), "a", 2, "x");
    assert_eq!(record_crash_and_decide(dir.path(), "a", 1_000).unwrap(), vec![]);
}

#[test]
fn existing_skip_is_not_duplicated() {
    let dir = state();
    append_skip(dir.path(), &skip("x", 500)).unwrap();
    died_decoding(dir.path(), "a", 1, "x");
    assert_eq!(record_crash_and_decide(dir.path(), "a", 1_000).unwrap(), vec![]);
    died_decoding(dir.path(), "b", 2, "x");
    assert_eq!(record_crash_and_decide(dir.path(), "b", 2_000).unwrap(), vec![]);
    assert_eq!(skips(dir.path()), vec![skip("x", 500)]);
    // A skip for another item, or for x on another day, does not stop one for y.
    let other = Skip { log_date: DAY.next_day().unwrap(), item_id: "y".into(), from_block: 9 };
    append_skip(dir.path(), &other).unwrap();
    died_decoding(dir.path(), "a", 3, "y");
    record_crash_and_decide(dir.path(), "a", 3_000).unwrap();
    died_decoding(dir.path(), "b", 4, "y");
    assert_eq!(
        record_crash_and_decide(dir.path(), "b", 4_000).unwrap(),
        vec![skip("y", 4_000 + SKIP_DELAY_BLOCKS)]
    );
}

#[test]
fn clean_exit_leaves_no_marker() {
    let dir = state();
    let mut rec = InflightRecord::open(dir.path(), "a").unwrap();
    rec.start_run(1);
    rec.begin(DAY, "x");
    assert_eq!(rec.decoding(), Some((DAY, "x".to_string())));
    // The decoder call returned (and the process then stopped, cleanly or killed while idle).
    rec.end();
    drop(rec);
    assert_eq!(InflightRecord::open(dir.path(), "a").unwrap().decoding(), None);
    assert_eq!(record_crash_and_decide(dir.path(), "a", 1_000).unwrap(), vec![]);
    assert!(read_crashes(dir.path()).is_empty());
}

#[test]
fn torn_marker_file_is_ignored() {
    let dir = state();
    let path = inflight_path(dir.path(), "a");
    // Wrong size, then the right size with a wrong magic.
    for junk in [vec![0xa5u8; 37], vec![0x01u8; INFLIGHT_SIZE]] {
        fs::write(&path, &junk).unwrap();
        assert_eq!(record_crash_and_decide(dir.path(), "a", 1_000).unwrap(), vec![]);
        assert!(read_crashes(dir.path()).is_empty());
        let bytes = fs::read(&path).unwrap();
        assert_eq!(bytes.len(), INFLIGHT_SIZE, "recreated");
        assert_eq!(&bytes[..4], b"AIIF");
    }
}

#[test]
fn record_layout_is_as_documented() {
    let dir = state();
    let mut rec = InflightRecord::open(dir.path(), "b").unwrap();
    rec.start_run_at(0x0102_0304_0506_0708, 0x1112_1314_1516_1718);
    rec.begin(DAY, "song-7");
    drop(rec);
    let b = fs::read(inflight_path(dir.path(), "b")).unwrap();
    assert_eq!(b.len(), 168);
    assert_eq!(&b[0..4], b"AIIF");
    assert_eq!(u32::from_le_bytes(b[4..8].try_into().unwrap()), 2);
    assert_eq!(u64::from_le_bytes(b[8..16].try_into().unwrap()), 0x0102_0304_0506_0708);
    assert_eq!(u32::from_le_bytes(b[16..20].try_into().unwrap()), 1);
    assert_eq!(&b[20..30], b"2026-06-01");
    assert_eq!(b[30], 6);
    assert_eq!(&b[31..37], b"song-7");
    assert_eq!(u64::from_le_bytes(b[160..168].try_into().unwrap()), 0x1112_1314_1516_1718);
}

/// The dead run's start is carried into its crash record.
#[test]
fn crash_record_carries_the_dead_runs_start() {
    let dir = state();
    let mut rec = InflightRecord::open(dir.path(), "a").unwrap();
    rec.start_run_at(5, 123_456);
    rec.begin(DAY, "x");
    drop(rec);
    record_crash_and_decide(dir.path(), "a", 1_000).unwrap();
    assert_eq!(read_crashes(dir.path())[0].run_started_ns, 123_456);
    // The record's next run starts now, after the crash was recorded.
    let rec = InflightRecord::open(dir.path(), "a").unwrap();
    assert!(rec.run_started_ns() >= read_crashes(dir.path())[0].wall_ns);
}

/// A run from before the machine last booted died "decoding": a power cut, not a crash.
#[cfg(target_os = "linux")]
#[test]
fn records_from_before_boot_do_not_count() {
    let dir = state();
    let before_boot = 1_000_000_000; // 1970: certainly before this boot
    let mut rec = InflightRecord::open(dir.path(), "a").unwrap();
    rec.start_run_at(1, before_boot);
    rec.begin(DAY, "x");
    drop(rec);
    assert_eq!(record_crash_and_decide(dir.path(), "a", 1_000).unwrap(), vec![]);
    let mut rec = InflightRecord::open(dir.path(), "b").unwrap();
    rec.start_run_at(2, before_boot + 1);
    rec.begin(DAY, "x");
    drop(rec);
    assert_eq!(record_crash_and_decide(dir.path(), "b", 1_000).unwrap(), vec![]);
    // Both recorded (for the record), neither counted; a run of this boot is the first episode.
    assert_eq!(read_crashes(dir.path()).len(), 2);
    died_decoding(dir.path(), "a", 3, "x");
    assert_eq!(record_crash_and_decide(dir.path(), "a", 1_000).unwrap(), vec![]);
}

/// A wrong-sized record file is recreated with written zeros, not as a hole.
#[cfg(unix)]
#[test]
fn recreated_record_is_allocated() {
    use std::os::unix::fs::MetadataExt;
    let dir = state();
    let path = inflight_path(dir.path(), "a");
    fs::write(&path, [1u8; 7]).unwrap();
    drop(InflightRecord::open(dir.path(), "a").unwrap());
    let m = fs::metadata(&path).unwrap();
    assert_eq!(m.len(), INFLIGHT_SIZE as u64);
    assert!(m.blocks() * 512 >= INFLIGHT_SIZE as u64);
}

#[test]
fn torn_crash_line_is_ignored() {
    let dir = state();
    let rec = crash("b", 1, "x", wall_ns());
    append_crash(dir.path(), &rec).unwrap();
    // A writer died in the middle of a line.
    let path = dir.path().join(CRASHES_FILE);
    let mut bytes = fs::read(&path).unwrap();
    bytes.extend_from_slice(br#"{"role":"b","log_date":"2026-06-01","item_id":"x","run"#);
    fs::write(&path, bytes).unwrap();
    assert_eq!(read_crashes(dir.path()), vec![rec.clone()]);
    // The next record is still read whole, and with the earlier one makes a skip.
    died_decoding(dir.path(), "a", 2, "x");
    assert_eq!(record_crash_and_decide(dir.path(), "a", 10).unwrap(), vec![skip("x", 10 + SKIP_DELAY_BLOCKS)]);
    assert_eq!(read_crashes(dir.path()).len(), 2);
}

#[test]
fn concurrent_deciders_yield_one_effective_skip() {
    for round in 0..40 {
        let dir = Arc::new(state());
        // An earlier episode on x; then both engines' runs, started since, die on it at once.
        let earlier = wall_ns() - 1_000_000_000;
        append_crash(dir.path(), &crash("a", 9, "x", earlier)).unwrap();
        died_decoding(dir.path(), "a", 1, "x");
        died_decoding(dir.path(), "b", 2, "x");
        let barrier = Arc::new(Barrier::new(2));
        let deciders: Vec<_> = ["a", "b"]
            .into_iter()
            .map(|role| {
                let (dir, barrier) = (dir.clone(), barrier.clone());
                std::thread::spawn(move || {
                    barrier.wait();
                    record_crash_and_decide(dir.path(), role, 7_000).unwrap()
                })
            })
            .collect();
        let decided: Vec<Skip> = deciders.into_iter().flat_map(|d| d.join().unwrap()).collect();
        let want = skip("x", 7_000 + SKIP_DELAY_BLOCKS);
        // At least one of them saw both crashes; whatever both wrote names the same item from
        // the same block, which the renderer treats as one skip.
        assert!(!decided.is_empty(), "round {round}: neither decider skipped x");
        let skips = skips(dir.path());
        assert!((1..=2).contains(&skips.len()), "round {round}: {skips:?}");
        assert!(skips.iter().all(|s| *s == want), "round {round}: {skips:?}");
        assert_eq!(read_crashes(dir.path()).len(), 3, "round {round}");
    }
}

/// A run the supervisor killed on purpose (and said so in `kills.jsonl` first) did not crash,
/// whatever its record says it was decoding: no crash record, no episode, no skip.
#[test]
fn deliberately_killed_runs_are_not_crashes() {
    let dir = state();
    for run_id in [1, 2] {
        died_decoding(dir.path(), "a", run_id, "x");
        mark_deliberate_kill(dir.path(), "a", run_id).unwrap();
        assert_eq!(record_crash_and_decide(dir.path(), "a", 1_000).unwrap(), vec![]);
    }
    assert!(read_crashes(dir.path()).is_empty());
    assert!(skips(dir.path()).is_empty());
    // The mark names one role and run: b's run 3 and a's run 3 are not excused by it.
    mark_deliberate_kill(dir.path(), "b", 3).unwrap();
    died_decoding(dir.path(), "a", 3, "x");
    assert_eq!(record_crash_and_decide(dir.path(), "a", 2_000).unwrap(), vec![]);
    assert_eq!(read_crashes(dir.path()).len(), 1);
    // A second real crash is a second episode: the rule is otherwise unchanged.
    died_decoding(dir.path(), "a", 4, "x");
    assert_eq!(record_crash_and_decide(dir.path(), "a", 3_000).unwrap(), vec![skip("x", 3_000 + SKIP_DELAY_BLOCKS)]);
    // One line per mark, written whole.
    let text = fs::read_to_string(dir.path().join(KILLS_FILE)).unwrap();
    assert_eq!(text.lines().count(), 3);
    assert!(text.lines().all(|l| serde_json::from_str::<serde_json::Value>(l).is_ok()), "{text}");
}

/// A crash recorded before the mark was read (an older engine, or a check that ran first)
/// still does not count as an episode once its run is marked.
#[test]
fn marked_runs_never_count_as_episodes() {
    let dir = state();
    let now = wall_ns();
    append_crash(dir.path(), &crash("b", 9, "x", now - 2_000_000_000)).unwrap();
    mark_deliberate_kill(dir.path(), "b", 9).unwrap();
    died_decoding(dir.path(), "a", 10, "x");
    assert_eq!(record_crash_and_decide(dir.path(), "a", 1_000).unwrap(), vec![], "b's killed run made an episode");
}
