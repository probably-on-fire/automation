//! Gathering an hour's evidence from the run folder, judging it (on a thread of its own, so
//! a reference render never holds up a thaw or a follow-up), and keeping the taps within
//! their budget.
//!
//! **The taps.** Each output's tap (32 bytes per 10 ms block: about 11.5 MB an hour, 830 MB a
//! station over 72 h) is moved aside after each hour into `taps/<station>/h<hour>.tap`; the
//! output starts a fresh file within a second. The hour is judged from those pieces. Only the
//! last [`KEEP_PIECES`] pieces of each station are kept, and the pieces of a failed hour while
//! the kept failed pieces stay under [`FAILED_TAPS_BUDGET`]. So the taps of a 72-hour run
//! of 4 stations take at most about 140 MB + 512 MB, and the run folder (with the record,
//! the logs and the state, a few MB a day) stays under **1 GiB**.

use super::checks::{self, Command, Fault, Hour, Medians, Sample};
use crate::cmd::station::checks::{BLOCK_NS, episodes};
use aired_bakeoff::analyze::Expected;
use aired_bakeoff::content::{reference_files, render_reference};
use aired_bakeoff::procs::read_events;
use aired_output::read_taps;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// Pieces of tap kept per station (an hour is judged from its own and the one before).
pub const KEEP_PIECES: usize = 3;
/// All the kept pieces of failed hours, at most.
pub const FAILED_TAPS_BUDGET: u64 = 512 * 1024 * 1024;
/// Taps are read from this much before the hour.
const BEFORE_NS: u64 = 60_000_000_000;

/// What the judge needs to know of one station.
#[derive(Clone)]
pub struct StationFacts {
    pub id: String,
    pub dir: PathBuf,
    /// `taps/<station>`.
    pub pieces: PathBuf,
    /// The output's tap file now.
    pub live_tap: PathBuf,
    /// The output's events file (its `clock_jump` events).
    pub out_events: PathBuf,
    pub hard: Vec<(String, u64)>,
    pub lookahead_blocks: Option<u64>,
    pub silence_seconds: u32,
}

/// One hour to judge.
pub struct Job {
    pub hour: u32,
    pub from_ns: u64,
    pub to_ns: u64,
    pub stations: Vec<StationFacts>,
    pub steps: Vec<Value>,
    pub events_dir: PathBuf,
    pub medians: Option<Medians>,
    /// The medians of the hours judged before, from the second on.
    pub history: Vec<Medians>,
    pub folder_bytes: Option<u64>,
    pub baseline_folder_bytes: Option<u64>,
    pub hours_since_baseline: f64,
    pub last_hour: bool,
    /// Per station: what went wrong moving its tap aside for this hour.
    pub rotate_errors: std::collections::BTreeMap<String, String>,
}

/// The tap pieces of a station, oldest first (the live file last).
fn tap_files(st: &StationFacts) -> Vec<PathBuf> {
    let mut v = pieces(&st.pieces);
    v.push(st.live_tap.clone());
    v
}

/// `h<hour>.tap` pieces in `dir`, oldest first.
pub fn pieces(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "tap"))
        .collect();
    v.sort();
    v
}

/// Moves the live tap aside as piece `hour` (the output starts a fresh file within a second);
/// never over a piece already there (a resumed run moves hour `hour`'s tap aside again):
/// `h<hour>b.tap`, `h<hour>c.tap`... which sort after it.
pub fn rotate(st: &StationFacts, hour: u32) -> Result<(), String> {
    std::fs::create_dir_all(&st.pieces).map_err(|e| format!("{}: {e}", st.pieces.display()))?;
    let to = std::iter::once(String::new())
        .chain(('b'..='z').map(String::from))
        .map(|x| st.pieces.join(format!("h{hour:05}{x}.tap")))
        .find(|p| !p.exists())
        .ok_or_else(|| format!("{}: every name for hour {hour}'s tap is taken", st.pieces.display()))?;
    match std::fs::rename(&st.live_tap, &to) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{} -> {}: {e}", st.live_tap.display(), to.display())),
        _ => Ok(()),
    }
}

/// Keeps the last [`KEEP_PIECES`] pieces and, for a `failed` hour, copies them and the live
/// tap's start (`live`) to `kept/` while every station's kept pieces (under `taps_root`) stay
/// within `budget`; removes the rest.
pub fn trim(dir: &Path, failed: bool, live: Option<&Path>, taps_root: &Path, budget: u64) {
    let all = pieces(dir);
    let old = all.len().saturating_sub(KEEP_PIECES);
    for p in &all[..old] {
        let _ = std::fs::remove_file(p);
    }
    if failed {
        // What is kept already, by every station and every run of this folder.
        let mut kept_bytes: u64 = std::fs::read_dir(taps_root)
            .into_iter()
            .flatten()
            .flatten()
            .flat_map(|st| pieces(&st.path().join("kept")))
            .map(|p| std::fs::metadata(p).map_or(0, |m| m.len()))
            .sum();
        let keep = dir.join("kept");
        // The live tap's start holds the hour's last minutes (the judge read them from it).
        let after = live.zip(all.last()).map(|(l, last)| {
            let stem = last.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            (l.to_path_buf(), keep.join(format!("{stem}-after.tap")))
        });
        let copies = all[old..].iter().map(|p| (p.clone(), keep.join(p.file_name().unwrap_or_default()))).chain(after);
        for (from, to) in copies {
            let size = std::fs::metadata(&from).map_or(0, |m| m.len());
            if kept_bytes + size <= budget && !to.exists() && std::fs::create_dir_all(&keep).is_ok() && std::fs::copy(&from, &to).is_ok() {
                kept_bytes += size;
            }
        }
    }
}

/// Blocks held by a stop, as [from, to) ranges.
fn stops(state: &Path) -> Vec<(u64, u64)> {
    let mut holds = aired_render::read_holds(state).unwrap_or_default();
    holds.sort_by_key(|h| h.from_block);
    holds
        .iter()
        .enumerate()
        .filter(|(_, h)| h.kind == aired_render::Hold::Stop)
        .map(|(i, h)| (h.from_block, holds.get(i + 1).map_or(u64::MAX, |n| n.from_block)))
        .collect()
}

/// The record of what aired: every line of every day file.
fn aired_lines(state: &Path) -> Vec<Value> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(state.join("aired"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .collect();
    files.sort();
    files.iter().flat_map(read_events).collect()
}

/// Every supervisor's events for `station`.
fn events(dir: &Path, station: &str) -> Vec<Value> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "out"))
        .collect();
    files.sort();
    files.iter().flat_map(read_events).filter(|e| e["station"] == station).collect()
}

/// Judges `job`: `{"hour", "from_ns", "to_ns", "stations": {id: [checks]}, "figures": {id:
/// {...}}, "medians", "folder_bytes", "failed"}`.
pub fn judge(job: &Job, stop: &dyn Fn() -> bool) -> Option<Value> {
    let zero = aired_ring::checksum(&[0.0f32; 960]);
    let mut stations = serde_json::Map::new();
    let mut figures = serde_json::Map::new();
    let mut failed = false;
    for st in &job.stations {
        if stop() {
            return None;
        }
        let (lo, _) = tap_window(job);
        // From where the taps start: the outputs' block numbers run a little behind the wall.
        let blocks = lo / BLOCK_NS..job.to_ns / BLOCK_NS + 6_100;
        let (reference, reference_error): (Option<Box<dyn Expected>>, Option<String>) = match render_reference(&st.dir, blocks, stop) {
            Ok(r) => (Some(Box::new(r)), None),
            Err(e) => (None, Some(e)),
        };
        for (f, _) in reference_files(&st.dir) {
            let _ = std::fs::remove_file(f);
        }
        let h = hour_of(job, st, reference, reference_error, zero);
        let (cs, fig) = checks::judge(&h);
        failed |= cs.iter().any(|c| c.result == "fail");
        stations.insert(st.id.clone(), json!(cs));
        figures.insert(st.id.clone(), fig);
    }
    // Stopped while judging (a render cut short fails check 1 falsely): nothing is written,
    // and `--resume` judges the hour again.
    if stop() {
        return None;
    }
    Some(json!({
        "hour": job.hour, "from_ns": job.from_ns, "to_ns": job.to_ns, "stations": stations, "figures": figures,
        "medians": job.medians, "folder_bytes": job.folder_bytes, "failed": failed,
    }))
}

/// The span of the outputs' clock the taps are read from: a minute before the hour to two
/// minutes after it, and as far again as the outputs' clock was ever off (and a second).
fn tap_window(job: &Job) -> (u64, u64) {
    let off = checks::OutputClock::from_steps(&job.steps).changes.iter().map(|c| c.1.unsigned_abs()).max().unwrap_or(0) + 1_000_000_000;
    (job.from_ns.saturating_sub(BEFORE_NS + off), job.to_ns + 120 * 1_000_000_000 + off)
}

/// The output's `clock_jump` events: (from block, to block, why).
fn jump_events(path: &Path) -> Vec<(u64, u64, String)> {
    read_events(path)
        .iter()
        .filter(|e| e["kind"] == "clock_jump")
        .filter_map(|e| {
            let d: Value = serde_json::from_str(e["detail"].as_str()?).ok()?;
            Some((d["from_block"].as_u64()?, d["to_block"].as_u64()?, "clock jump (the output's clock_jump event)".to_owned()))
        })
        .collect()
}

/// Station `st`'s hour of `job`, put together from the run folder.
pub fn hour_of(job: &Job, st: &StationFacts, reference: Option<Box<dyn Expected>>, reference_error: Option<String>, zero: u64) -> Hour {
    let (lo, hi) = tap_window(job);
    let mut tap_problems: Vec<String> = job.rotate_errors.get(&st.id).into_iter().cloned().collect();
    let mut taps = Vec::new();
    for f in tap_files(st) {
        match std::fs::read(&f) {
            Ok(b) => taps.extend(read_taps(&b).into_iter().filter(|r| (lo..hi).contains(&r.wall_ns))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => tap_problems.push(format!("{}: {e}", f.display())),
        }
    }
    let faults = Fault::from_steps(&job.steps);
    {
        let state = st.dir.join("state");
        Hour {
            station: st.id.clone(),
            hour: job.hour,
            from_ns: job.from_ns,
            to_ns: job.to_ns,
            taps,
            reference,
            reference_error,
            zero,
            faults,
            hard: st.hard.clone(),
            aired: aired_lines(&state),
            stopped: stops(&state),
            commands: Command::from_steps(&job.steps, &st.id),
            lookahead_blocks: st.lookahead_blocks,
            silence_seconds: st.silence_seconds,
            alarms: episodes(&read_events(state.join("alarms.jsonl"))),
            events: events(&job.events_dir, &st.id),
            assistant: checks::AssistantTry::from_steps(&job.steps, &st.id),
            medians: job.medians.as_ref().map(|m| only(m, &st.id)),
            history: job.history.iter().map(|m| only(m, &st.id)).collect(),
            folder_bytes: job.folder_bytes,
            baseline_folder_bytes: job.baseline_folder_bytes,
            hours_since_baseline: job.hours_since_baseline,
            last_hour: job.last_hour,
            clock: checks::OutputClock::from_steps(&job.steps),
            tap_problems,
            jump_events: jump_events(&st.out_events),
        }
    }
}

/// The medians of `station`'s processes (and the supervisor, judged with every station).
fn only(m: &Medians, station: &str) -> Medians {
    m.iter().filter(|(k, _)| k.starts_with(&format!("{station} ")) || k.as_str() == "supervisor").map(|(k, v)| (k.clone(), *v)).collect()
}

/// The size of the runtime folder and the stations' state folders, the record of what aired
/// and the taps aside.
pub fn folder_bytes(rt: &Path, state_dirs: &[PathBuf]) -> u64 {
    fn walk(p: &Path, skip: &dyn Fn(&Path) -> bool) -> u64 {
        let mut n = 0;
        for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
            let path = e.path();
            if skip(&path) {
                continue;
            }
            match e.metadata() {
                Ok(m) if m.is_dir() => n += walk(&path, skip),
                Ok(m) => n += m.len(),
                Err(_) => {}
            }
        }
        n
    }
    let skip = |p: &Path| p.extension().is_some_and(|x| x == "tap") || p.file_name().is_some_and(|n| n == "aired");
    walk(rt, &skip) + state_dirs.iter().map(|d| walk(d, &skip)).sum::<u64>()
}

/// One sample of each process the run's processes list shows (Linux: memory from
/// `/proc/<pid>/status`, open files from `/proc/<pid>/fd`); empty elsewhere.
pub fn sample(procs: &[(u32, String, String, String)], wall_ns: u64) -> Vec<Sample> {
    #[cfg(target_os = "linux")]
    {
        procs
            .iter()
            .filter_map(|(pid, _program, station, kind)| {
                let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
                let kb: u64 = status.lines().find(|l| l.starts_with("VmRSS:"))?.split_whitespace().nth(1)?.parse().ok()?;
                let files = std::fs::read_dir(format!("/proc/{pid}/fd")).ok()?.count() as u64;
                let process = if kind == "supervisor" { "supervisor".to_owned() } else { format!("{station} {kind}") };
                Some(Sample { wall_ns, process, pid: *pid, rss_bytes: kb * 1024, open_files: files })
            })
            .collect()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (procs, wall_ns);
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(d: &Path) -> StationFacts {
        StationFacts {
            id: "soak-1".into(),
            dir: d.join("soak-1"),
            pieces: d.join("taps").join("soak-1"),
            live_tap: d.join("output-main.tap"),
            out_events: d.join("output-main.events.jsonl"),
            hard: Vec::new(),
            lookahead_blocks: None,
            silence_seconds: 5,
        }
    }

    fn names(dir: &Path) -> Vec<String> {
        pieces(dir).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn taps_are_moved_aside_and_kept_within_the_budget() {
        let d = tempfile::tempdir().unwrap();
        let st = facts(d.path());
        let root = d.path().join("taps");
        for h in 0..6u32 {
            std::fs::write(&st.live_tap, vec![0u8; 64]).unwrap();
            rotate(&st, h).unwrap();
            assert!(!st.live_tap.exists());
        }
        rotate(&st, 6).unwrap(); // no live file: nothing to move
        trim(&st.pieces, false, None, &root, FAILED_TAPS_BUDGET);
        assert_eq!(names(&st.pieces), ["h00003.tap", "h00004.tap", "h00005.tap"]);
        // A failed hour keeps its pieces and the live tap's start, within the budget.
        std::fs::write(&st.live_tap, vec![0u8; 32]).unwrap();
        trim(&st.pieces, true, Some(&st.live_tap), &root, FAILED_TAPS_BUDGET);
        assert_eq!(names(&st.pieces.join("kept")), ["h00003.tap", "h00004.tap", "h00005-after.tap", "h00005.tap"]);
        assert!(st.live_tap.exists(), "the live tap is copied, never moved");
    }

    #[test]
    fn the_budget_counts_what_earlier_runs_kept() {
        let d = tempfile::tempdir().unwrap();
        let st = facts(d.path());
        let root = d.path().join("taps");
        // A run before the resume kept 150 bytes (another station's).
        let other = root.join("soak-2").join("kept");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("h00001.tap"), vec![0u8; 150]).unwrap();
        std::fs::write(&st.live_tap, vec![0u8; 64]).unwrap();
        rotate(&st, 2).unwrap();
        trim(&st.pieces, true, None, &root, 200);
        assert!(names(&st.pieces.join("kept")).is_empty(), "150 + 64 is over 200");
        trim(&st.pieces, true, None, &root, 214);
        assert_eq!(names(&st.pieces.join("kept")), ["h00002.tap"]);
    }

    #[test]
    fn a_piece_is_never_moved_over_another() {
        let d = tempfile::tempdir().unwrap();
        let st = facts(d.path());
        std::fs::write(&st.live_tap, vec![1u8; 32]).unwrap();
        rotate(&st, 3).unwrap();
        // Resumed: hour 3 is judged again, its tap moved aside a second time.
        std::fs::write(&st.live_tap, vec![2u8; 32]).unwrap();
        rotate(&st, 3).unwrap();
        assert_eq!(names(&st.pieces), ["h00003.tap", "h00003b.tap"]);
        assert_eq!(std::fs::read(st.pieces.join("h00003.tap")).unwrap(), vec![1u8; 32]);
    }

    fn tap_bytes(blocks: std::ops::Range<u64>, wall: impl Fn(u64) -> u64) -> Vec<u8> {
        let mut v = Vec::new();
        for b in blocks {
            let r = aired_output::TapRecord { block_index: b, source: aired_output::Source::EngineA, checksum: b * 7, wall_ns: wall(b) };
            v.extend_from_slice(&r.to_bytes());
        }
        v
    }

    fn job(d: &Path, from_ns: u64, to_ns: u64, steps: Vec<Value>) -> Job {
        Job {
            hour: 3,
            from_ns,
            to_ns,
            stations: vec![facts(d)],
            steps,
            events_dir: d.join("supervisor-events"),
            medians: None,
            history: Vec::new(),
            folder_bytes: None,
            baseline_folder_bytes: None,
            hours_since_baseline: 0.0,
            last_hour: false,
            rotate_errors: std::collections::BTreeMap::from([("soak-1".to_owned(), "cannot move the tap aside".to_owned())]),
        }
    }

    #[test]
    fn an_hour_is_put_together_from_the_pieces_and_the_live_tap() {
        let d = tempfile::tempdir().unwrap();
        let st = facts(d.path());
        let s = 1_000_000_000;
        let (from, to) = (10_000 * s, 10_600 * s);
        // Piece 2 ends 100 s before the hour; piece 3 holds the hour; the live tap after it.
        std::fs::create_dir_all(&st.pieces).unwrap();
        let ns = |b: u64| b * BLOCK_NS;
        std::fs::write(st.pieces.join("h00002.tap"), tap_bytes(980_000..990_000, ns)).unwrap();
        std::fs::write(st.pieces.join("h00003.tap"), tap_bytes(990_000..1_060_000, ns)).unwrap();
        std::fs::write(&st.live_tap, tap_bytes(1_060_000..1_090_000, ns)).unwrap();
        std::fs::write(&st.out_events, "{\"kind\":\"clock_jump\",\"detail\":\"{\\\"from_block\\\":5,\\\"to_block\\\":1}\"}\n").unwrap();
        let steps = vec![json!({ "step": "clock-step", "result": "done", "wall_ns": from + 5 * s, "detail": { "machine_offset_ms": 500, "real_clock": false } })];
        let h = hour_of(&job(d.path(), from, to, steps), &st, None, Some("no render".into()), 0);
        // A minute before the hour (and the clock's widest step more) to two minutes after.
        let first = h.taps.first().unwrap().block_index;
        let last = h.taps.last().unwrap().block_index;
        assert!(first <= (from - 60 * s) / BLOCK_NS && first >= 980_000, "{first}");
        assert!(last >= (to + 120 * s) / BLOCK_NS - 1 && last < 1_090_000, "{last}");
        assert!(h.taps.windows(2).all(|w| w[1].block_index == w[0].block_index + 1), "in play order, none twice");
        assert_eq!(h.clock.changes, [(from + 5 * s, 500_000_000)]);
        assert_eq!(h.jump_events.len(), 1);
        assert!(h.tap_problems.iter().any(|p| p.contains("cannot move")), "{:?}", h.tap_problems);
    }

    #[test]
    fn an_interrupted_judge_gives_nothing() {
        let d = tempfile::tempdir().unwrap();
        let st = facts(d.path());
        std::fs::write(&st.live_tap, tap_bytes(0..100, |b| b * BLOCK_NS)).unwrap();
        let j = job(d.path(), 0, 1_000_000_000, Vec::new());
        assert!(judge(&j, &|| true).is_none(), "an hour judged while stopping is not written: --resume judges it again");
    }

    #[test]
    fn folder_size_leaves_out_the_record_and_the_taps() {
        let d = tempfile::tempdir().unwrap();
        let rt = d.path().join("run");
        let state = d.path().join("st").join("state");
        std::fs::create_dir_all(rt.join("soak-1")).unwrap();
        std::fs::create_dir_all(state.join("aired")).unwrap();
        std::fs::write(rt.join("soak-1").join("output-main.tap"), vec![0u8; 1000]).unwrap();
        std::fs::write(rt.join("soak-1").join("ring"), vec![0u8; 10]).unwrap();
        std::fs::write(state.join("aired").join("2026-12-11.jsonl"), vec![0u8; 500]).unwrap();
        std::fs::write(state.join("alarms.jsonl"), vec![0u8; 7]).unwrap();
        assert_eq!(folder_bytes(&rt, &[state]), 17);
    }
}
