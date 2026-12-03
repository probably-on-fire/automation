//! `summary.md` from the result files in a results directory: one table per test, one row per
//! backend × host API × device (tests that measure several settings per device, such as
//! dropouts' period × load, get one row per setting).
//!
//! Choices made here:
//! - Only `*.json` files directly in the directory are read. A file that is not JSON, not an
//!   object, or has no known `"test"` is skipped with a warning, never a crash; a missing field
//!   shows as `–`.
//! - When several result files of one test share backend, host API and device, the latest one
//!   (by `started_wall_ns`, then file name) is shown and the others are counted under the table.
//! - The host API column is the one asked for (`settings.host_api`), else the one the device
//!   opened on, else `default`. The device column is the device that opened, else the name
//!   asked for.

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

/// The whole summary.
pub fn render(results: &[ResultFile], warnings: &[String]) -> String {
    let mut md = String::from("# Bake-off summary\n");
    let hosts: std::collections::BTreeSet<&str> =
        results.iter().filter_map(|r| r.json.get("host").and_then(Value::as_str)).collect();
    if !hosts.is_empty() {
        md += &format!("\nHost: {}\n", hosts.into_iter().collect::<Vec<_>>().join(", "));
    }
    md += &format!("\n{} result files read; the latest per backend × host API × device is shown.\n", results.len());
    if results.is_empty() {
        md += "\nNo results yet.\n";
    }
    for test in TESTS {
        let of_test: Vec<&ResultFile> = results.iter().filter(|r| r.json["test"] == test).collect();
        if of_test.is_empty() {
            continue;
        }
        md += &format!("\n## {test}\n\n");
        let (latest, older) = if test == "devices" { latest_devices(&of_test) } else { latest_per_key(&of_test) };
        let mut header = vec!["Backend", "Host API", "Device"];
        header.extend(columns(test));
        md += &row(header.iter().map(|s| (*s).to_owned()));
        md += &row(header.iter().map(|_| "---".to_owned()));
        for r in latest {
            for cells in rows(test, &r.json) {
                md += &row(cells);
            }
        }
        if older > 0 {
            md += &format!("\n{older} older result file(s) not shown.\n");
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

/// Backend, host API and device of a result (see the module notes).
fn key(v: &Value) -> (String, String, String) {
    let opened = opened(v);
    let backend = text(&v["settings"]["backend"]);
    let host_api = v["settings"]["host_api"]
        .as_str()
        .or_else(|| opened.and_then(|o| o["host_api"].as_str()))
        .unwrap_or("default")
        .to_owned();
    let device = opened
        .and_then(|o| o["device"].as_str())
        .or_else(|| v["device"].as_str())
        .unwrap_or("–")
        .to_owned();
    (backend, host_api, device)
}

/// The result's `device_opened`, or the first row's / station's.
fn opened(v: &Value) -> Option<&Value> {
    let first = |list: &str| v[list].as_array().and_then(|a| a.iter().find_map(|r| r.get("device_opened")));
    [v.get("device_opened"), first("rows"), first("stations")].into_iter().flatten().find(|o| o.is_object())
}

fn when(r: &ResultFile) -> (u64, &str) {
    (r.json["started_wall_ns"].as_u64().unwrap_or(0), r.file.as_str())
}

/// The latest result per key, sorted by key, and how many older ones were dropped.
fn latest_per_key<'a>(of_test: &[&'a ResultFile]) -> (Vec<&'a ResultFile>, usize) {
    let mut by_key: BTreeMap<(String, String, String), &ResultFile> = BTreeMap::new();
    for r in of_test {
        let k = key(&r.json);
        match by_key.get(&k) {
            Some(old) if when(old) >= when(r) => {}
            _ => {
                by_key.insert(k, r);
            }
        }
    }
    let n = by_key.len();
    (by_key.into_values().collect(), of_test.len() - n)
}

/// A devices file lists every device of one machine: the latest file per host is shown.
fn latest_devices<'a>(of_test: &[&'a ResultFile]) -> (Vec<&'a ResultFile>, usize) {
    let mut by_host: BTreeMap<String, &ResultFile> = BTreeMap::new();
    for r in of_test {
        let h = text(&r.json["host"]);
        match by_host.get(&h) {
            Some(old) if when(old) >= when(r) => {}
            _ => {
                by_host.insert(h, r);
            }
        }
    }
    let n = by_host.len();
    (by_host.into_values().collect(), of_test.len() - n)
}

/// The columns after Backend, Host API and Device.
fn columns(test: &str) -> Vec<&'static str> {
    match test {
        "devices" => vec!["Channels", "Default rate", "44.1 kHz", "48 kHz"],
        "open-time" => vec!["Runs", "Opened", "Min ms", "Median ms", "Max ms"],
        "dropouts" => vec!["Period", "Load", "Opened", "Xruns", "Lost blocks", "Fallback blocks", "Latency ms", "Note"],
        "channels" => vec!["Outputs", "Opened", "Heard", "Note"],
        "shared-card" => vec!["Channels", "Second opened", "s1 xruns", "s1 lost", "s2 xruns", "s2 lost", "Note"],
        "unplug" => vec!["Device lost seen", "Reopened", "Seconds to audio", "Lost blocks", "Note"],
        "probe" => vec!["Opened", "First audio ms", "Xruns", "Lost blocks", "Note"],
        "failover" => vec![
            "Period",
            "Faults",
            "Lost blocks",
            "Fallback blocks",
            "Mismatched",
            "Out of order",
            "Unattributed",
            "Worst fault",
            "Interrupted",
        ],
        _ => Vec::new(),
    }
}

/// The table rows (all columns) for one result.
fn rows(test: &str, v: &Value) -> Vec<Vec<String>> {
    let (backend, host_api, device) = key(v);
    let with_key = |rest: Vec<String>| {
        let mut r = vec![backend.clone(), host_api.clone(), device.clone()];
        r.extend(rest);
        r
    };
    let list = |name: &str| v[name].as_array().cloned().unwrap_or_default();
    match test {
        "devices" => list("devices")
            .iter()
            .map(|d| {
                vec![
                    text(&d["backend"]).to_lowercase(),
                    text(&d["host_api"]),
                    text(&d["name"]),
                    text(&d["max_output_channels"]),
                    text(&d["default_sample_rate"]),
                    text(&d["supports_44k1"]),
                    text(&d["supports_48k"]),
                ]
            })
            .collect(),
        "open-time" => vec![with_key(vec![
            text(&v["runs_requested"]),
            text(&v["runs_opened"]),
            text(&v["min_ms"]),
            text(&v["median_ms"]),
            text(&v["max_ms"]),
        ])],
        "dropouts" => list("rows")
            .iter()
            .map(|r| {
                with_key(vec![
                    text(&r["period_frames"]),
                    text(&r["load"]),
                    text(&r["opened"]),
                    text(&r["xruns"]),
                    text(&r["lost_blocks"]),
                    text(&r["fallback_blocks"]),
                    text(&r["latency_ms"]),
                    note(r),
                ])
            })
            .collect(),
        "channels" => list("pairs")
            .iter()
            .map(|p| with_key(vec![text(&p["outputs"]), text(&p["opened"]), text(&p["heard"]), note(p)]))
            .collect(),
        "shared-card" => {
            let st = list("stations");
            let s = |i: usize, f: &str| st.get(i).map_or_else(|| "–".to_owned(), |x| text(&x[f]));
            vec![with_key(vec![
                text(&v["channels"]),
                text(&v["second_opened"]),
                s(0, "xruns"),
                s(0, "lost_blocks"),
                s(1, "xruns"),
                s(1, "lost_blocks"),
                note(v),
            ])]
        }
        "unplug" => vec![with_key(vec![
            text(&v["device_lost_seen"]),
            text(&v["reopened"]),
            text(&v["seconds_to_audio"]),
            text(&v["lost_blocks"]),
            note(v),
        ])],
        "probe" => vec![with_key(vec![
            text(&v["opened"]),
            text(&v["first_audio_ms"]),
            text(&v["xruns"]),
            text(&v["lost_blocks"]),
            note(v),
        ])],
        "failover" => {
            let mut sums = [0u64; 4];
            if let Some(t) = v["totals"].as_object() {
                for x in t.values() {
                    for (i, f) in ["lost_blocks", "fallback_blocks", "mismatched_blocks", "out_of_order_blocks"].iter().enumerate() {
                        sums[i] += x[*f].as_u64().unwrap_or(0);
                    }
                }
            }
            let reports = list("reports");
            let worst = reports.iter().filter_map(|r| r["lost_blocks"].as_u64()).max();
            vec![with_key(vec![
                text(&v["settings"]["period_frames"]),
                reports.len().to_string(),
                sums[0].to_string(),
                sums[1].to_string(),
                sums[2].to_string(),
                sums[3].to_string(),
                text(&v["unattributed_blocks"]),
                worst.map_or_else(|| "–".to_owned(), |w| w.to_string()),
                text(&v["interrupted"]),
            ])]
        }
        _ => Vec::new(),
    }
}

/// `error`, else `note`, else empty.
fn note(v: &Value) -> String {
    v.get("error").or_else(|| v.get("note")).filter(|x| !x.is_null()).map(text).unwrap_or_default()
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

fn row(cells: impl IntoIterator<Item = String>) -> String {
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
        w("dropouts-cpal-ASIO-20261203T120000Z.json", r#"{"test":"dropouts","settings":{"backend":"cpal","host_api":"ASIO"},"device":"focusrite",
            "device_opened":{"host_api":"ASIO","device":"Focusrite USB ASIO"},
            "rows":[{"period_frames":64,"load":"none","opened":true,"xruns":3,"lost_blocks":7,"fallback_blocks":0,"latency_ms":4.5},
                    {"period_frames":256,"load":"cpu","opened":true,"xruns":0,"lost_blocks":0,"fallback_blocks":0,"latency_ms":9.25}]}"#);
        w("dropouts-null-default-20261203T120000Z.json", r#"{"test":"dropouts","settings":{"backend":"null","host_api":null},"device":"null",
            "rows":[{"period_frames":128,"load":"disk","opened":false,"error":"no such device"}]}"#);
        w("notes.json", "this is not json");
        w("other.json", r#"{"hello":"world"}"#);
        w("readme.txt", "ignored");
        let (path, warnings) = write_summary(dir.path()).unwrap();
        assert_eq!(path, dir.path().join("summary.md"));
        let md = std::fs::read_to_string(&path).unwrap();
        assert!(md.contains("## dropouts"), "{md}");
        assert!(md.contains("| cpal | ASIO | Focusrite USB ASIO | 64 | none |"), "{md}");
        assert!(md.contains("| cpal | ASIO | Focusrite USB ASIO | 256 | cpu |"), "{md}");
        assert!(md.contains("| null | default | null | 128 | disk |"), "{md}");
        assert!(md.contains("no such device"), "{md}");
        assert_eq!(warnings.len(), 2, "{warnings:?}");
    }

    fn res(file: &str, json: Value) -> ResultFile {
        ResultFile { file: file.to_owned(), json }
    }

    #[test]
    fn table_rendering() {
        let results = [
            res("open-time-a.json", json!({"test":"open-time","started_wall_ns":1,"settings":{"backend":"cpal","host_api":"WASAPI"},
                "device":"spk","device_opened":{"device":"Speakers | Realtek"},"runs_requested":10,"runs_opened":10,
                "min_ms":12.0,"median_ms":15.456,"max_ms":30.1})),
            // An older run of the same backend, host API and device: not shown, counted.
            res("open-time-b.json", json!({"test":"open-time","started_wall_ns":0,"settings":{"backend":"cpal","host_api":"WASAPI"},
                "device":"spk","device_opened":{"device":"Speakers | Realtek"},"runs_requested":10,"runs_opened":1})),
            res("devices.json", json!({"test":"devices","host":"pc1","devices":[
                {"backend":"Cpal","host_api":"ASIO","name":"Focusrite","max_output_channels":8,"default_sample_rate":48000,"supports_44k1":true,"supports_48k":true}]})),
            res("shared.json", json!({"test":"shared-card","settings":{"backend":"null"},"device":"null","channels":8,"second_opened":true,
                "stations":[{"xruns":0,"lost_blocks":0},{"xruns":1,"lost_blocks":2}]})),
            res("fo.json", json!({"test":"failover","settings":{"backend":"null","period_frames":256},"device":"null",
                "totals":{"KillA":{"lost_blocks":1,"fallback_blocks":2,"mismatched_blocks":0,"out_of_order_blocks":0},
                          "KillOutput":{"lost_blocks":40,"fallback_blocks":0,"mismatched_blocks":0,"out_of_order_blocks":0}},
                "reports":[{"lost_blocks":1},{"lost_blocks":40}],"unattributed_blocks":0,"interrupted":false})),
        ];
        let md = render(&results, &["x.json: skipped".to_owned()]);
        assert!(md.contains("Host: pc1"), "{md}");
        assert!(md.contains("| cpal | WASAPI | Speakers \\| Realtek | 10 | 10 | 12 | 15.46 | 30.1 |"), "{md}");
        assert!(md.contains("1 older result file(s) not shown."), "{md}");
        assert!(md.contains("| cpal | ASIO | Focusrite | 8 | 48000 | yes | yes |"), "{md}");
        assert!(md.contains("| null | default | null | 8 | yes | 0 | 0 | 1 | 2 |  |"), "{md}");
        assert!(md.contains("| null | default | null | 256 | 2 | 41 | 2 | 0 | 0 | 0 | 40 | no |"), "{md}");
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
        ];
        let md = render(&results, &[]);
        assert!(md.contains("## probe"), "{md}");
        assert!(md.contains("| – | default | – |"), "{md}");
        assert!(render(&[], &[]).contains("No results yet."));
    }
}
