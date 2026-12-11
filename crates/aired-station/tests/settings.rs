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
    // No station is setup mode, not an error (zero_stations_is_setup_mode).
    assert!(parse(r#"{"runtime_dir": "run", "stations": []}"#).unwrap().setup_needed());
    let e = error(r#"{"stations": []}"#);
    assert!(e.contains("runtime_dir"), "{e}");
    // Port 0 is any free port; an address other computers can reach is taken by the settings
    // (the API itself refuses it at start without allow_lan, and the supervisor runs on).
    let ok = parse(&format!(r#"{{"runtime_dir": "run", "api": {{"port": 0, "listen": "0.0.0.0"}}, "stations": [{}]}}"#, station("s", ""))).unwrap();
    assert_eq!((ok.api.port, ok.api.allow_lan), (0, false));
    let ok = parse(&format!(r#"{{"runtime_dir": "run", "api": {{"allow_lan": true}}, "stations": [{}]}}"#, station("s", ""))).unwrap();
    assert!(ok.api.allow_lan);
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

fn st(id: &str, dir: &str, outputs: &str) -> String {
    format!(r#"{{"id": "{id}", "dir": "{dir}", "outputs": {outputs}}}"#)
}

fn card(name: &str, backend: &str, device: &str, first: u16) -> String {
    format!(r#"{{"name": "{name}", "backend": "{backend}", "device": "{device}", "first_channel": {first}}}"#)
}

#[test]
fn folders_may_not_overlap() {
    // Nested station folders.
    let e = error(&one(&format!("{},{}", st("a", "st/a", OUT), st("b", "st/a/b", OUT))));
    assert!(e.contains("stations[1].dir"), "{e}");
    let e = error(&one(&format!("{},{}", st("a", "st/a/b", OUT), st("b", "st/a", OUT))));
    assert!(e.contains("stations[1].dir"), "{e}");
    // The same folder written two ways.
    let e = error(&one(&format!("{},{}", st("a", "st/a", OUT), st("b", "st/x/../a", OUT))));
    assert!(e.contains("stations[1].dir"), "{e}");
    // A station folder inside the runtime folder, and the other way round.
    let e = error(&one(&st("a", "run/a", OUT)));
    assert!(e.contains("stations[0].dir") && e.contains("runtime"), "{e}");
    let e = error(&format!(r#"{{"runtime_dir": "st/a/run", "stations": [{}]}}"#, st("a", "st/a", OUT)));
    assert!(e.contains("stations[0].dir") && e.contains("runtime"), "{e}");
    let e = error(&format!(r#"{{"runtime_dir": "st/a", "stations": [{}]}}"#, st("a", "st/a", OUT)));
    assert!(e.contains("stations[0].dir"), "{e}");
    // Siblings whose names share a prefix are fine.
    parse(&one(&format!("{},{}", st("a", "st/a", OUT), st("b", "st/ab", OUT)))).unwrap();
}

#[test]
fn two_outputs_may_not_share_channels_of_one_device() {
    let two = |o1: String, o2: String| one(&format!("{},{}", st("a", "st/a", &format!("[{o1}]")), st("b", "st/b", &format!("[{o2}]"))));
    // Overlapping pairs on one card: 1-2 and 2-3.
    let e = error(&two(card("main", "cpal", "Speakers", 1), card("main", "cpal", "speakers", 2)));
    assert!(e.contains("stations[1].outputs[0]") && e.contains("stations[0].outputs[0]"), "{e}");
    // The same pair within one station.
    let e = error(&one(&st("a", "st/a", &format!("[{},{}]", card("main", "cpal", "Speakers", 3), card("alt", "cpal", "Speakers", 3)))));
    assert!(e.contains("stations[0].outputs[1]"), "{e}");
    // 1-2 and 3-4 are separate; another device or backend is separate; the null backend is shared.
    parse(&two(card("main", "cpal", "Speakers", 1), card("main", "cpal", "Speakers", 3))).unwrap();
    parse(&two(card("main", "cpal", "Speakers", 1), card("main", "cpal", "Line 1", 1))).unwrap();
    parse(&two(card("main", "cpal", "Speakers", 1), card("main", "portaudio", "Speakers", 1))).unwrap();
    parse(&two(card("main", "null", "Null Output", 1), card("main", "null", "Null Output", 1))).unwrap();
}

#[test]
fn zero_stations_is_setup_mode() {
    for text in [r#"{"runtime_dir": "run", "stations": []}"#, r#"{"runtime_dir": "run"}"#] {
        let s = parse(text).unwrap();
        assert!(s.setup_needed(), "{text}");
        assert!(s.stations.is_empty());
        assert!(s.summary().contains("waiting for setup"), "{}", s.summary());
    }
    assert!(!parse(&one(&station("wxyz-fm", ""))).unwrap().setup_needed());
    // A keys folder, relative to the settings file's folder; without one, None (the old key).
    let s = parse(r#"{"runtime_dir": "run", "keys_dir": "keys"}"#).unwrap();
    assert_eq!(s.keys_dir, Some(base().join("keys")));
    assert_eq!(parse(r#"{"runtime_dir": "run"}"#).unwrap().keys_dir, None);
    // --check says so, and starts nothing.
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("aired.json");
    std::fs::write(&file, r#"{"runtime_dir": "run", "stations": []}"#).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_aired-station")).arg("--settings").arg(&file).arg("--check").output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{out:?}");
    assert!(text.contains("No stations yet") && text.contains("waiting for setup"), "{text}");
    assert!(!tmp.path().join("run").exists());
}

#[test]
fn audio_and_logs_dir_default_inside_station_dir() {
    let s = parse(&one(&station("wxyz-fm", ""))).unwrap();
    let st = &s.stations[0];
    assert_eq!((st.audio_dir.as_ref(), st.logs_dir.as_ref()), (None, None));
    assert_eq!(st.audio_dir(), st.dir.join("audio"));
    assert_eq!(st.logs_dir(), st.dir.join("logs"));
    // Set: relative to the settings file's folder, like every other path.
    let s = parse(&one(&station("wxyz-fm", r#", "audio_dir": "music", "logs_dir": "/x/logs""#))).unwrap();
    let st = &s.stations[0];
    assert_eq!(st.audio_dir(), base().join("music"));
    assert_eq!(st.logs_dir(), if cfg!(windows) { PathBuf::from(r"C:\x\logs") } else { PathBuf::from("/x/logs") });
    let e = error(&one(&station("wxyz-fm", r#", "audio_dir": """#)));
    assert!(e.contains("stations[0].audio_dir"), "{e}");
}

/// An argument that is not text (a file name in another encoding) is a plain error, never a
/// crash.
#[cfg(unix)]
#[test]
fn an_argument_that_is_not_text_is_a_plain_error() {
    use std::os::unix::ffi::OsStrExt;
    let odd = std::ffi::OsStr::from_bytes(b"/tmp/\xff\xfe.json");
    for args in [vec![std::ffi::OsStr::new("--settings"), odd], vec![odd]] {
        let out = Command::new(env!("CARGO_BIN_EXE_aired-station")).args(&args).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{out:?}");
        assert!(!err.contains("panicked"), "{err}");
    }
}

/// `assistant_key` puts the assistant's key in a file of its own choosing (so the person's key
/// can sit where the assistant's account cannot read it). It needs `keys_dir`.
#[test]
fn the_assistant_key_may_live_elsewhere() {
    let s = parse(r#"{"runtime_dir": "run", "keys_dir": "keys", "assistant_key": "shared/assistant.key", "stations": []}"#).unwrap();
    assert_eq!(s.assistant_key_path(), Some(base().join("shared").join("assistant.key")));
    assert_eq!(s.operator_key_path(), base().join("keys").join("operator.key"));
    let s = parse(r#"{"runtime_dir": "run", "keys_dir": "keys", "stations": []}"#).unwrap();
    assert_eq!(s.assistant_key_path(), Some(base().join("keys").join("assistant.key")));
    let s = parse(r#"{"runtime_dir": "run", "stations": []}"#).unwrap();
    assert_eq!((s.assistant_key_path(), s.operator_key_path()), (None, base().join("run").join("api-token")));
    let e = error(r#"{"runtime_dir": "run", "assistant_key": "a.key", "stations": []}"#);
    assert!(e.contains("assistant_key") && e.contains("keys_dir"), "{e}");
    let e = error(r#"{"runtime_dir": "run", "keys_dir": "keys", "assistant_key": "", "stations": []}"#);
    assert!(e.contains("assistant_key"), "{e}");
}

/// `--check` warns when the person's key can be read by other users, and when this account
/// can read both keys; it never changes or makes a key file.
#[cfg(unix)]
#[test]
fn check_warns_about_who_can_read_the_keys() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let keys = tmp.path().join("keys");
    std::fs::create_dir(&keys).unwrap();
    let file = tmp.path().join("aired.json");
    std::fs::write(&file, r#"{"runtime_dir": "run", "keys_dir": "keys", "stations": []}"#).unwrap();
    let check = || {
        let out = Command::new(env!("CARGO_BIN_EXE_aired-station")).arg("--settings").arg(&file).arg("--check").output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let open = "can be read by other users";
    let both = "an assistant running as this user could read the person's key";
    // No key files yet: nothing to warn about, and nothing is made.
    let text = check();
    assert!(!text.contains(open) && !text.contains(both), "{text}");
    assert_eq!(std::fs::read_dir(&keys).unwrap().count(), 0);
    let put = |name: &str, mode: u32| {
        let p = keys.join(name);
        std::fs::write(&p, format!("{}\n", "a".repeat(63) + &(name.len() % 10).to_string())).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    put("operator.key", 0o600);
    let text = check();
    assert!(!text.contains(open) && !text.contains(both), "{text}");
    put("operator.key", 0o644);
    let text = check();
    assert!(text.contains(open), "{text}");
    put("assistant.key", 0o644);
    put("operator.key", 0o600);
    let text = check();
    assert!(!text.contains(open) && text.contains(both), "{text}");
    for (name, mode) in [("operator.key", 0o600), ("assistant.key", 0o644)] {
        assert_eq!(std::fs::metadata(keys.join(name)).unwrap().permissions().mode() & 0o777, mode, "{name} untouched");
    }
}
