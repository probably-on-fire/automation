//! `aired.json`: the examples in the docs parse, defaults apply, paths resolve, and every
//! mistake is reported with the field it is in.

use aired_station::settings::{self, Settings};
use std::path::{Path, PathBuf};
use std::process::Command;

/// The JSON examples in docs/engine/station.md, in order.
fn doc_examples() -> Vec<String> {
    let doc = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/engine/station.md");
    let text = std::fs::read_to_string(&doc).unwrap_or_else(|e| panic!("{}: {e}", doc.display()));
    let mut out = Vec::new();
    let mut cur: Option<String> = None;
    for line in text.lines() {
        match (&mut cur, line.trim_start()) {
            (None, "```json") => cur = Some(String::new()),
            (Some(_), "```") => out.push(cur.take().unwrap()),
            (Some(c), _) => {
                c.push_str(line);
                c.push('\n');
            }
            _ => {}
        }
    }
    out
}

fn base() -> PathBuf {
    if cfg!(windows) { PathBuf::from(r"C:\aired") } else { PathBuf::from("/srv/aired") }
}

fn parse(text: &str) -> Result<Settings, settings::SettingsError> {
    settings::parse(text, &base())
}

#[test]
fn settings_examples_parse() {
    let examples = doc_examples();
    assert!(examples.len() >= 2, "station.md should hold a one-station and a two-station example");
    let parsed: Vec<Settings> =
        examples.iter().map(|t| parse(t).unwrap_or_else(|e| panic!("{e}\nin:\n{t}"))).collect();
    assert!(parsed.iter().any(|s| s.stations.len() == 1), "no one-station example");
    assert!(parsed.iter().any(|s| s.stations.len() == 2), "no two-station example");
    for s in &parsed {
        assert!(s.runtime_dir.is_absolute(), "{}", s.runtime_dir.display());
        for st in &s.stations {
            assert!(st.dir.is_absolute(), "{}", st.dir.display());
            assert!(!st.outputs.is_empty());
        }
    }
}

#[test]
fn defaults_apply() {
    let s = parse(
        r#"{"runtime_dir": "run", "stations": [{"id": "wxyz-fm", "dir": "stations/wxyz-fm",
            "outputs": [{"name": "main", "backend": "null", "device": "Null Output"}]}]}"#,
    )
    .unwrap();
    assert_eq!(s.runtime_dir, base().join("run"));
    assert_eq!(s.api.listen, "127.0.0.1");
    assert_eq!(s.api.port, 8787);
    assert!(!s.crash_dumps);
    let st = &s.stations[0];
    assert_eq!(st.dir, base().join("stations").join("wxyz-fm"));
    assert_eq!(st.target_lufs, -18.0);
    assert_eq!(st.lookahead_blocks, 30);
    assert_eq!(st.silence_seconds, 20);
    assert_eq!(st.silence_dbfs, -60.0);
    let o = &st.outputs[0];
    assert_eq!((o.first_channel, o.period_frames, o.exclusive, o.host_api.as_deref()), (1, 256, false, None));
    assert!(o.test_args.is_empty());
}

/// A station with `extra` fields added, or the station JSON replaced by `station` if given.
fn one(station: &str) -> String {
    format!(r#"{{"runtime_dir": "run", "stations": [{station}]}}"#)
}

const OUT: &str = r#"[{"name": "main", "backend": "null", "device": "Null Output"}]"#;

fn station(id: &str, extra: &str) -> String {
    format!(r#"{{"id": "{id}", "dir": "st/{id}", "outputs": {OUT}{extra}}}"#)
}

/// The error text for `json`, which must not load.
fn error(json: &str) -> String {
    match parse(json) {
        Ok(_) => panic!("accepted:\n{json}"),
        Err(e) => e.to_string(),
    }
}

#[test]
fn settings_errors_name_the_field() {
    // Missing outputs.
    let e = error(&one(r#"{"id": "wxyz-fm", "dir": "st"}"#));
    assert!(e.contains("stations[0].outputs"), "{e}");
    // Look-ahead 9.
    let e = error(&one(&station("wxyz-fm", r#", "lookahead_blocks": 9"#)));
    assert!(e.contains("stations[0].lookahead_blocks") && e.contains("10"), "{e}");
    // Nine stations.
    let nine: Vec<String> = (0..9).map(|i| station(&format!("s{i}"), "")).collect();
    let e = error(&one(&nine.join(",")));
    assert!(e.contains("stations") && e.contains('8'), "{e}");
    // Duplicate ids.
    let e = error(&one(&format!(r#"{},{{"id": "wxyz-fm", "dir": "other", "outputs": {OUT}}}"#, station("wxyz-fm", ""))));
    assert!(e.contains("stations[1].id") && e.contains("wxyz-fm"), "{e}");
    // An id with a slash.
    let e = error(&one(&station("a/b", "")));
    assert!(e.contains("stations[0].id"), "{e}");
    // And a few more.
    let e = error(&one(&format!(r#"{},{}"#, station("one", ""), r#"{"id": "two", "dir": "st/one", "outputs": []}"#)));
    assert!(e.contains("stations[1]"), "{e}");
    let e = error(&one(&station("wxyz-fm", r#", "colour": "red""#)));
    assert!(e.contains("colour"), "{e}");
    let e = error(&one(&format!(
        r#"{{"id": "wxyz-fm", "dir": "st", "outputs": [{{"name": "main", "backend": "alsa", "device": "x"}}]}}"#
    )));
    assert!(e.contains("stations[0].outputs[0].backend"), "{e}");
    let e = error(&one(&format!(
        r#"{{"id": "wxyz-fm", "dir": "st", "outputs": [{{"name": "Main", "backend": "null", "device": "x"}}]}}"#
    )));
    assert!(e.contains("stations[0].outputs[0].name"), "{e}");
    let e = error(&one(&format!(
        r#"{{"id": "wxyz-fm", "dir": "st", "outputs": [{0},{0}]}}"#,
        r#"{"name": "main", "backend": "null", "device": "x"}"#
    )));
    assert!(e.contains("stations[0].outputs[1].name"), "{e}");
    let e = error(r#"{"runtime_dir": "run", "stations": []}"#);
    assert!(e.contains("stations"), "{e}");
    let e = error(r#"{"stations": []}"#);
    assert!(e.contains("runtime_dir"), "{e}");
    let e = error(&format!(r#"{{"runtime_dir": "run", "api": {{"port": 0}}, "stations": [{}]}}"#, station("s", "")));
    assert!(e.contains("api.port"), "{e}");
    let e = error(&one(&station("wxyz-fm", r#", "lookahead_blocks": 51"#)));
    assert!(e.contains("stations[0].lookahead_blocks"), "{e}");
}

#[test]
fn load_resolves_paths_from_the_files_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("aired.json");
    std::fs::write(&file, one(&station("wxyz-fm", ""))).unwrap();
    let s = settings::load(&file).unwrap();
    assert_eq!(s.runtime_dir, std::path::absolute(tmp.path()).unwrap().join("run"));
    let e = settings::load(&tmp.path().join("missing.json")).unwrap_err().to_string();
    assert!(e.contains("missing.json"), "{e}");
}

#[test]
fn check_prints_a_summary_or_the_error() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("aired.json");
    std::fs::write(&file, one(&station("wxyz-fm", ""))).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_aired-station")).arg("--settings").arg(&file).arg("--check").output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{out:?}");
    assert!(text.contains("wxyz-fm") && text.contains("main"), "{text}");
    // Nothing was started: no runtime folder was made.
    assert!(!tmp.path().join("run").exists());

    std::fs::write(&file, one(&station("wxyz-fm", r#", "lookahead_blocks": 9"#))).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_aired-station")).arg("--settings").arg(&file).arg("--check").output().unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("stations[0].lookahead_blocks"), "{err}");
}
