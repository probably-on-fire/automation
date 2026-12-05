//! Crash records and the skips they lead to: an item is skipped only after two crashes while it
//! was being decoded (both engines, or one engine in two runs) within ten minutes.

use std::fs;
use std::path::Path;
use std::sync::{Arc, Barrier};

use aired_engine::{
    CRASH_WINDOW_NS, CRASHES_FILE, CrashRecord, INFLIGHT_SIZE, InflightRecord, SKIP_DELAY_BLOCKS,
    append_crash, inflight_path, read_crashes, record_crash_and_decide,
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

fn crash(role: &str, run_id: u64, id: &str, wall_ns: u64) -> CrashRecord {
    CrashRecord { role: role.into(), log_date: DAY, item_id: id.into(), run_id, wall_ns }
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
    assert!(read_skips(dir.path()).is_empty());
    // The record is idle now, under a new run: deciding again records nothing more.
    let rec = InflightRecord::open(dir.path(), "a").unwrap();
    assert_eq!(rec.decoding(), None);
    assert_ne!(rec.run_id(), 11);
    drop(rec);
    assert_eq!(record_crash_and_decide(dir.path(), "a", 1_000).unwrap(), vec![]);
    assert_eq!(read_crashes(dir.path()).len(), 1);
}

#[test]
fn both_roles_crashing_on_item_skips_it() {
    let dir = state();
    died_decoding(dir.path(), "a", 1, "x");
    assert_eq!(record_crash_and_decide(dir.path(), "a", 1_000).unwrap(), vec![]);
    died_decoding(dir.path(), "b", 2, "x");
    let want = vec![skip("x", 2_000 + SKIP_DELAY_BLOCKS)];
    assert_eq!(record_crash_and_decide(dir.path(), "b", 2_000).unwrap(), want);
    assert_eq!(read_skips(dir.path()), want);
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
    assert_eq!(read_skips(dir.path()), want);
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
    assert!(read_skips(dir.path()).is_empty());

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
    assert!(read_skips(dir.path()).is_empty());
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
    assert_eq!(read_skips(dir.path()), vec![skip("x", 500)]);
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
    rec.start_run(0x0102_0304_0506_0708);
    rec.begin(DAY, "song-7");
    drop(rec);
    let b = fs::read(inflight_path(dir.path(), "b")).unwrap();
    assert_eq!(b.len(), 160);
    assert_eq!(&b[0..4], b"AIIF");
    assert_eq!(u32::from_le_bytes(b[4..8].try_into().unwrap()), 1);
    assert_eq!(u64::from_le_bytes(b[8..16].try_into().unwrap()), 0x0102_0304_0506_0708);
    assert_eq!(u32::from_le_bytes(b[16..20].try_into().unwrap()), 1);
    assert_eq!(&b[20..30], b"2026-06-01");
    assert_eq!(b[30], 6);
    assert_eq!(&b[31..37], b"song-7");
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
        let skips = read_skips(dir.path());
        assert!((1..=2).contains(&skips.len()), "round {round}: {skips:?}");
        assert!(skips.iter().all(|s| *s == want), "round {round}: {skips:?}");
        assert_eq!(read_crashes(dir.path()).len(), 2, "round {round}");
    }
}
