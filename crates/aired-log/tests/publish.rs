//! Published log versions: `state/logs.jsonl` and `state/logs/<date>.v<N>.json`.

use std::fs;
use std::io::Write;
use std::path::Path;

use aired_log::{
    Item, Kind, LOGS_LIST, Log, LogError, Published, Segue, Timing, in_force, load_version, publish,
    publish_checked, publish_reporting, read_published, version_path,
};
use time::Date;
use time::macros::date;

const DAY: Date = date!(2026 - 06 - 01);

fn log(date: Date, songs: &[&str]) -> Log {
    let items = songs
        .iter()
        .enumerate()
        .map(|(n, s)| Item {
            id: format!("i{n}"),
            kind: Kind::Song,
            audio: Some(format!("music/{s}.wav")),
            time: date.with_hms(10, n as u8, 0).unwrap().assume_utc(),
            timing: if n == 0 { Timing::Hard } else { Timing::None },
            segue: Segue::Cue,
            droppable: false,
            hour: Some(10),
            break_id: None,
            title: None,
            artist: None,
            command: None,
        })
        .collect();
    Log { station: "test-station".into(), date, items }
}

fn list_text(state: &Path) -> String {
    fs::read_to_string(state.join(LOGS_LIST)).unwrap()
}

#[test]
fn publish_numbers_versions_and_is_idempotent() {
    let tmp = tempfile::tempdir().unwrap();
    // Nothing exists yet: publish makes state/ and state/logs/.
    let state = tmp.path().join("state");
    let a = log(DAY, &["a", "b"]);
    let p1 = publish(&state, &a, 100).unwrap();
    assert_eq!(p1, Published { date: DAY, version: 1, from_block: 100, fnv: a.fnv() });
    assert_eq!(load_version(&state, &p1).unwrap(), a);
    assert_eq!(aired_log::parse(&fs::read_to_string(version_path(&state, DAY, 1)).unwrap()).unwrap(), a);

    // The same log again is a no-op, whatever from_block it asks for.
    assert_eq!(publish(&state, &a, 500).unwrap(), p1);
    assert_eq!(read_published(&state).unwrap(), vec![p1.clone()]);

    let b = log(DAY, &["c"]);
    let p2 = publish(&state, &b, 200).unwrap();
    assert_eq!((p2.version, p2.from_block, p2.fnv), (2, 200, b.fnv()));
    let other = log(DAY.next_day().unwrap(), &["a"]);
    let p3 = publish(&state, &other, 0).unwrap();
    assert_eq!(p3.version, 1, "versions count per date");
    // Back to the first log: not the newest version of its date, so a new version.
    let p4 = publish(&state, &a, 300).unwrap();
    assert_eq!(p4.version, 3);
    assert_eq!(read_published(&state).unwrap(), vec![p1.clone(), p2.clone(), p3.clone(), p4.clone()]);
    assert_eq!(load_version(&state, &p2).unwrap(), b);

    // A version file nobody listed (a writer that died after taking its number) is never
    // overwritten: the next publish takes the number after it.
    fs::write(version_path(&state, DAY, 4), "left by a writer that died").unwrap();
    let p5 = publish(&state, &b, 400).unwrap();
    assert_eq!(p5.version, 5);
    assert_eq!(fs::read_to_string(version_path(&state, DAY, 4)).unwrap(), "left by a writer that died");

    // An invalid log is refused and nothing is written.
    let before = list_text(&state);
    let empty = Log { station: "test-station".into(), date: DAY, items: Vec::new() };
    let err = publish(&state, &empty, 0).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput, "{err}");
    assert_eq!(list_text(&state), before);

    // One whole line per version; no temporary files left behind.
    assert_eq!(list_text(&state).lines().count(), 5);
    assert!(list_text(&state).ends_with('\n'));
    for entry in fs::read_dir(state.join("logs")).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        assert!(name.ends_with(".json"), "{name}");
    }

    // A version whose file no longer matches the list's fnv is refused.
    let path = version_path(&state, DAY, 2);
    let text = fs::read_to_string(&path).unwrap().replace("music/c.wav", "music/d.wav");
    fs::write(&path, text).unwrap();
    assert!(matches!(load_version(&state, &p2), Err(LogError::FnvMismatch { .. })), "{:?}", load_version(&state, &p2));
    fs::remove_file(&path).unwrap();
    assert!(matches!(load_version(&state, &p2), Err(LogError::NotFound(_))));
    // Any other read failure is an I/O error.
    fs::create_dir(&path).unwrap();
    assert!(matches!(load_version(&state, &p2), Err(LogError::Io(_))));
}

fn p(date: Date, version: u32, from_block: u64) -> Published {
    Published { date, version, from_block, fnv: u64::from(version) }
}

#[test]
fn in_force_picks_newest_at_or_before() {
    let day2 = DAY.next_day().unwrap();
    // v3 was written before v2's line (two writers), with an earlier from_block.
    let list = vec![p(day2, 1, 200), p(DAY, 1, 0), p(DAY, 3, 50), p(DAY, 2, 100)];
    assert_eq!(in_force(&list, 0), vec![p(DAY, 1, 0)]);
    assert_eq!(in_force(&list, 49), vec![p(DAY, 1, 0)]);
    assert_eq!(in_force(&list, 50), vec![p(DAY, 3, 50)]);
    // v2 comes into force at 100 by its from_block, but v3 is newer.
    assert_eq!(in_force(&list, 150), vec![p(DAY, 3, 50)]);
    // Ordered by date.
    assert_eq!(in_force(&list, 200), vec![p(DAY, 3, 50), p(day2, 1, 200)]);
    assert_eq!(in_force(&[], 200), Vec::new());
    assert_eq!(in_force(&[p(day2, 1, 10)], 9), Vec::new());
}

#[test]
fn unfinished_list_line_ignored() {
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("state");
    assert_eq!(read_published(&state).unwrap(), Vec::new(), "no list yet: empty");
    let p1 = publish(&state, &log(DAY, &["a"]), 0).unwrap();
    // A line that is not a version, then a writer that died part-way through its line.
    let mut f = fs::OpenOptions::new().append(true).open(state.join(LOGS_LIST)).unwrap();
    f.write_all(b"{\"not\":\"a version\"}\n{\"date\":\"2026-06-01\",\"vers").unwrap();
    drop(f);
    assert_eq!(read_published(&state).unwrap(), vec![p1.clone()]);
    // The next publish ends that half line first, so its own line is whole.
    let p2 = publish(&state, &log(DAY, &["b"]), 10).unwrap();
    assert_eq!(p2.version, 2);
    assert_eq!(read_published(&state).unwrap(), vec![p1, p2]);
}

/// `publish_reporting` says whether it wrote a version: a new log yes, the identical log again
/// no (even asking for the same from_block as the version it returns), a changed log yes.
#[test]
fn publish_reporting_says_whether_a_version_was_written() {
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("state");
    let a = log(DAY, &["a"]);
    let (p1, wrote) = publish_reporting(&state, &a, 100).unwrap();
    assert!(wrote);
    assert_eq!(p1.version, 1);
    assert_eq!(publish_reporting(&state, &a, 100).unwrap(), (p1.clone(), false));
    assert_eq!(publish_reporting(&state, &a, 300).unwrap(), (p1, false));
    let (p2, wrote) = publish_reporting(&state, &log(DAY, &["b"]), 100).unwrap();
    assert!(wrote);
    assert_eq!((p2.version, p2.from_block), (2, 100));
    assert_eq!(read_published(&state).unwrap().len(), 2);
}

/// A power cut can leave the list naming a version whose file is empty or missing (the list
/// line was synced, the rename was not). Handing the same log in again must repair it, not
/// answer "unchanged".
#[test]
fn publish_repairs_a_lost_version() {
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("state");
    let a = log(DAY, &["a", "b"]);
    let p1 = publish(&state, &a, 100).unwrap();
    // Emptied: what the placeholder looks like when the rename was lost.
    fs::write(version_path(&state, DAY, 1), b"").unwrap();
    assert!(load_version(&state, &p1).is_err());
    let (p2, wrote) = publish_reporting(&state, &a, 300).unwrap();
    assert!(wrote, "the same log was taken for unchanged although its version cannot be read");
    assert_eq!((p2.version, p2.from_block, p2.fnv), (2, 300, a.fnv()));
    assert_eq!(load_version(&state, &p2).unwrap(), a);
    // Now it is whole: again a no-op.
    assert_eq!(publish_reporting(&state, &a, 500).unwrap(), (p2.clone(), false));

    // Missing altogether: the same.
    fs::remove_file(version_path(&state, DAY, 2)).unwrap();
    let (p3, wrote) = publish_reporting(&state, &a, 700).unwrap();
    assert!(wrote);
    assert_eq!(p3.version, 3);
    assert_eq!(load_version(&state, &p3).unwrap(), a);
}

/// `check_for_air`: a log whose first item has no fixed time is valid (it publishes) but is
/// not fit to be played cleanly.
#[test]
fn check_for_air_wants_a_hard_first_item() {
    let good = log(DAY, &["a", "b"]);
    assert!(aired_log::check_for_air(&good).is_ok());
    let mut soft = good.clone();
    soft.items[0].timing = Timing::Soft;
    assert!(matches!(aired_log::check_for_air(&soft), Err(LogError::FirstItemNotHard)));
    let mut none = good.clone();
    none.items[0].timing = Timing::None;
    none.items[1].timing = Timing::Hard;
    let e = aired_log::check_for_air(&none).unwrap_err();
    assert!(e.to_string().contains("no fixed time"), "{e}");
    // Still a valid log: it can be published.
    let tmp = tempfile::tempdir().unwrap();
    assert!(publish(&tmp.path().join("state"), &none, 1).is_ok());
}

/// A version in force from a block the station may already have played is refused, before
/// anything is written; at or past the floor it is published as by `publish_reporting`.
#[test]
fn publish_checked_refuses_a_block_below_the_floor() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let a = log(DAY, &["a"]);
    let e = publish_checked(&state, &a, 250, 1_000).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
    assert!(e.to_string().contains("may already have played"), "{e}");
    assert!(read_published(&state).unwrap().is_empty());
    assert!(!state.join("logs").exists());
    let (p, wrote) = publish_checked(&state, &a, 1_000, 1_000).unwrap();
    assert!(wrote);
    assert_eq!((p.version, p.from_block), (1, 1_000));
    // The same log again is "unchanged", whatever the floor: nothing would be written.
    assert_eq!(publish_checked(&state, &a, 5, 1_000_000).unwrap(), (p, false));
}

/// What a person reads says times, never blocks: the refusal names when the log would have
/// taken over and the earliest time it could have.
#[test]
fn publish_checked_says_times_in_plain_words() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    // 2026-12-11 14:03:01 and 14:03:09 UTC.
    let at = |h: u64, m: u64, sec: u64| (1_796_947_200 + h * 3600 + m * 60 + sec) * 100;
    let e = publish_checked(&state, &log(DAY, &["a"]), at(14, 3, 1), at(14, 3, 9)).unwrap_err().to_string();
    assert!(e.contains("2026-12-11 14:03:01 UTC") && e.contains("2026-12-11 14:03:09 UTC"), "{e}");
    assert!(e.contains("nothing was published"), "{e}");
    for word in ["block", "blocks", "playhead", "ring", "segment", "lease"] {
        assert!(!e.split(|c: char| !c.is_alphanumeric()).any(|w| w.eq_ignore_ascii_case(word)), "{word:?} in {e}");
    }
}
