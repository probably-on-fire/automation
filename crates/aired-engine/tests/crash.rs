//! Crash records and the skips they lead to: an item is skipped only after two crashes while
//! it was playing (both engines, or one engine twice) within ten minutes.

use std::fs;
use std::path::Path;
use std::sync::{Arc, Barrier};

use aired_engine::{
    CRASH_WINDOW_NS, CrashRecord, SKIP_DELAY_BLOCKS, append_crash, clear_inflight, inflight_path,
    read_crashes, record_crash_and_decide, write_inflight,
};
use aired_render::{Skip, append_skip, read_skips};
use aired_ring::wall_ns;
use time::Date;
use time::macros::date;

const DAY: Date = date!(2026 - 06 - 01);

fn item(id: &str) -> (Date, String) {
    (DAY, id.to_string())
}

fn state() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

/// This role's engine was playing `ids` when it died.
fn died_playing(dir: &Path, role: &str, ids: &[&str]) {
    let items: Vec<(Date, String)> = ids.iter().map(|id| item(id)).collect();
    write_inflight(dir, role, &items, wall_ns()).unwrap();
}

fn skip(id: &str, from_block: u64) -> Skip {
    Skip { log_date: DAY, item_id: id.into(), from_block }
}

#[test]
fn one_crash_records_but_does_not_skip() {
    let dir = state();
    // A crash during a segue: both sounding items are recorded.
    died_playing(dir.path(), "a", &["x", "y"]);
    let before = wall_ns();
    assert_eq!(record_crash_and_decide(dir.path(), "a", 1_000).unwrap(), vec![]);
    let crashes = read_crashes(dir.path());
    assert_eq!(crashes.len(), 2);
    for (rec, id) in crashes.iter().zip(["x", "y"]) {
        assert_eq!((rec.role.as_str(), rec.log_date, rec.item_id.as_str()), ("a", DAY, id));
        assert!(rec.wall_ns >= before && rec.wall_ns <= wall_ns());
    }
    assert!(read_skips(dir.path()).is_empty());
    // The marker is used up: deciding again records nothing more.
    assert!(!inflight_path(dir.path(), "a").exists());
    assert_eq!(record_crash_and_decide(dir.path(), "a", 1_000).unwrap(), vec![]);
    assert_eq!(read_crashes(dir.path()).len(), 2);
}

#[test]
fn both_roles_crashing_on_item_skips_it() {
    let dir = state();
    died_playing(dir.path(), "a", &["x"]);
    assert_eq!(record_crash_and_decide(dir.path(), "a", 1_000).unwrap(), vec![]);
    died_playing(dir.path(), "b", &["x"]);
    let want = vec![skip("x", 2_000 + SKIP_DELAY_BLOCKS)];
    assert_eq!(record_crash_and_decide(dir.path(), "b", 2_000).unwrap(), want);
    assert_eq!(read_skips(dir.path()), want);
}

#[test]
fn same_role_twice_skips_it() {
    let dir = state();
    died_playing(dir.path(), "a", &["x", "y"]);
    assert_eq!(record_crash_and_decide(dir.path(), "a", 1_000).unwrap(), vec![]);
    // Second time only x was sounding: y has one crash and stays.
    died_playing(dir.path(), "a", &["x"]);
    let want = vec![skip("x", 3_000 + SKIP_DELAY_BLOCKS)];
    assert_eq!(record_crash_and_decide(dir.path(), "a", 3_000).unwrap(), want);
    assert_eq!(read_skips(dir.path()), want);
}

#[test]
fn old_crash_outside_window_does_not_count() {
    let dir = state();
    let old = CrashRecord {
        role: "b".into(),
        log_date: DAY,
        item_id: "x".into(),
        wall_ns: wall_ns() - CRASH_WINDOW_NS - 60_000_000_000,
    };
    append_crash(dir.path(), &old).unwrap();
    append_crash(dir.path(), &CrashRecord { role: "a".into(), ..old.clone() }).unwrap();
    died_playing(dir.path(), "a", &["x"]);
    assert_eq!(record_crash_and_decide(dir.path(), "a", 1_000).unwrap(), vec![]);
    assert!(read_skips(dir.path()).is_empty());
    assert_eq!(read_crashes(dir.path()).len(), 3);
}

#[test]
fn existing_skip_is_not_duplicated() {
    let dir = state();
    append_skip(dir.path(), &skip("x", 500)).unwrap();
    died_playing(dir.path(), "a", &["x"]);
    assert_eq!(record_crash_and_decide(dir.path(), "a", 1_000).unwrap(), vec![]);
    died_playing(dir.path(), "b", &["x"]);
    assert_eq!(record_crash_and_decide(dir.path(), "b", 2_000).unwrap(), vec![]);
    assert_eq!(read_skips(dir.path()), vec![skip("x", 500)]);
    // A skip for another item, or for x on another day, does not stop one for x.
    let other = Skip { log_date: DAY.next_day().unwrap(), item_id: "y".into(), from_block: 9 };
    append_skip(dir.path(), &other).unwrap();
    died_playing(dir.path(), "a", &["y"]);
    record_crash_and_decide(dir.path(), "a", 3_000).unwrap();
    died_playing(dir.path(), "b", &["y"]);
    assert_eq!(
        record_crash_and_decide(dir.path(), "b", 4_000).unwrap(),
        vec![skip("y", 4_000 + SKIP_DELAY_BLOCKS)]
    );
}

#[test]
fn clean_exit_leaves_no_marker() {
    let dir = state();
    died_playing(dir.path(), "a", &["x"]);
    assert!(inflight_path(dir.path(), "a").exists());
    clear_inflight(dir.path(), "a").unwrap();
    assert!(!inflight_path(dir.path(), "a").exists());
    // Clearing a marker that is not there is fine.
    clear_inflight(dir.path(), "a").unwrap();
    assert_eq!(record_crash_and_decide(dir.path(), "a", 1_000).unwrap(), vec![]);
    assert!(read_crashes(dir.path()).is_empty());
}

#[test]
fn torn_marker_file_is_ignored() {
    let dir = state();
    let marker = inflight_path(dir.path(), "a");
    fs::write(&marker, br#"{"role":"a","items":[{"log_date":"2026-06-01","item_"#).unwrap();
    assert_eq!(record_crash_and_decide(dir.path(), "a", 1_000).unwrap(), vec![]);
    assert!(read_crashes(dir.path()).is_empty());
    assert!(!marker.exists(), "an unreadable marker is deleted");
}

#[test]
fn marker_is_role_specific_and_replaced_whole() {
    let dir = state();
    died_playing(dir.path(), "a", &["x"]);
    died_playing(dir.path(), "a", &["y"]);
    died_playing(dir.path(), "b", &["z"]);
    record_crash_and_decide(dir.path(), "a", 1_000).unwrap();
    let ids: Vec<String> = read_crashes(dir.path()).into_iter().map(|c| c.item_id).collect();
    assert_eq!(ids, vec!["y".to_string()]);
    assert!(inflight_path(dir.path(), "b").exists());
    let text = fs::read_to_string(inflight_path(dir.path(), "b")).unwrap();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["role"], "b");
    assert_eq!(v["items"][0]["log_date"], "2026-06-01");
    assert_eq!(v["items"][0]["item_id"], "z");
    assert!(v["wall_ns"].as_u64().is_some());
}

#[test]
fn torn_crash_line_is_ignored() {
    let dir = state();
    let rec = CrashRecord { role: "b".into(), log_date: DAY, item_id: "x".into(), wall_ns: wall_ns() };
    append_crash(dir.path(), &rec).unwrap();
    // A writer died in the middle of a line.
    let path = dir.path().join(aired_engine::CRASHES_FILE);
    let mut bytes = fs::read(&path).unwrap();
    bytes.extend_from_slice(br#"{"role":"b","log_date":"2026-06-01","item_id":"x","wall"#);
    fs::write(&path, bytes).unwrap();
    assert_eq!(read_crashes(dir.path()), vec![rec.clone()]);
    // The next record is still read whole, and with the earlier one makes a skip.
    died_playing(dir.path(), "a", &["x"]);
    assert_eq!(record_crash_and_decide(dir.path(), "a", 10).unwrap(), vec![skip("x", 10 + SKIP_DELAY_BLOCKS)]);
    assert_eq!(read_crashes(dir.path()).len(), 2);
}

#[test]
fn concurrent_deciders_yield_one_effective_skip() {
    for round in 0..40 {
        let dir = Arc::new(state());
        died_playing(dir.path(), "a", &["x"]);
        died_playing(dir.path(), "b", &["x"]);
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
