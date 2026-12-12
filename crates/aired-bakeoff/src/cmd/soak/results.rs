//! The soak's results file, `soak-<host>-<start>.jsonl`: one JSON line each, written and
//! synced at once, so a run that is killed keeps everything it proved up to its last line.
//!
//! - `{"kind":"start", ...}`: the arguments, the start time, the run folder: what `--resume`
//!   needs to carry on.
//! - `{"kind":"playing", "wall_ns": ...}`: when every station first played (hour 0 starts).
//! - `{"kind":"step", "n": ..., ...}`: each step (a fault, a follow-up, a log handed in).
//! - `{"kind":"verdict", "n": ..., "result": ..., "detail": ...}`: a step judged after it ended
//!   (a disk-full fault).
//! - `{"kind":"hour", "hour": ..., "stations": {<id>: [checks]}, ...}`: each hour judged.
//! - `{"kind":"resumed", ...}`: the harness started again on this file.
//! - `{"kind":"end", "summary": ...}`: the run ended; such a file is never resumed.
//!
//! A line cut short by a kill is cut off when the file is opened again.

use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};

/// An open results file.
pub struct Journal {
    pub path: PathBuf,
}

/// What a results file holds.
#[derive(Debug, Default)]
pub struct Resumed {
    pub start: Value,
    pub playing_ns: Option<u64>,
    /// The steps, with any later verdict applied.
    pub steps: Vec<Value>,
    pub hours: Vec<Value>,
    pub ended: bool,
    /// When the last line was written (wall ns).
    pub last_ns: u64,
}

impl Resumed {
    /// The hour after the last one judged.
    pub fn next_hour(&self) -> u32 {
        self.hours.iter().filter_map(|h| h["hour"].as_u64()).max().map_or(0, |h| h as u32 + 1)
    }
}

/// `soak-<host>-<stamp>.jsonl`.
pub fn file_name(host: &str, stamp: &str) -> String {
    format!("soak-{}-{}.jsonl", aired_bakeoff::results::file_part(host), aired_bakeoff::results::file_part(stamp))
}

impl Journal {
    /// A new results file in `dir`, starting with `start` (never one that exists).
    pub fn create(dir: &Path, host: &str, stamp: &str, start: Value) -> Result<Journal, String> {
        let path = dir.join(file_name(host, stamp));
        std::fs::OpenOptions::new().write(true).create_new(true).open(&path).map_err(|e| format!("cannot create {}: {e}", path.display()))?;
        let j = Journal { path };
        j.append("start", start)?;
        Ok(j)
    }

    /// Opens a results file to carry on with it: what it holds, with a line a kill cut short
    /// cut off the file.
    pub fn open(path: &Path) -> Result<(Journal, Resumed), String> {
        let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let whole = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        if whole < bytes.len() {
            let f = std::fs::OpenOptions::new().write(true).open(path).map_err(|e| format!("{}: {e}", path.display()))?;
            f.set_len(whole as u64).and_then(|()| f.sync_all()).map_err(|e| format!("cannot cut {} back: {e}", path.display()))?;
        }
        let mut r = Resumed::default();
        for line in String::from_utf8_lossy(&bytes[..whole]).lines() {
            let Ok(mut v) = serde_json::from_str::<Value>(line) else { continue };
            r.last_ns = r.last_ns.max(v["written_ns"].as_u64().unwrap_or(0));
            let kind = v["kind"].as_str().unwrap_or("").to_owned();
            if let Some(o) = v.as_object_mut() {
                o.remove("kind");
            }
            match kind.as_str() {
                "start" => r.start = v,
                "playing" => r.playing_ns = v["wall_ns"].as_u64(),
                "step" => r.steps.push(v),
                "verdict" => {
                    if let Some(s) = v["n"].as_u64().and_then(|n| r.steps.iter_mut().find(|s| s["n"].as_u64() == Some(n))) {
                        s["started"] = s["detail"].take();
                        s["result"] = v["result"].clone();
                        s["detail"] = v["detail"].clone();
                    }
                }
                "hour" => r.hours.push(v),
                "end" => r.ended = true,
                _ => {}
            }
        }
        if r.start.is_null() {
            return Err(format!("{} has no start line: not a soak's results file", path.display()));
        }
        Ok((Journal { path: path.to_path_buf() }, r))
    }

    /// Writes one line of `kind` (synced before it returns).
    pub fn append(&self, kind: &str, mut v: Value) -> Result<(), String> {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
        if let Some(o) = v.as_object_mut() {
            o.insert("kind".into(), json!(kind));
            o.insert("written_ns".into(), json!(now));
        } else {
            v = json!({ "kind": kind, "value": v });
        }
        let mut text = serde_json::to_string(&v).map_err(|e| e.to_string())?;
        text.push('\n');
        let mut f = std::fs::OpenOptions::new().append(true).open(&self.path).map_err(|e| format!("{}: {e}", self.path.display()))?;
        f.write_all(text.as_bytes()).and_then(|()| f.sync_data()).map_err(|e| format!("cannot write {}: {e}", self.path.display()))
    }
}

/// The newest results file in `dir` for `host` that has no end line.
pub fn latest_unfinished(dir: &Path, host: &str) -> Option<PathBuf> {
    let prefix = format!("soak-{}-", aired_bakeoff::results::file_part(host));
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(&prefix) && n.to_string_lossy().ends_with(".jsonl")))
        .collect();
    files.sort();
    files.into_iter().rev().find(|p| Journal::open_read_only(p).is_some_and(|r| !r.ended))
}

impl Journal {
    fn open_read_only(path: &Path) -> Option<Resumed> {
        let text = std::fs::read_to_string(path).ok()?;
        let mut r = Resumed::default();
        for l in text.lines() {
            let Ok(v) = serde_json::from_str::<Value>(l) else { continue };
            match v["kind"].as_str() {
                Some("start") => r.start = v,
                Some("end") => r.ended = true,
                _ => {}
            }
        }
        (!r.start.is_null()).then_some(r)
    }
}

/// The hours summed: for each check, the hours it passed, failed and was not judged in; the
/// failures (hour, station, check, detail); the output faults' time off air (worst, median,
/// per station); and whether the run passed (no check failed in any hour, at least one hour
/// judged).
pub fn summarise(hours: &[Value]) -> Value {
    use std::collections::BTreeMap;
    let mut counts: BTreeMap<String, [u64; 3]> = BTreeMap::new();
    let mut failures = Vec::new();
    let mut off: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    for h in hours {
        let hour = h["hour"].as_u64().unwrap_or(0);
        for (station, checks) in h["stations"].as_object().into_iter().flatten() {
            for c in checks.as_array().into_iter().flatten() {
                let name = c["name"].as_str().unwrap_or("?").to_owned();
                let e = counts.entry(name.clone()).or_default();
                match c["result"].as_str() {
                    Some("pass") => e[0] += 1,
                    Some("not_judged") => e[2] += 1,
                    _ => {
                        e[1] += 1;
                        failures.push(json!({ "hour": hour, "station": station, "check": name, "detail": c["detail"] }));
                    }
                }
            }
            for o in h["figures"][station]["output_off_air"].as_array().into_iter().flatten() {
                off.entry(station.clone()).or_default().push(o["off_air_ms"].as_f64().unwrap_or(f64::INFINITY));
            }
        }
    }
    let off_air: BTreeMap<String, Value> = off
        .into_iter()
        .map(|(st, mut v)| {
            v.sort_by(f64::total_cmp);
            let worst = v.last().copied().filter(|w| w.is_finite());
            (st, json!({ "faults": v.len(), "worst_ms": worst, "median_ms": v.get(v.len() / 2).copied().filter(|m| m.is_finite()) }))
        })
        .collect();
    json!({
        "hours_judged": hours.len(),
        "checks": counts.into_iter().map(|(k, [p, f, n])| (k, json!({ "pass": p, "fail": f, "not_judged": n }))).collect::<serde_json::Map<_, _>>(),
        "failures": failures,
        "output_off_air": off_air,
        "passed": failures.is_empty() && !hours.is_empty(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hour(n: u64, result: &str) -> Value {
        json!({ "hour": n, "stations": { "soak-1": [ { "name": "1 engine blocks match the reference", "result": result, "detail": "" } ] },
                "figures": { "soak-1": { "output_off_air": [ { "off_air_ms": 120.0 } ] } } })
    }

    #[test]
    fn results_file_survives_a_killed_harness_and_resumes() {
        let d = tempfile::tempdir().unwrap();
        let j = Journal::create(d.path(), "test-pc", "20261211T000000Z", json!({ "seed": 7, "hours": 72 })).unwrap();
        assert!(Journal::create(d.path(), "test-pc", "20261211T000000Z", json!({})).is_err(), "never over one that exists");
        j.append("playing", json!({ "wall_ns": 1_000 })).unwrap();
        j.append("step", json!({ "n": 0, "step": "disk-full", "result": "pending", "detail": { "by": "flag" } })).unwrap();
        j.append("hour", hour(0, "pass")).unwrap();
        j.append("verdict", json!({ "n": 0, "result": "done", "detail": { "library_reported_disk_full": true } })).unwrap();
        // Killed in the middle of writing the next hour.
        let mut f = std::fs::OpenOptions::new().append(true).open(&j.path).unwrap();
        f.write_all(br#"{"kind":"hour","hour":1,"stati"#).unwrap();
        drop(f);
        drop(j);

        let path = latest_unfinished(d.path(), "test-pc").expect("an unfinished run is found");
        let (j, r) = Journal::open(&path).unwrap();
        assert_eq!(r.start["seed"], 7);
        assert_eq!(r.playing_ns, Some(1_000));
        assert_eq!(r.hours.len(), 1, "what it proved is kept; the cut line is not");
        assert_eq!(r.next_hour(), 1);
        assert!(r.last_ns > 0, "when the harness was last heard of");
        assert_eq!(r.steps[0]["result"], "done", "the verdict is applied");
        assert_eq!(r.steps[0]["started"]["by"], "flag");
        assert!(std::fs::read(&path).unwrap().ends_with(b"\n"), "the cut line is gone from the file");

        // It carries on, and ends.
        j.append("resumed", json!({ "wall_ns": 2_000 })).unwrap();
        j.append("hour", hour(1, "fail")).unwrap();
        let (_, r) = Journal::open(&path).unwrap();
        assert_eq!(r.hours.len(), 2);
        assert_eq!(r.next_hour(), 2);
        j.append("end", json!({ "summary": summarise(&r.hours) })).unwrap();
        assert!(latest_unfinished(d.path(), "test-pc").is_none(), "an ended run is never resumed");
        assert!(latest_unfinished(d.path(), "other-pc").is_none());
    }

    #[test]
    fn a_failed_check_in_any_hour_fails_the_run() {
        let s = summarise(&[hour(0, "pass"), hour(1, "not_judged")]);
        assert_eq!(s["passed"], true, "{s}");
        assert_eq!(s["output_off_air"]["soak-1"]["worst_ms"], 120.0);
        let s = summarise(&[hour(0, "pass"), hour(1, "fail"), hour(2, "pass")]);
        assert_eq!(s["passed"], false);
        assert_eq!(s["failures"][0]["hour"], 1);
        assert_eq!(s["checks"]["1 engine blocks match the reference"]["fail"], 1);
        assert_eq!(summarise(&[])["passed"], false, "nothing judged proves nothing");
    }
}
