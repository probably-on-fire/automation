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
    pub baseline: Option<Medians>,
    pub folder_bytes: Option<u64>,
    pub baseline_folder_bytes: Option<u64>,
    pub hours_since_baseline: f64,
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

/// Moves the live tap aside as piece `hour` (the output starts a fresh file within a second).
pub fn rotate(st: &StationFacts, hour: u32) -> Result<(), String> {
    std::fs::create_dir_all(&st.pieces).map_err(|e| format!("{}: {e}", st.pieces.display()))?;
    let to = st.pieces.join(format!("h{hour:05}.tap"));
    match std::fs::rename(&st.live_tap, &to) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{} -> {}: {e}", st.live_tap.display(), to.display())),
        _ => Ok(()),
    }
}

/// Keeps the last [`KEEP_PIECES`] pieces and the `failed` ones within the budget (moved to
/// `kept/`); removes the rest. Returns the bytes the kept failed pieces take.
pub fn trim(dir: &Path, failed: bool, mut kept_bytes: u64) -> u64 {
    let all = pieces(dir);
    let old = all.len().saturating_sub(KEEP_PIECES);
    for p in &all[..old] {
        let _ = std::fs::remove_file(p);
    }
    if failed {
        let keep = dir.join("kept");
        for p in &all[old..] {
            let size = std::fs::metadata(p).map_or(0, |m| m.len());
            let to = keep.join(p.file_name().unwrap_or_default());
            if kept_bytes + size <= FAILED_TAPS_BUDGET && !to.exists() && std::fs::create_dir_all(&keep).is_ok() && std::fs::copy(p, &to).is_ok() {
                kept_bytes += size;
            }
        }
    }
    kept_bytes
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
pub fn judge(job: &Job, stop: &dyn Fn() -> bool) -> Value {
    let zero = aired_ring::checksum(&[0.0f32; 960]);
    let faults = Fault::from_steps(&job.steps);
    let mut stations = serde_json::Map::new();
    let mut figures = serde_json::Map::new();
    let mut failed = false;
    for st in &job.stations {
        let (lo, hi) = (job.from_ns.saturating_sub(BEFORE_NS), job.to_ns + 120 * 1_000_000_000);
        let taps: Vec<_> = tap_files(st)
            .iter()
            .flat_map(|f| read_taps(&std::fs::read(f).unwrap_or_default()))
            .filter(|r| (lo..hi).contains(&r.wall_ns))
            .collect();
        // From where the taps start: the outputs' block numbers run a little behind the wall.
        let blocks = lo / BLOCK_NS..job.to_ns / BLOCK_NS + 6_100;
        let (reference, reference_error): (Option<Box<dyn Expected>>, Option<String>) = match render_reference(&st.dir, blocks, stop) {
            Ok(r) => (Some(Box::new(r)), None),
            Err(e) => (None, Some(e)),
        };
        for (f, _) in reference_files(&st.dir) {
            let _ = std::fs::remove_file(f);
        }
        let state = st.dir.join("state");
        let h = Hour {
            station: st.id.clone(),
            hour: job.hour,
            from_ns: job.from_ns,
            to_ns: job.to_ns,
            taps,
            reference,
            reference_error,
            zero,
            faults: faults.clone(),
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
            baseline: job.baseline.as_ref().map(|m| only(m, &st.id)),
            folder_bytes: job.folder_bytes,
            baseline_folder_bytes: job.baseline_folder_bytes,
            hours_since_baseline: job.hours_since_baseline,
        };
        let (cs, fig) = checks::judge(&h);
        failed |= cs.iter().any(|c| c.result == "fail");
        stations.insert(st.id.clone(), json!(cs));
        figures.insert(st.id.clone(), fig);
    }
    json!({
        "hour": job.hour, "from_ns": job.from_ns, "to_ns": job.to_ns, "stations": stations, "figures": figures,
        "medians": job.medians, "folder_bytes": job.folder_bytes, "failed": failed,
    })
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
                Some(Sample { wall_ns, process, rss_bytes: kb * 1024, open_files: files })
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

    #[test]
    fn taps_are_moved_aside_and_kept_within_the_budget() {
        let d = tempfile::tempdir().unwrap();
        let st = StationFacts {
            id: "soak-1".into(),
            dir: d.path().join("soak-1"),
            pieces: d.path().join("taps").join("soak-1"),
            live_tap: d.path().join("output-main.tap"),
            hard: Vec::new(),
            lookahead_blocks: None,
            silence_seconds: 5,
        };
        for h in 0..6u32 {
            std::fs::write(&st.live_tap, vec![0u8; 64]).unwrap();
            rotate(&st, h).unwrap();
            assert!(!st.live_tap.exists());
        }
        rotate(&st, 6).unwrap(); // no live file: nothing to move
        let kept = trim(&st.pieces, false, 0);
        assert_eq!(kept, 0);
        let left: Vec<String> = pieces(&st.pieces).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(left, ["h00003.tap", "h00004.tap", "h00005.tap"]);
        // A failed hour keeps its pieces, within the budget.
        let kept = trim(&st.pieces, true, 0);
        assert_eq!(kept, 3 * 64);
        assert_eq!(pieces(&st.pieces.join("kept")).len(), 3);
        assert_eq!(trim(&st.pieces, true, FAILED_TAPS_BUDGET), FAILED_TAPS_BUDGET, "over the budget: nothing more kept");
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
