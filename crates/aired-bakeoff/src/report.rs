//! `summary.md` from the result files in a results directory: one table per test, one row per
//! machine × backend × host API × device × exclusive × setting (the period, plus the load for
//! dropouts and the stereo pair for channels).
//!
//! Choices made here:
//! - Only `*.json` files directly in the directory are read. A file that is not JSON, not an
//!   object, or has no known `"test"` is skipped with a warning, never a crash; a missing field
//!   shows as `–`.
//! - Rows, not files, supersede each other, and only rows with the same outcome: a row that
//!   failed (an error, or nothing measured) never hides a row that measured, nor the other way
//!   round; both are shown. Within one key and outcome the latest complete (not interrupted) row
//!   is shown; an interrupted row only when no complete one exists. The rows not shown are
//!   counted under each table.
//! - The device part of the key is the device that *opened* (`device_opened`), so two requests
//!   that opened the same device share rows; a row that did not open is keyed on the name asked
//!   for, marked "(not opened)". The host API part is the one asked for. The Device column shows
//!   the same; the Host API column the one asked for, else the one opened on, else `default`.
//! - Probe rows say whether they ran in the foreground or as a background service (a file named
//!   `probe-background-*`, as the service scripts write it), and are keyed on it.
//! - Numbers inside key parts sort as numbers: period 64 before 128, outputs 1–2 before 11–12.
//! - A file that measured no rows at all (a dropouts or channels run that failed before its
//!   first row) shows one placeholder row, only while no other row for that device exists.
//! - Every table but devices has an Interrupted column: `yes (N s)` for a row cut short after N
//!   measured seconds, so a truncated row never looks like a clean one.

use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The tests, in the order their tables appear.
const TESTS: [&str; 8] = ["devices", "open-time", "dropouts", "channels", "shared-card", "unplug", "probe", "failover"];

/// One result file.
pub struct ResultFile {
    pub file: String,
    pub json: Value,
}

/// Reads every `*.json` in `dir` (sorted by name). Returns the usable results and a warning
/// per skipped file.
pub fn read_results(dir: &Path) -> std::io::Result<(Vec<ResultFile>, Vec<String>)> {
    let mut names: Vec<PathBuf> = std::fs::read_dir(dir)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("json")))
        .collect();
    names.sort();
    let mut results = Vec::new();
    let mut warnings = Vec::new();
    for p in names {
        let file = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let json = match std::fs::read_to_string(&p).map_err(|e| e.to_string()).and_then(|t| {
            serde_json::from_str::<Value>(&t).map_err(|e| e.to_string())
        }) {
            Ok(v) => v,
            Err(e) => {
                warnings.push(format!("{file}: skipped, not readable JSON ({e})"));
                continue;
            }
        };
        match json.get("test").and_then(Value::as_str) {
            Some(t) if TESTS.contains(&t) => results.push(ResultFile { file, json }),
            Some(t) => warnings.push(format!("{file}: skipped, unknown test {t:?}")),
            None => warnings.push(format!("{file}: skipped, not a bake-off result (no \"test\")")),
        }
    }
    Ok((results, warnings))
}

/// Writes `dir/summary.md`; returns its path and the warnings (also printed to stderr).
pub fn write_summary(dir: &Path) -> std::io::Result<(PathBuf, Vec<String>)> {
    let (results, warnings) = read_results(dir)?;
    for w in &warnings {
        eprintln!("aired-bakeoff report: {w}");
    }
    let path = dir.join("summary.md");
    std::fs::write(&path, render(&results, &warnings))?;
    Ok((path, warnings))
}

/// One table row with what decides whether it is shown.
struct Row {
    /// The row's key, ending with its outcome ("measured" or "failed").
    key: Vec<String>,
    /// The request (device asked for, no setting): what a placeholder row stands for.
    device_key: Vec<String>,
    placeholder: bool,
    complete: bool,
    when: (u64, String),
    cells: Vec<String>,
}

/// The whole summary.
pub fn render(results: &[ResultFile], warnings: &[String]) -> String {
    let mut md = String::from("# Bake-off summary\n");
    let hosts: std::collections::BTreeSet<&str> =
        results.iter().filter_map(|r| r.json.get("host").and_then(Value::as_str)).collect();
    if !hosts.is_empty() {
        md += &format!("\nHosts: {}\n", hosts.into_iter().collect::<Vec<_>>().join(", "));
    }
    md += &format!(
        "\n{} result files read. Per row (machine × backend × host API × device opened × exclusive × \
         setting × outcome) the latest complete result is shown; a failed row never hides a \
         measured one or the other way round.\n",
        results.len()
    );
    md += "\nHow to read the columns: **Lost blocks** are 10 ms blocks of program that never reached \
           the card; **Stalled blocks** are how far the output fell behind real time, in 10 ms \
           blocks, counted cumulatively (frozen, not called back, opening a device, or running \
           steadily slow); **Off air ms** is the wall-clock time with nothing on air, each moment \
           counted once: the stalled time plus the air time the lost blocks took. It is not lost + \
           stalled, which counts a freeze and the catch-up burst after it twice; blocks skipped or \
           fetched to catch up are lost program but no air time. **Max gap ms** is the longest \
           wait between two callbacks that fetched a block; **Blocks/s** is blocks played per \
           second of wall clock, 100 at real time (well below: slow or stopped; above: a device \
           running faster than real time). A dash means the result file predates the figure. \
           **Xruns** are whatever the backend reports: cpal reports none for WASAPI output and \
           PortAudio's WASAPI host never flags an output underflow, so 0 xruns on WASAPI means \
           nothing (the stalled column still sees a device that stops calling back). **Latency** is \
           as each backend defines it (cpal: one callback; PortAudio: the host API's claimed \
           output latency; null: one period) and is not comparable between backends. **Engines** \
           says what played the program: `stand-in` test signals (every block is known in \
           advance), or the `real` engines over generated content, judged against a fault-free \
           reference render; there, **Mismatched** counts engine blocks that differ from the \
           reference or that the reference has no audio for, **Engine blocks matched** counts \
           engine blocks that were exactly right (a real-engine run with none fails), and \
           **Gap fallback blocks** are \
           fallback blocks where the reference has no audio either (a hole in the program, the \
           right thing on air: neither lost nor off air). A `real` failover run passes only if, \
           **for engine faults**, every engine block equalled the fault-free render, no block was \
           lost and no time was off air, and fallback played only in the planted hole and while \
           both engines were down; otherwise it fails and its row's note says why. Killing or \
           freezing the **output** is off air by design for the time it takes to restart (or \
           thaw): that time is in this table's off-air and lost columns, and per fault in the \
           result file (`reports`, `totals`).\n";
    if results.is_empty() {
        md += "\nNo results yet.\n";
    }
    for test in TESTS {
        let of_test: Vec<&ResultFile> = results.iter().filter(|r| r.json["test"] == test).collect();
        if of_test.is_empty() {
            continue;
        }
        let all: Vec<Row> = of_test.iter().flat_map(|r| rows(test, r)).collect();
        let total = all.len();
        let shown = choose(all);
        md += &format!("\n## {test}\n\n");
        let header = header(test);
        md += &line(header.iter().map(|s| (*s).to_owned()));
        md += &line(header.iter().map(|_| "---".to_owned()));
        let n = shown.len();
        for r in shown {
            md += &line(r.cells);
        }
        if total > n {
            md += &format!("\n{} older or interrupted row(s) not shown.\n", total - n);
        }
    }
    if !warnings.is_empty() {
        md += "\n## Skipped files\n\n";
        for w in warnings {
            md += &format!("- {}\n", cell(w));
        }
    }
    md
}

/// The rows to show, sorted by key: per key the best (complete first, then latest); a
/// placeholder only if nothing else exists for its device.
fn choose(all: Vec<Row>) -> Vec<Row> {
    let real: std::collections::BTreeSet<Vec<String>> =
        all.iter().filter(|r| !r.placeholder).map(|r| r.device_key.clone()).collect();
    let mut best: BTreeMap<Vec<String>, Row> = BTreeMap::new();
    for r in all {
        if r.placeholder && real.contains(&r.device_key) {
            continue;
        }
        let better = best.get(&r.key).is_none_or(|b| (r.complete, &r.when) > (b.complete, &b.when));
        if better {
            best.insert(r.key.clone(), r);
        }
    }
    let mut rows: Vec<Row> = best.into_values().collect();
    rows.sort_by(|a, b| key_order(&a.key, &b.key));
    rows
}

/// The number a key part starts with, if any: `128` → 128, `11–12` → 11.
fn leading_number(s: &str) -> Option<u64> {
    let digits: &str = &s[..s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len())];
    digits.parse().ok()
}

/// Key order with parts that start with a number compared by that number first: periods 64
/// before 128, outputs 1–2 before 11–12.
fn key_order(a: &[String], b: &[String]) -> std::cmp::Ordering {
    for (x, y) in a.iter().zip(b) {
        let o = match (leading_number(x), leading_number(y)) {
            (Some(p), Some(q)) => p.cmp(&q).then_with(|| x.cmp(y)),
            _ => x.cmp(y),
        };
        if o.is_ne() {
            return o;
        }
    }
    a.len().cmp(&b.len())
}

/// All columns of a test's table.
fn header(test: &str) -> Vec<&'static str> {
    if test == "devices" {
        return vec!["Host", "Backend", "Host API", "Device", "Channels", "Default rate", "44.1 kHz", "48 kHz"];
    }
    let mut h = vec!["Host", "Backend", "Host API", "Device", "Exclusive", "Period"];
    if matches!(test, "dropouts" | "shared-card" | "probe") {
        h.push("Seconds");
    }
    h.extend(match test {
        "open-time" => vec!["Runs", "Opened", "Min ms", "Median ms", "Max ms"],
        "dropouts" => vec![
            "Load",
            "Engines",
            "Opened",
            "Xruns",
            "Lost blocks",
            "Stalled blocks",
            "Off air ms",
            "Max gap ms",
            "Blocks/s",
            "Fallback blocks",
            "Gap fallback blocks",
            "Engine blocks matched",
            "Latency ms (backend's own)",
        ],
        "channels" => vec!["Outputs", "Opened", "Heard"],
        "shared-card" => vec![
            "Channels",
            "Second opened",
            "s1 xruns",
            "s1 lost",
            "s1 stalled",
            "s1 off air ms",
            "s1 blocks/s",
            "s2 xruns",
            "s2 lost",
            "s2 stalled",
            "s2 off air ms",
            "s2 blocks/s",
        ],
        "unplug" => vec![
            "Device lost seen",
            "Reopened",
            "Seconds to reopen",
            "Seconds to audio",
            "Lost blocks",
            "Stalled blocks",
            "Off air ms",
            "Blocks/s",
        ],
        "probe" => vec![
            "Run as",
            "Opened",
            "First audio ms",
            "Xruns",
            "Lost blocks",
            "Stalled blocks",
            "Off air ms",
            "Blocks/s",
        ],
        "failover" => vec![
            "Engines",
            "Faults",
            "Lost blocks",
            "Stalled blocks",
            "Off air ms",
            "Fallback blocks",
            "Gap fallback blocks",
            "Engine blocks matched",
            "Mismatched",
            "Out of order",
            "Unattributed",
            "Worst fault off air ms",
            "Max gap ms",
            "Blocks/s",
            "Xruns",
        ],
        _ => Vec::new(),
    });
    h.extend(["Interrupted", "Note"]);
    h
}

/// The device a result or row opened (`device_opened`, if an object).
fn opened_in(v: &Value) -> Option<&Value> {
    v.get("device_opened").filter(|o| o.is_object())
}

/// A result's rows. `file` is the whole result; each measured row is `row` (the file itself
/// for one-row tests).
fn rows(test: &str, r: &ResultFile) -> Vec<Row> {
    let v = &r.json;
    let host = v["host"].as_str().unwrap_or("–").to_owned();
    let when = (v["started_wall_ns"].as_u64().unwrap_or(0), r.file.clone());
    let file_interrupted = v["interrupted"].as_bool().unwrap_or(false);
    if test == "devices" {
        return v["devices"]
            .as_array()
            .map(|a| a.as_slice())
            .unwrap_or_default()
            .iter()
            .map(|d| {
                let cells = vec![
                    host.clone(),
                    text(&d["backend"]).to_lowercase(),
                    text(&d["host_api"]),
                    text(&d["name"]),
                    text(&d["max_output_channels"]),
                    text(&d["default_sample_rate"]),
                    text(&d["supports_44k1"]),
                    text(&d["supports_48k"]),
                ];
                let key = cells[..4].to_vec();
                Row { device_key: key.clone(), key, placeholder: false, complete: true, when: when.clone(), cells }
            })
            .collect();
    }
    let settings = &v["settings"];
    let backend = text(&settings["backend"]);
    let host_api_asked = settings["host_api"].as_str();
    let asked = v["device"].as_str().unwrap_or("–");
    let exclusive = text(&settings["exclusive"]);
    // The request, for placeholder rows.
    let device_key = vec![
        host.clone(),
        backend.clone(),
        host_api_asked.unwrap_or("").to_owned(),
        asked.to_lowercase(),
        exclusive.clone(),
    ];
    // One row: its own fields first, then the file's.
    // `setting` is shown and keyed; `extra` is keyed only (parameters the cells summarise).
    let make = |row: &Value, setting: Vec<String>, extra: Vec<String>, rest: Vec<String>, placeholder: bool| {
        // A row that says it did not open never borrows the file's (another row's) device.
        let opened = if row["opened"] == false { None } else { opened_in(row).or_else(|| opened_in(v)) };
        let host_api = host_api_asked
            .or_else(|| opened.and_then(|o| o["host_api"].as_str()))
            .unwrap_or("default")
            .to_owned();
        let device = match opened.and_then(|o| o["device"].as_str()) {
            Some(d) => d.to_owned(),
            None => format!("{asked} (not opened)"),
        };
        let interrupted = row["interrupted"].as_bool().unwrap_or(file_interrupted);
        let mut cells = vec![host.clone(), backend.clone(), host_api, device, exclusive.clone()];
        cells.extend(setting.iter().cloned());
        cells.extend(rest);
        cells.push(if interrupted {
            match row["measured_seconds"].as_f64().or_else(|| v["measured_seconds"].as_f64()) {
                Some(s) => format!("yes ({} s)", text(&serde_json::json!(s))),
                None => "yes".to_owned(),
            }
        } else {
            "no".to_owned()
        });
        cells.push(note(row));
        let mut key = vec![host.clone(), backend.clone(), host_api_asked.unwrap_or("").to_owned()];
        key.push(match opened.and_then(|o| o["device"].as_str()) {
            Some(d) => d.to_lowercase(),
            None => format!("{} (not opened)", asked.to_lowercase()),
        });
        key.push(exclusive.clone());
        key.extend(setting);
        key.extend(extra);
        let is_failed = failed(row);
        key.push(if is_failed { "failed" } else { "measured" }.to_owned());
        let complete = !interrupted && !is_failed;
        Row { key, device_key: device_key.clone(), placeholder, complete, when: when.clone(), cells }
    };
    let period = text(&settings["period_frames"]);
    let seconds = text(&settings["seconds"]);
    let list = |name: &str| v[name].as_array().cloned().unwrap_or_default();
    // Stand-in engines unless the row or the file says otherwise (older files predate the
    // choice and always ran stand-ins).
    let engines = |row: &Value| {
        row["engines"].as_str().or_else(|| settings["engines"].as_str()).unwrap_or("stand-in").to_owned()
    };
    match test {
        "open-time" => vec![make(
            v,
            vec![period],
            vec![],
            vec![text(&v["runs_requested"]), text(&v["runs_opened"]), text(&v["min_ms"]), text(&v["median_ms"]), text(&v["max_ms"])],
            false,
        )],
        "dropouts" => {
            let rs = list("rows");
            if rs.is_empty() {
                let setting = vec!["–".to_owned(), seconds, "–".to_owned(), engines(v)];
                let mut row = make(v, setting, vec![], vec!["–".to_owned(); 11], true);
                fill_note(&mut row, "no rows measured");
                return vec![row];
            }
            rs.iter()
                .map(|x| {
                    let ld = x["load"].as_str().unwrap_or("–");
                    let (label, extra) = load_label(ld, settings);
                    let mut row = make(
                        x,
                        vec![text(&x["period_frames"]), seconds.clone(), label, engines(x)],
                        extra,
                        vec![
                            text(&x["opened"]),
                            fig(x, "xruns"),
                            fig(x, "lost_blocks"),
                            fig(x, "stalled_blocks"),
                            fig(x, "off_air_ms"),
                            fig(x, "max_callback_gap_ms"),
                            fig(x, "played_blocks_per_second"),
                            fig(x, "fallback_blocks"),
                            fig(x, "gap_fallback_blocks"),
                            fig(x, "engine_blocks_matched"),
                            fig(x, "latency_ms"),
                        ],
                        false,
                    );
                    let loaded = matches!(ld, "disk" | "both");
                    if loaded && x["load_disk_passes"].as_u64() == Some(0) && x["load_error"].is_null() && !failed(x) {
                        fill_note(&mut row, "load: 0 disk passes");
                    }
                    // Dropouts has no Mismatched column: with real engines a block that differs
                    // from the reference is worth a note.
                    if let Some(n) = x["mismatched_blocks"].as_u64().filter(|n| *n > 0 && !failed(x)) {
                        fill_note(&mut row, &format!("{n} mismatched blocks"));
                    }
                    row
                })
                .collect()
        }
        "channels" => {
            let ps = list("pairs");
            if ps.is_empty() {
                let mut row = make(v, vec![period, "–".to_owned()], vec![], vec!["–".to_owned(), "–".to_owned()], true);
                fill_note(&mut row, "no pairs measured");
                return vec![row];
            }
            ps.iter()
                .map(|x| make(x, vec![period.clone(), text(&x["outputs"])], vec![], vec![text(&x["opened"]), text(&x["heard"])], false))
                .collect()
        }
        "shared-card" => {
            let st = list("stations");
            let s = |i: usize, f: &str| st.get(i).map_or_else(|| "–".to_owned(), |x| fig(x, f));
            let mut row = make(
                v,
                vec![period, seconds],
                vec![],
                vec![
                    text(&v["channels"]),
                    text(&v["second_opened"]),
                    s(0, "xruns"),
                    s(0, "lost_blocks"),
                    s(0, "stalled_blocks"),
                    s(0, "off_air_ms"),
                    s(0, "played_blocks_per_second"),
                    s(1, "xruns"),
                    s(1, "lost_blocks"),
                    s(1, "stalled_blocks"),
                    s(1, "off_air_ms"),
                    s(1, "played_blocks_per_second"),
                ],
                false,
            );
            let errs: Vec<String> = st
                .iter()
                .filter_map(|x| {
                    let e = x.get("error").and_then(Value::as_str)?;
                    Some(format!("{}: {e}", x["station"].as_str().unwrap_or("?")))
                })
                .collect();
            if !errs.is_empty() {
                fill_note(&mut row, &errs.join("; "));
            }
            vec![row]
        }
        "unplug" => vec![make(
            v,
            vec![period],
            vec![],
            vec![
                text(&v["device_lost_seen"]),
                text(&v["reopened"]),
                text(&v["seconds_to_reopen"]),
                text(&v["seconds_to_audio"]),
                text(&v["lost_blocks"]),
                text(&v["stalled_blocks"]),
                text(&v["off_air_ms"]),
                text(&v["played_blocks_per_second"]),
            ],
            false,
        )],
        "probe" => {
            let run_as = if r.file.starts_with("probe-background") { "background" } else { "foreground" };
            vec![make(
                v,
                vec![period, seconds, run_as.to_owned()],
                vec![],
                vec![
                    text(&v["opened"]),
                    fig(v, "first_audio_ms"),
                    fig(v, "xruns"),
                    fig(v, "lost_blocks"),
                    fig(v, "stalled_blocks"),
                    fig(v, "off_air_ms"),
                    fig(v, "played_blocks_per_second"),
                ],
                false,
            )]
        }
        "failover" => {
            // Lost, stalled, fallback, mismatched, out of order; stalled is None for files
            // written before it was measured.
            let fields = ["lost_blocks", "stalled_blocks", "fallback_blocks", "mismatched_blocks", "out_of_order_blocks"];
            let mut sums: [Option<u64>; 5] = [None; 5];
            if let Some(t) = v["totals"].as_object() {
                for x in t.values() {
                    for (i, f) in fields.iter().enumerate() {
                        if let Some(n) = x[*f].as_u64() {
                            sums[i] = Some(sums[i].unwrap_or(0) + n);
                        }
                    }
                }
            }
            let reports = list("reports");
            // Off air per fault; None for files written before it was measured (lost + stalled
            // is not a substitute: it counts a freeze and its catch-up burst twice).
            let off_air: Vec<f64> = reports.iter().filter_map(|r| r["off_air_ms"].as_f64()).collect();
            let (off_air_total, worst) = if off_air.is_empty() {
                (Value::Null, Value::Null)
            } else {
                (serde_json::json!(off_air.iter().sum::<f64>()), serde_json::json!(off_air.iter().copied().fold(0.0, f64::max)))
            };
            let num = |n: Option<u64>| n.map_or_else(|| "–".to_owned(), |n| n.to_string());
            vec![make(
                v,
                vec![period, engines(v)],
                vec![],
                vec![
                    reports.len().to_string(),
                    num(sums[0]),
                    num(sums[1]),
                    text(&off_air_total),
                    num(sums[2]),
                    text(&v["gap_fallback_blocks"]),
                    text(&v["run_counts"]["engine_blocks_matched"]),
                    num(sums[3]),
                    num(sums[4]),
                    text(&v["unattributed_blocks"]),
                    text(&worst),
                    text(&v["max_callback_gap_ms"]),
                    text(&v["played_blocks_per_second"]),
                    text(&v["xruns"]),
                ],
                false,
            )]
        }
        _ => Vec::new(),
    }
}

/// Whether a row failed to measure: an `error`, or nothing measured (`measured_seconds` 0).
fn failed(row: &Value) -> bool {
    !row["error"].is_null() || row["measured_seconds"].as_f64() == Some(0.0)
}

/// A measured figure of `row`, or `–` when the row never opened or failed to measure (its zeros
/// would look clean).
fn fig(row: &Value, field: &str) -> String {
    if row["opened"] == false || failed(row) { "–".to_owned() } else { text(&row[field]) }
}

/// The Load cell and the extra key parts for a dropouts row. Plain `cpu` / `disk` / `both` mean
/// the brief's defaults: one busy thread per logical CPU at normal priority, a 1024 MB file;
/// anything else is spelled out, e.g. `cpu (2 threads, low priority)`, `disk (8 MB)`. Loaded
/// rows are keyed on the thread count asked for, the priority and the disk size.
fn load_label(load: &str, settings: &Value) -> (String, Vec<String>) {
    if !matches!(load, "cpu" | "disk" | "both") {
        return (load.to_owned(), Vec::new());
    }
    let threads = settings["load_cpu_threads_requested"].as_u64().or_else(|| settings["load_cpu_threads"].as_u64());
    let logical = settings["logical_cpus"].as_u64();
    let low = settings["load_low_priority"].as_bool().unwrap_or(false);
    let mb = settings["load_disk_mb"].as_u64();
    let mut parts: Vec<String> = Vec::new();
    if matches!(load, "cpu" | "both") {
        if let Some(t) = threads {
            if logical != Some(t) {
                parts.push(format!("{t} thread{}", if t == 1 { "" } else { "s" }));
            }
        }
        if low {
            parts.push("low priority".to_owned());
        }
    }
    if matches!(load, "disk" | "both") {
        if let Some(m) = mb.filter(|&m| m != crate::load::DEFAULT_DISK_MB) {
            parts.push(format!("{m} MB"));
        }
    }
    let label = if parts.is_empty() { load.to_owned() } else { format!("{load} ({})", parts.join(", ")) };
    let opt = |x: Option<u64>| x.map_or_else(|| "–".to_owned(), |n| n.to_string());
    (label, vec![low.to_string(), opt(threads), opt(mb)])
}

/// Appends `extra` to a row's Note cell (the last one).
fn fill_note(row: &mut Row, extra: &str) {
    if let Some(last) = row.cells.last_mut() {
        if last.is_empty() {
            *last = extra.to_owned();
        } else if !last.contains(extra) {
            *last = format!("{last}; {extra}");
        }
    }
}

/// `error` (else `note`), plus `load_error` as "load: ...".
fn note(v: &Value) -> String {
    let main = v.get("error").or_else(|| v.get("note")).filter(|x| !x.is_null()).map(text);
    let load = v.get("load_error").and_then(Value::as_str).map(|e| format!("load: {e}"));
    [main, load].into_iter().flatten().collect::<Vec<_>>().join("; ")
}

/// A JSON value as table text: numbers to at most two decimals, booleans as yes/no, missing
/// or null as `–`.
fn text(v: &Value) -> String {
    match v {
        Value::Null => "–".to_owned(),
        Value::Bool(b) => if *b { "yes" } else { "no" }.to_owned(),
        Value::Number(n) => match (n.as_u64(), n.as_i64(), n.as_f64()) {
            (Some(u), _, _) => u.to_string(),
            (None, Some(i), _) => i.to_string(),
            (None, None, Some(f)) => {
                let s = format!("{f:.2}");
                s.trim_end_matches('0').trim_end_matches('.').to_owned()
            }
            _ => n.to_string(),
        },
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Text made safe for a table cell.
fn cell(s: &str) -> String {
    s.replace('|', "\\|").replace(['\r', '\n'], " ")
}

fn line(cells: impl IntoIterator<Item = String>) -> String {
    let cells: Vec<String> = cells.into_iter().map(|c| cell(&c)).collect();
    format!("| {} |\n", cells.join(" | "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn report_builds_summary_from_results() {
        let dir = tempfile::tempdir().unwrap();
        let w = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        w("dropouts-cpal-ASIO-20261203T120000Z.json", r#"{"test":"dropouts","host":"pc","settings":{"backend":"cpal","host_api":"ASIO","exclusive":false,"seconds":120.0,"logical_cpus":8,"load_cpu_threads_requested":8,"load_disk_mb":1024},"device":"focusrite",
            "device_opened":{"host_api":"ASIO","device":"Focusrite USB ASIO"},
            "rows":[{"period_frames":64,"load":"none","opened":true,"xruns":3,"lost_blocks":7,"fallback_blocks":0,"latency_ms":4.5},
                    {"period_frames":256,"load":"cpu","opened":true,"xruns":0,"lost_blocks":0,"fallback_blocks":0,"latency_ms":9.25}]}"#);
        w("dropouts-null-default-20261203T120000Z.json", r#"{"test":"dropouts","host":"pc","settings":{"backend":"null","host_api":null,"exclusive":false,"seconds":120.0},"device":"null",
            "rows":[{"period_frames":128,"load":"disk","opened":false,"error":"no such device"}]}"#);
        w("notes.json", "this is not json");
        w("other.json", r#"{"hello":"world"}"#);
        w("readme.txt", "ignored");
        let (path, warnings) = write_summary(dir.path()).unwrap();
        assert_eq!(path, dir.path().join("summary.md"));
        let md = std::fs::read_to_string(&path).unwrap();
        assert!(md.contains("## dropouts"), "{md}");
        assert!(md.contains("| pc | cpal | ASIO | Focusrite USB ASIO | no | 64 | 120 | none |"), "{md}");
        assert!(md.contains("| pc | cpal | ASIO | Focusrite USB ASIO | no | 256 | 120 | cpu |"), "{md}");
        assert!(md.contains("| pc | null | default | null (not opened) | no | 128 | 120 | disk |"), "{md}");
        assert!(md.contains("no such device"), "{md}");
        assert_eq!(warnings.len(), 2, "{warnings:?}");
    }

    fn res(file: &str, json: Value) -> ResultFile {
        ResultFile { file: file.to_owned(), json }
    }

    fn dropouts(file: &str, at: u64, interrupted: bool, rows: Value) -> ResultFile {
        dropouts_with(file, at, interrupted, rows, json!({}))
    }

    /// A dropouts file whose settings are the defaults (120 s, 8 logical CPUs, 8 threads,
    /// normal priority, 1024 MB) overridden by `settings`.
    fn dropouts_with(file: &str, at: u64, interrupted: bool, rows: Value, settings: Value) -> ResultFile {
        let mut s = json!({"backend":"cpal","host_api":"WASAPI","exclusive":false,"seconds":120.0,"logical_cpus":8,
            "load_cpu_threads_requested":8,"load_low_priority":false,"load_disk_mb":1024});
        if let (Some(m), Some(o)) = (s.as_object_mut(), settings.as_object()) {
            m.extend(o.clone());
        }
        res(
            file,
            json!({"test":"dropouts","host":"pc","started_wall_ns":at,"interrupted":interrupted,
                "settings":s,"device":"spk","rows":rows}),
        )
    }

    fn row(period: u64, lost: u64, interrupted: bool, opened: bool) -> Value {
        let mut r = json!({"period_frames":period,"load":"none","opened":opened,"xruns":0,"lost_blocks":lost,
            "fallback_blocks":0,"latency_ms":10.0,"interrupted":interrupted,"measured_seconds":2.5});
        if opened {
            r["device_opened"] = json!({"device":"Speakers","host_api":"WASAPI"});
        } else {
            r["error"] = json!("no such device");
        }
        r
    }

    /// The table's data rows (header and separator dropped).
    fn table(md: &str, test: &str) -> Vec<String> {
        let start = md.find(&format!("## {test}\n")).unwrap();
        md[start..].lines().filter(|l| l.starts_with("| ")).skip(2).map(str::to_owned).collect()
    }

    #[test]
    fn rows_supersede_rows_and_interrupted_never_wins() {
        let results = [
            dropouts("a.json", 1, false, json!([row(64, 1, false, true), row(128, 2, false, true)])),
            // Later but interrupted: its 64 row does not replace the complete one.
            dropouts("b.json", 2, true, json!([row(64, 99, true, true)])),
            // Later and complete, only the 128 row: replaces that row alone.
            dropouts("c.json", 3, false, json!([row(128, 5, false, true)])),
            // A later file with no rows at all: no placeholder, since rows exist.
            dropouts("d.json", 4, true, json!([])),
        ];
        let md = render(&results, &[]);
        let rows = table(&md, "dropouts");
        assert_eq!(rows.len(), 2, "{md}");
        // Periods in numeric order.
        assert!(rows[0].contains("| 64 | 120 | none | stand-in | yes | 0 | 1 |"), "{md}");
        assert!(rows[1].contains("| 128 | 120 | none | stand-in | yes | 0 | 5 |"), "{md}");
        assert!(md.contains("3 older or interrupted row(s) not shown."), "{md}");
    }

    #[test]
    fn interrupted_row_shown_only_when_alone_and_marked() {
        let md = render(&[dropouts("b.json", 2, true, json!([row(64, 9, true, true)]))], &[]);
        let rows = table(&md, "dropouts");
        assert_eq!(rows.len(), 1);
        assert!(rows[0].contains("| yes (2.5 s) |"), "{md}");
        // A file with no rows shows a placeholder while nothing else exists.
        let md = render(&[dropouts("d.json", 4, false, json!([]))], &[]);
        let rows = table(&md, "dropouts");
        assert_eq!(rows.len(), 1, "{md}");
        assert!(rows[0].contains("spk (not opened)") && rows[0].contains("no rows measured"), "{md}");
    }

    #[test]
    fn failed_and_measured_rows_are_both_shown() {
        // Whichever came later, a failure and a measurement of the same request are both shown.
        for (failed_at, ok_at) in [(1, 2), (2, 1)] {
            let results = [
                dropouts("a.json", failed_at, false, json!([row(64, 0, false, false)])),
                dropouts("b.json", ok_at, false, json!([row(64, 0, false, true)])),
            ];
            let md = render(&results, &[]);
            let rows = table(&md, "dropouts");
            assert_eq!(rows.len(), 2, "{md}");
            assert!(rows.iter().any(|r| r.contains("| Speakers |") && !r.contains("no such device")), "{md}");
            assert!(rows.iter().any(|r| r.contains("spk (not opened)") && r.contains("no such device")), "{md}");
        }
        // Two failures of one request: only the later one.
        let mut later = row(64, 0, false, false);
        later["error"] = json!("device busy");
        let results = [
            dropouts("a.json", 1, false, json!([row(64, 0, false, false)])),
            dropouts("b.json", 2, false, json!([later])),
        ];
        let rows = table(&render(&results, &[]), "dropouts");
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0].contains("device busy"), "{rows:?}");
    }

    #[test]
    fn rows_are_keyed_on_the_device_that_opened() {
        // Two requests ("spk" and "speak") that opened the same device: one set of rows.
        let mut other = dropouts("b.json", 2, false, json!([row(64, 4, false, true)]));
        other.json["device"] = json!("speak");
        let results = [dropouts("a.json", 1, false, json!([row(64, 1, false, true)])), other];
        let rows = table(&render(&results, &[]), "dropouts");
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0].contains("| none | stand-in | yes | 0 | 4 |"), "{rows:?}");
    }

    #[test]
    fn channel_pairs_sort_by_number() {
        let pair = |outputs: &str| json!({"outputs":outputs,"opened":true,"heard":"not asked","measured_seconds":3.0,
            "device_opened":{"device":"Card"}});
        let f = res("c.json", json!({"test":"channels","host":"pc","settings":{"backend":"cpal","period_frames":256,"exclusive":false},
            "device":"card","pairs":[pair("1–2"), pair("11–12"), pair("3–4"), pair("9–10")]}));
        let rows = table(&render(&[f], &[]), "channels");
        let order: Vec<&str> = rows.iter().map(|r| r.split(" | ").nth(6).unwrap()).collect();
        assert_eq!(order, ["1–2", "3–4", "9–10", "11–12"]);
        assert_eq!(leading_number("11–12"), Some(11));
        assert_eq!(leading_number("x"), None);
    }

    #[test]
    fn probe_rows_say_foreground_or_background_and_both_show() {
        let probe = |opened: bool| {
            let mut v = json!({"test":"probe","host":"pc","started_wall_ns":1,"interrupted":false,
                "settings":{"backend":"portaudio","host_api":"ALSA","period_frames":256,"exclusive":false,"seconds":20.0},
                "device":"pulse","opened":opened,"first_audio_ms":30.0,"xruns":0,"lost_blocks":0,"stalled_blocks":0,
                "measured_seconds":20.0,"error":null});
            if opened {
                v["device_opened"] = json!({"device":"pulse","host_api":"ALSA"});
            } else {
                v["error"] = json!("no such device");
            }
            v
        };
        let results = [
            res("probe-background-portaudio-ALSA-1.json", probe(false)),
            res("probe-foreground-portaudio-2.json", probe(true)),
        ];
        let rows = table(&render(&results, &[]), "probe");
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(rows.iter().any(|r| r.contains("| background | no |") && r.contains("no such device")), "{rows:?}");
        assert!(rows.iter().any(|r| r.contains("| foreground | yes | 30 | 0 | 0 | 0 |")), "{rows:?}");
    }

    #[test]
    fn rows_that_never_opened_show_no_figures() {
        let md = render(&[dropouts("a.json", 1, false, json!([row(64, 0, false, false)]))], &[]);
        let rows = table(&md, "dropouts");
        assert!(rows[0].contains("| 64 | 120 | none | stand-in | no | – | – | – | – | – | – | – | – | – | – | no | no such device |"), "{md}");
    }

    #[test]
    fn rows_with_errors_or_nothing_measured_show_no_figures_and_never_hide_measured_rows() {
        let clean = row(64, 3, false, true);
        let mut errored = row(64, 0, false, true);
        errored["error"] = json!("engine A was never played");
        let mut empty = row(64, 0, false, true);
        empty["measured_seconds"] = json!(0.0);
        for bad in [errored, empty] {
            // Alone: shown, with dashes.
            let rows = table(&render(&[dropouts("b.json", 2, false, json!([bad.clone()]))], &[]), "dropouts");
            assert!(rows[0].contains("| none | stand-in | yes | – | – | – | – | – | – |"), "{rows:?}");
            // Later than a clean row: both are shown, the clean one with its figures.
            let results = [dropouts("a.json", 1, false, json!([clean.clone()])), dropouts("b.json", 2, false, json!([bad]))];
            let rows = table(&render(&results, &[]), "dropouts");
            assert_eq!(rows.len(), 2, "{rows:?}");
            assert!(rows.iter().any(|r| r.contains("| none | stand-in | yes | 0 | 3 |")), "{rows:?}");
            assert!(rows.iter().any(|r| r.contains("| none | stand-in | yes | – | – |")), "{rows:?}");
        }
    }

    #[test]
    fn not_opened_row_in_a_mixed_file_keeps_its_own_name() {
        let mut f = dropouts("a.json", 1, false, json!([row(64, 0, false, true), row(128, 0, false, false)]));
        f.json["device_opened"] = json!({"device":"Speakers","host_api":"WASAPI"});
        let rows = table(&render(&[f], &[]), "dropouts");
        assert!(rows[0].contains("| Speakers |"), "{rows:?}");
        assert!(rows[1].contains("| spk (not opened) |"), "{rows:?}");
    }

    #[test]
    fn run_length_and_load_parameters_are_keyed_and_shown() {
        // Differing only in seconds: two rows.
        let results = [
            dropouts_with("a.json", 1, false, json!([row(64, 0, false, true)]), json!({})),
            dropouts_with("b.json", 2, false, json!([row(64, 0, false, true)]), json!({"seconds": 2.0})),
        ];
        let rows = table(&render(&results, &[]), "dropouts");
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(rows.iter().any(|r| r.contains("| 64 | 120 | none |")) && rows.iter().any(|r| r.contains("| 64 | 2 | none |")), "{rows:?}");
        // Differing only in priority: two rows, the low-priority one labelled.
        let mut cpu = row(64, 0, false, true);
        cpu["load"] = json!("cpu");
        let results = [
            dropouts_with("a.json", 1, false, json!([cpu.clone()]), json!({})),
            dropouts_with("b.json", 2, false, json!([cpu.clone()]), json!({"load_low_priority": true})),
        ];
        let rows = table(&render(&results, &[]), "dropouts");
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(rows.iter().any(|r| r.contains("| 64 | 120 | cpu | stand-in | yes |")), "{rows:?}");
        assert!(rows.iter().any(|r| r.contains("| 64 | 120 | cpu (low priority) |")), "{rows:?}");
        // Unloaded rows ignore load parameters.
        let results = [
            dropouts_with("a.json", 1, false, json!([row(64, 0, false, true)]), json!({})),
            dropouts_with("b.json", 2, false, json!([row(64, 0, false, true)]), json!({"load_disk_mb": 8})),
        ];
        assert_eq!(table(&render(&results, &[]), "dropouts").len(), 1);
    }

    #[test]
    fn real_engine_rows_are_their_own_and_show_gap_fallback_and_mismatches() {
        let stand_in = row(256, 0, false, true);
        let mut real = row(256, 0, false, true);
        real["engines"] = json!("real");
        real["gap_fallback_blocks"] = json!(501);
        real["mismatched_blocks"] = json!(3);
        real["engine_blocks_matched"] = json!(1200);
        let results = [
            dropouts("a.json", 1, false, json!([stand_in])),
            dropouts_with("b.json", 2, false, json!([real]), json!({"engines": "real"})),
        ];
        let md = render(&results, &[]);
        let rows = table(&md, "dropouts");
        assert_eq!(rows.len(), 2, "{md}");
        assert!(rows.iter().any(|r| r.contains("| none | stand-in | yes | 0 | 0 |")), "{rows:?}");
        let real = rows.iter().find(|r| r.contains("| none | real |")).unwrap();
        assert!(real.contains("| 0 | 501 | 1200 | 10 |") && real.ends_with("| no | 3 mismatched blocks |"), "{real}");
        assert!(md.contains("| Load | Engines | Opened |") && md.contains("| Fallback blocks | Gap fallback blocks | Engine blocks matched |"), "{md}");
    }

    #[test]
    fn load_labels() {
        let s = json!({"logical_cpus":8,"load_cpu_threads_requested":8,"load_low_priority":false,"load_disk_mb":1024});
        assert_eq!(load_label("none", &s).0, "none");
        assert_eq!(load_label("cpu", &s).0, "cpu");
        assert_eq!(load_label("disk", &s).0, "disk");
        let s = json!({"logical_cpus":8,"load_cpu_threads_requested":2,"load_low_priority":true,"load_disk_mb":8});
        assert_eq!(load_label("cpu", &s).0, "cpu (2 threads, low priority)");
        assert_eq!(load_label("disk", &s).0, "disk (8 MB)");
        assert_eq!(load_label("both", &s).0, "both (2 threads, low priority, 8 MB)");
        // An older file without logical_cpus spells out its thread count.
        assert_eq!(load_label("cpu", &json!({"load_cpu_threads":1})).0, "cpu (1 thread)");
    }

    #[test]
    fn zero_disk_passes_are_flagged() {
        let mut d = row(64, 0, false, true);
        d["load"] = json!("disk");
        d["load_disk_passes"] = json!(0);
        d["load_error"] = Value::Null;
        let md = render(&[dropouts("a.json", 1, false, json!([d]))], &[]);
        assert!(md.contains("load: 0 disk passes"), "{md}");
    }

    #[test]
    fn notes_carry_load_and_station_errors() {
        let mut r = row(64, 0, false, true);
        r["load_error"] = json!("disk load: No space left on device");
        let md = render(&[dropouts("a.json", 1, false, json!([r]))], &[]);
        assert!(md.contains("load: disk load: No space left on device"), "{md}");
        let shared = res("s.json", json!({"test":"shared-card","host":"pc","settings":{"backend":"null","period_frames":256,"exclusive":false},
            "device":"null","channels":8,"second_opened":"not_attempted",
            "stations":[{"station":"s1","error":"the output never started playing"},{"station":"s2","error":"not attempted: s1 failed"}]}));
        let md = render(&[shared], &[]);
        assert!(md.contains("| not_attempted |"), "{md}");
        assert!(md.contains("s1: the output never started playing; s2: not attempted: s1 failed"), "{md}");
    }

    #[test]
    fn table_rendering() {
        let results = [
            res("open-time-a.json", json!({"test":"open-time","host":"pc1","started_wall_ns":1,"settings":{"backend":"cpal","host_api":"WASAPI","exclusive":true,"period_frames":128},
                "device":"spk","device_opened":{"device":"Speakers | Realtek"},"runs_requested":10,"runs_opened":10,
                "min_ms":12.0,"median_ms":15.456,"max_ms":30.1,"interrupted":false})),
            // An older run of the same request and setting: not shown, counted.
            res("open-time-b.json", json!({"test":"open-time","host":"pc1","started_wall_ns":0,"settings":{"backend":"cpal","host_api":"WASAPI","exclusive":true,"period_frames":128},
                "device":"spk","device_opened":{"device":"Speakers | Realtek"},"runs_requested":10,"runs_opened":1})),
            res("devices.json", json!({"test":"devices","host":"pc1","devices":[
                {"backend":"Cpal","host_api":"ASIO","name":"Focusrite","max_output_channels":8,"default_sample_rate":48000,"supports_44k1":true,"supports_48k":true}]})),
            res("shared.json", json!({"test":"shared-card","host":"pc1","settings":{"backend":"null","period_frames":256,"exclusive":false,"seconds":60.0},"device":"null",
                "device_opened":{"device":"Null Output"},"channels":8,"second_opened":"yes",
                "stations":[{"xruns":0,"lost_blocks":0,"error":null},{"xruns":1,"lost_blocks":2,"error":null}]})),
            res("fo.json", json!({"test":"failover","host":"pc1","settings":{"backend":"null","period_frames":256,"exclusive":false},"device":"null",
                "totals":{"KillA":{"lost_blocks":1,"fallback_blocks":2,"mismatched_blocks":0,"out_of_order_blocks":0},
                          "KillOutput":{"lost_blocks":40,"fallback_blocks":0,"mismatched_blocks":0,"out_of_order_blocks":0}},
                "reports":[{"lost_blocks":1},{"lost_blocks":40}],"unattributed_blocks":0,"interrupted":false})),
        ];
        let md = render(&results, &["x.json: skipped".to_owned()]);
        assert!(md.contains("Hosts: pc1"), "{md}");
        assert!(md.contains("| pc1 | cpal | WASAPI | Speakers \\| Realtek | yes | 128 | 10 | 10 | 12 | 15.46 | 30.1 | no |  |"), "{md}");
        assert!(md.contains("1 older or interrupted row(s) not shown."), "{md}");
        assert!(md.contains("| pc1 | cpal | ASIO | Focusrite | 8 | 48000 | yes | yes |"), "{md}");
        assert!(md.contains("| pc1 | null | default | Null Output | no | 256 | 60 | 8 | yes | 0 | 0 | – | – | – | 1 | 2 | – | – | – | no |  |"), "{md}");
        // An older failover file without stalled or off-air figures: dashes, not zeros, and
        // no worst fault made up from lost + stalled.
        assert!(md.contains("| pc1 | null | default | null (not opened) | no | 256 | stand-in | 2 | 41 | – | – | 2 | – | – | 0 | 0 | 0 | – | – | – | – | no |  |"), "{md}");
        let fo = res("fo2.json", json!({"test":"failover","host":"pc1","settings":{"backend":"null","period_frames":256,"exclusive":false},"device":"null",
            "device_opened":{"device":"Null Output"},
            "totals":{"FreezeOutput":{"lost_blocks":3,"stalled_blocks":30,"fallback_blocks":2,"mismatched_blocks":0,"out_of_order_blocks":0},
                      "KillOutput":{"lost_blocks":17,"stalled_blocks":4,"fallback_blocks":0,"mismatched_blocks":0,"out_of_order_blocks":0}},
            "reports":[{"lost_blocks":3,"stalled_blocks":30},{"lost_blocks":17,"stalled_blocks":4}],
            "unattributed_blocks":0,"max_callback_gap_ms":309.4,"xruns":0,"interrupted":false}));
        let md2 = render(&[fo], &[]);
        assert!(md2.contains("| Null Output | no | 256 | stand-in | 2 | 20 | 34 | – | 2 | – | – | 0 | 0 | 0 | – | 309.4 | – | 0 | no |  |"), "{md2}");
        // A current one with real engines: off air summed and the worst fault's, blocks played
        // per second, and the gap fallback blocks.
        let fo = res("fo3.json", json!({"test":"failover","host":"pc1","settings":{"backend":"null","period_frames":256,"exclusive":false,"engines":"real"},"device":"null","gap_fallback_blocks":501,"run_counts":{"engine_blocks_matched":1500},
            "device_opened":{"device":"Null Output"},
            "totals":{"FreezeOutput":{"lost_blocks":20,"stalled_blocks":27,"off_air_ms":310.0,"fallback_blocks":0,"mismatched_blocks":0,"out_of_order_blocks":0},
                      "KillOutput":{"lost_blocks":15,"stalled_blocks":0,"off_air_ms":150.5,"fallback_blocks":0,"mismatched_blocks":0,"out_of_order_blocks":0}},
            "reports":[{"lost_blocks":20,"stalled_blocks":27,"off_air_ms":310.0},{"lost_blocks":15,"stalled_blocks":0,"off_air_ms":150.5}],
            "unattributed_blocks":0,"max_callback_gap_ms":312.0,"played_blocks_per_second":99.95,"xruns":0,"interrupted":false}));
        let md3 = render(&[fo], &[]);
        assert!(md3.contains("| Null Output | no | 256 | real | 2 | 35 | 27 | 460.5 | 0 | 501 | 1500 | 0 | 0 | 0 | 310 | 312 | 99.95 | 0 | no |  |"), "{md3}");
        assert!(md3.contains("| Off air ms |") && md3.contains("| Blocks/s |"), "{md3}");
        assert!(md3.contains("| Engines |") && md3.contains("| Gap fallback blocks |"), "{md3}");
        // A failed real run (here: nothing matched) keeps its figures and says why.
        let fo = res("fo4.json", json!({"test":"failover","host":"pc1","settings":{"backend":"null","period_frames":256,"exclusive":false,"engines":"real"},"device":"null",
            "device_opened":{"device":"Null Output"},"gap_fallback_blocks":0,"run_counts":{"engine_blocks_matched":0},
            "totals":{"KillA":{"lost_blocks":0,"stalled_blocks":0,"off_air_ms":0.0,"fallback_blocks":9,"mismatched_blocks":700,"out_of_order_blocks":0}},
            "reports":[{"off_air_ms":0.0}],"unattributed_blocks":0,"xruns":0,"interrupted":false,
            "error":"no engine block matched the reference"}));
        let md4 = render(&[fo], &[]);
        assert!(md4.contains("| real | 1 | 0 | 0 | 0 | 9 | 0 | 0 | 700 |") && md4.contains("| no | no engine block matched the reference |"), "{md4}");
        assert!(md.contains("## Skipped files"), "{md}");
        // Tables appear in the fixed order.
        let at = |s: &str| md.find(s).unwrap();
        assert!(at("## devices") < at("## open-time") && at("## open-time") < at("## shared-card"));
        assert!(at("## shared-card") < at("## failover"));
    }

    #[test]
    fn odd_values_never_crash() {
        let results = [
            res("a.json", json!({"test":"dropouts","rows":"not a list","settings":7})),
            res("b.json", json!({"test":"channels","pairs":[1,2,{"outputs":"1-2"}]})),
            res("c.json", json!({"test":"probe"})),
            res("d.json", json!({"test":"unplug","device_opened":"text"})),
            res("e.json", json!({"test":"failover","totals":[1],"reports":{}})),
            res("f.json", json!({"test":"devices","devices":[1,"x"]})),
        ];
        let md = render(&results, &[]);
        assert!(md.contains("## probe"), "{md}");
        assert!(md.contains("| – | – | default | – (not opened) |"), "{md}");
        assert!(render(&[], &[]).contains("No results yet."));
    }
}
