//! Where results go and what their files are called.
//!
//! - The results directory defaults to `bakeoff-results/<hostname>`.
//! - A result file is `<subcommand>-<backend>-<host-api>-<timestamp>.json`, with `default` as
//!   the host API when none was given, and the timestamp in UTC as `YYYYMMDDTHHMMSSZ` (no
//!   characters Windows forbids in file names). Characters other than ASCII letters, digits,
//!   `-` and `_` in the parts are replaced by `-`. A name already taken gets `-2`, `-3`, ...
//!   before `.json`, so a result is never overwritten.

use std::path::{Path, PathBuf};

/// This machine's name.
pub fn host() -> String {
    gethostname::gethostname().to_string_lossy().into_owned()
}

/// `given`, else `bakeoff-results/<hostname>`.
pub fn results_dir(given: Option<&Path>) -> PathBuf {
    given.map_or_else(|| Path::new("bakeoff-results").join(file_part(&host())), Path::to_path_buf)
}

/// Keeps ASCII letters, digits, `-` and `_`; anything else becomes `-`.
pub fn file_part(s: &str) -> String {
    let p: String = s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' }).collect();
    if p.is_empty() { "unknown".to_owned() } else { p }
}

/// UTC `YYYYMMDDTHHMMSSZ` for nanoseconds since the Unix epoch.
pub fn timestamp(ns: u64) -> String {
    let secs = ns / 1_000_000_000;
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z", rem / 3_600, rem / 60 % 60, rem % 60)
}

/// `<subcommand>-<backend>-<host-api>-<timestamp>.json`.
pub fn file_name(subcommand: &str, backend: &str, host_api: Option<&str>, stamp: &str) -> String {
    let host_api = host_api.map_or_else(|| "default".to_owned(), file_part);
    format!("{}-{}-{host_api}-{}.json", file_part(subcommand), file_part(backend), file_part(stamp))
}

/// Writes `value` (pretty JSON) to `dir/name`, or to `name` with `-2`, `-3`, ... before
/// `.json` if that file already exists. Returns the path written.
pub fn write(dir: &Path, name: &str, value: &serde_json::Value) -> Result<PathBuf, String> {
    let mut value = value.clone();
    if let Some(o) = value.as_object_mut() {
        o.entry("source").or_insert_with(source);
    }
    let text = serde_json::to_string_pretty(&value).map_err(|e| e.to_string())? + "\n";
    let stem = name.strip_suffix(".json").unwrap_or(name);
    for n in 1u32.. {
        let candidate = if n == 1 { dir.join(name) } else { dir.join(format!("{stem}-{n}.json")) };
        let opened = std::fs::OpenOptions::new().write(true).create_new(true).open(&candidate);
        match opened {
            Ok(mut f) => {
                use std::io::Write;
                f.write_all(text.as_bytes()).map_err(|e| format!("cannot write {}: {e}", candidate.display()))?;
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 1000 => continue,
            Err(e) => return Err(format!("cannot write {}: {e}", candidate.display())),
        }
    }
    unreachable!("the loop returns by n = 1000")
}

/// Which source the programs were built from, best effort: `{"commit": <hash or null>,
/// "dirty": <true if tracked files differ from it, or null>}`, read with `git` from this
/// crate's source tree at run time (the soak and the station run refuse programs older than
/// their sources, so the tree is what they were built from). Null where git or the tree is
/// not there.
pub fn source() -> serde_json::Value {
    let dir = env!("CARGO_MANIFEST_DIR");
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
    };
    let commit = git(&["rev-parse", "HEAD"]).filter(|c| c.len() == 40);
    let dirty = commit.as_ref().and_then(|_| git(&["status", "--porcelain", "--untracked-files=no"])).map(|s| !s.is_empty());
    serde_json::json!({ "commit": commit, "dirty": dirty })
}

/// Copies `files` (source, name to keep it under) into `<dir>/artefacts/<stem of
/// result_file>/`, so a real-engine run's tap and reference checksums can be checked again
/// after the run directory is gone. A tap is a few MB per hour of air. Returns the folder.
pub fn keep_artefacts(dir: &Path, result_file: &Path, files: &[(PathBuf, String)]) -> Result<PathBuf, String> {
    let stem = result_file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "run".to_owned());
    let to = dir.join("artefacts").join(stem);
    std::fs::create_dir_all(&to).map_err(|e| format!("cannot create {}: {e}", to.display()))?;
    for (from, name) in files {
        std::fs::copy(from, to.join(name)).map_err(|e| format!("cannot copy {}: {e}", from.display()))?;
    }
    Ok(to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_result_says_which_source_it_ran() {
        let d = tempfile::tempdir().unwrap();
        let p = write(d.path(), "x.json", &serde_json::json!({ "test": "x" })).unwrap();
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
        let src = &v["source"];
        assert!(src.is_object(), "{v}");
        // In this repository the commit is known (best effort elsewhere: null).
        assert_eq!(src["commit"].as_str().map(str::len), Some(40), "{src}");
        assert!(src["dirty"].is_boolean(), "{src}");
    }

    #[test]
    fn timestamp_is_utc_and_file_name_safe() {
        assert_eq!(timestamp(0), "19700101T000000Z");
        // 2026-12-03 14:25:01 UTC.
        assert_eq!(timestamp(1_796_307_901_000_000_000), "20261203T142501Z");
        assert_eq!(timestamp(951_782_400_000_000_000), "20000229T000000Z");
    }

    #[test]
    fn file_part_replaces_odd_characters() {
        assert_eq!(file_part("ASIO"), "ASIO");
        assert_eq!(file_part("Windows WASAPI"), "Windows-WASAPI");
        assert_eq!(file_part("a/b:c*"), "a-b-c-");
        assert_eq!(file_part(""), "unknown");
    }

    #[test]
    fn result_file_names() {
        let stamp = "20261203T142501Z";
        assert_eq!(file_name("dropouts", "cpal", Some("ASIO"), stamp), "dropouts-cpal-ASIO-20261203T142501Z.json");
        assert_eq!(file_name("open-time", "null", None, stamp), "open-time-null-default-20261203T142501Z.json");
        assert_eq!(
            file_name("shared-card", "portaudio", Some("Windows WASAPI"), stamp),
            "shared-card-portaudio-Windows-WASAPI-20261203T142501Z.json"
        );
    }

    #[test]
    fn write_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let v = serde_json::json!({ "a": 1 });
        let a = write(dir.path(), "x-null-default-1.json", &v).unwrap();
        let b = write(dir.path(), "x-null-default-1.json", &v).unwrap();
        assert_eq!(a, dir.path().join("x-null-default-1.json"));
        assert_eq!(b, dir.path().join("x-null-default-1-2.json"));
        let mut back: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&b).unwrap()).unwrap();
        // Every result also says which source it ran (see `every_result_says_which_source_it_ran`).
        assert!(back.as_object_mut().unwrap().remove("source").is_some());
        assert_eq!(back, v);
    }
}
