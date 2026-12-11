//! `aired.json`: the supervisor's settings, one file for every station on the PC.
//!
//! JSON through serde, unknown fields refused (a misspelt field is an error, never silently
//! ignored). Relative paths are taken from the settings file's own folder and normalised (the
//! real path when it exists). Station folders may not overlap each other or the runtime
//! folder, and no two outputs may share a channel of one device. Every error names
//! the field it is in, as a path such as `stations[1].outputs[0].backend`. The reference,
//! with a full example, is `docs/engine/station.md`. A settings change takes effect when the
//! supervisor is restarted.

use serde::Deserialize;
use std::fmt;
use std::path::{Component, Path, PathBuf};

/// The most stations one supervisor runs.
pub const MAX_STATIONS: usize = 8;
/// The sound backends `aired-output` knows (`--backend`).
pub const BACKENDS: [&str; 3] = ["cpal", "portaudio", "null"];

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// Shared-memory rings, control files, pid files, the lock and the children's logs.
    pub runtime_dir: PathBuf,
    #[serde(default)]
    pub api: ApiSettings,
    /// Leave crash dumps on in the output, engines and fallback player (`--crash-dumps`).
    #[serde(default)]
    pub crash_dumps: bool,
    /// The folder of the control API's two keys (`operator.key`, `assistant.key`). None: the
    /// old single key in `<runtime dir>/api-token`, the person's, as before.
    #[serde(default)]
    pub keys_dir: Option<PathBuf>,
    /// The assistant's key file, when it is not `<keys_dir>/assistant.key` (needs `keys_dir`).
    /// It lets the person's key sit in a folder the assistant's account cannot read, while the
    /// assistant's key sits where it can.
    #[serde(default)]
    pub assistant_key: Option<PathBuf>,
    /// None (or empty): no station yet. The supervisor then runs the control API and nothing
    /// else, waiting for setup ([`Settings::setup_needed`]).
    #[serde(default)]
    pub stations: Vec<StationSettings>,
    /// TEST ONLY: how often the `unknown` event is repeated while a process is waited for, in
    /// ms (default 60 000). Never set in production.
    #[serde(default)]
    pub test_unknown_repeat_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApiSettings {
    #[serde(default = "default_listen")]
    pub listen: String,
    /// 0: any free port (the one taken is written to `<runtime-dir>/api-port`).
    #[serde(default = "default_port")]
    pub port: u16,
    /// Whether the API may listen on an address other computers can reach (default false:
    /// it refuses to start on one).
    #[serde(default)]
    pub allow_lan: bool,
}

impl Default for ApiSettings {
    fn default() -> Self {
        ApiSettings { listen: default_listen(), port: default_port(), allow_lan: false }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StationSettings {
    /// Same rule as a log's station: `^[a-z0-9-]{1,32}$`.
    pub id: String,
    /// The station's folder: audio/, store/, logs/, fallback/, library.sqlite, state/.
    pub dir: PathBuf,
    #[serde(default = "default_target_lufs")]
    pub target_lufs: f64,
    /// 10 ms blocks the engines and the fallback player keep ready ahead of the playhead.
    #[serde(default = "default_lookahead_blocks")]
    pub lookahead_blocks: u64,
    /// Seconds of silence on air before the silence alarm; 0 switches the watch off.
    #[serde(default = "default_silence_seconds")]
    pub silence_seconds: u32,
    #[serde(default = "default_silence_dbfs")]
    pub silence_dbfs: f32,
    /// The station's audio folder. None: `<dir>/audio` ([`StationSettings::audio_dir`]).
    #[serde(default)]
    pub audio_dir: Option<PathBuf>,
    /// The folder logs are handed in to. None: `<dir>/logs` ([`StationSettings::logs_dir`]).
    #[serde(default)]
    pub logs_dir: Option<PathBuf>,
    /// At least one; the first is the main output (the one what aired is taken from).
    #[serde(default)]
    pub outputs: Vec<OutputSettings>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputSettings {
    /// Same rule as a station id; names the output's files.
    pub name: String,
    /// `cpal`, `portaudio` or `null`.
    pub backend: String,
    #[serde(default)]
    pub host_api: Option<String>,
    pub device: String,
    /// 1-based channel for left; right goes to the next one.
    #[serde(default = "default_first_channel")]
    pub first_channel: u16,
    #[serde(default = "default_period_frames")]
    pub period_frames: u32,
    #[serde(default)]
    pub exclusive: bool,
    /// TEST ONLY: extra arguments given to this output's `aired-output` (the tests use
    /// `["--tap"]` to read what played). Never set in production.
    #[serde(default)]
    pub test_args: Vec<String>,
}

fn default_listen() -> String {
    "127.0.0.1".to_string()
}
fn default_port() -> u16 {
    8787
}
fn default_target_lufs() -> f64 {
    -18.0
}
fn default_lookahead_blocks() -> u64 {
    aired_ring::DEFAULT_LOOKAHEAD_BLOCKS
}
fn default_silence_seconds() -> u32 {
    20
}
fn default_silence_dbfs() -> f32 {
    -60.0
}
fn default_first_channel() -> u16 {
    1
}
fn default_period_frames() -> u32 {
    256
}

/// Why settings could not be used. The text always says which file or field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsError {
    /// The file could not be read.
    Read { path: PathBuf, error: String },
    /// Not valid JSON, a field of the wrong type, an unknown or a missing field. serde's text
    /// names the field and the line.
    Json { error: String },
    /// A field holds a value that is not allowed.
    Invalid { field: String, problem: String },
}

impl fmt::Display for SettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SettingsError::Read { path, error } => write!(f, "cannot read {}: {error}", path.display()),
            SettingsError::Json { error } => write!(f, "not valid settings: {error}"),
            SettingsError::Invalid { field, problem } => write!(f, "{field}: {problem}"),
        }
    }
}

impl std::error::Error for SettingsError {}

fn invalid(field: impl Into<String>, problem: impl Into<String>) -> SettingsError {
    SettingsError::Invalid { field: field.into(), problem: problem.into() }
}

/// Reads, parses and checks the settings file at `path`. Relative paths in it are taken from
/// its folder.
pub fn load(path: &Path) -> Result<Settings, SettingsError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| SettingsError::Read { path: path.to_path_buf(), error: e.to_string() })?;
    let folder = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    parse(&text, folder)
}

/// Parses and checks settings; relative paths are taken from `base_dir`. Every path in the
/// result is absolute.
pub fn parse(text: &str, base_dir: &Path) -> Result<Settings, SettingsError> {
    let mut s: Settings = serde_json::from_str(text).map_err(|e| SettingsError::Json { error: e.to_string() })?;
    let base = std::path::absolute(base_dir).unwrap_or_else(|_| base_dir.to_path_buf());
    let resolve = |p: &Path| normalise(&base.join(p));
    if s.runtime_dir.as_os_str().is_empty() {
        return Err(invalid("runtime_dir", "must name a folder"));
    }
    s.runtime_dir = resolve(&s.runtime_dir);
    if let Some(k) = &mut s.keys_dir {
        if k.as_os_str().is_empty() {
            return Err(invalid("keys_dir", "must name a folder (or be left out)"));
        }
        *k = resolve(k);
    }
    if let Some(a) = &mut s.assistant_key {
        if s.keys_dir.is_none() {
            return Err(invalid("assistant_key", "needs keys_dir (the person's key goes there)"));
        }
        if a.as_os_str().is_empty() || a.file_name().is_none() {
            return Err(invalid("assistant_key", "must name a file (or be left out)"));
        }
        *a = resolve(a);
    }
    for (i, st) in s.stations.iter_mut().enumerate() {
        if !st.dir.as_os_str().is_empty() {
            st.dir = resolve(&st.dir);
        }
        for (field, dir) in [("audio_dir", &mut st.audio_dir), ("logs_dir", &mut st.logs_dir)] {
            if let Some(d) = dir {
                if d.as_os_str().is_empty() {
                    return Err(invalid(format!("stations[{i}].{field}"), "must name a folder (or be left out)"));
                }
                *d = resolve(d);
            }
        }
    }
    validate(&s)?;
    Ok(s)
}

/// An absolute path with `.` and `..` resolved: the real path (links followed) when it
/// exists, else worked out from its text. Two spellings of one folder compare equal.
fn normalise(p: &Path) -> PathBuf {
    if let Ok(real) = std::fs::canonicalize(p) {
        return strip_verbatim(real);
    }
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    let mut out = PathBuf::new();
    for c in abs.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Windows: `canonicalize` gives `\\?\C:\...`; the plain `C:\...` is what the programs and
/// people expect. Elsewhere unchanged.
fn strip_verbatim(p: PathBuf) -> PathBuf {
    let text = p.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => p,
    }
}

/// Whether one folder is the other or inside it.
fn overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

fn validate(s: &Settings) -> Result<(), SettingsError> {
    if s.api.listen.parse::<std::net::IpAddr>().is_err() {
        return Err(invalid("api.listen", format!("{:?} is not an IP address such as 127.0.0.1", s.api.listen)));
    }
    if s.stations.len() > MAX_STATIONS {
        return Err(invalid(
            "stations",
            format!("at most {MAX_STATIONS} stations can run on one PC; there are {}", s.stations.len()),
        ));
    }
    for (i, st) in s.stations.iter().enumerate() {
        validate_station(s, i, st)?;
    }
    validate_cards(s)
}

/// No two outputs play on overlapping channel pairs of one device (the null backend, which
/// has no real device, excepted).
fn validate_cards(s: &Settings) -> Result<(), SettingsError> {
    let all: Vec<(String, &OutputSettings)> = s
        .stations
        .iter()
        .enumerate()
        .flat_map(|(i, st)| st.outputs.iter().enumerate().map(move |(k, o)| (format!("stations[{i}].outputs[{k}]"), o)))
        .filter(|(_, o)| o.backend != "null")
        .collect();
    let host = |o: &OutputSettings| o.host_api.as_deref().unwrap_or("").to_ascii_lowercase();
    for (n, (at, o)) in all.iter().enumerate() {
        let clash = all[..n].iter().find(|(_, p)| {
            p.backend == o.backend
                && host(p) == host(o)
                && p.device.trim().eq_ignore_ascii_case(o.device.trim())
                && p.first_channel.abs_diff(o.first_channel) <= 1
        });
        if let Some((other, p)) = clash {
            return Err(invalid(
                format!("{at}.first_channel"),
                format!(
                    "channels {} and {} of {} device {:?} overlap {other} (channels {} and {})",
                    o.first_channel,
                    u32::from(o.first_channel) + 1,
                    o.backend,
                    o.device,
                    p.first_channel,
                    u32::from(p.first_channel) + 1
                ),
            ));
        }
    }
    Ok(())
}

fn validate_station(s: &Settings, i: usize, st: &StationSettings) -> Result<(), SettingsError> {
    let at = |f: &str| format!("stations[{i}].{f}");
    if !aired_log::valid_station_id(&st.id) {
        return Err(invalid(at("id"), format!("{:?} is not a station id: 1 to 32 lowercase letters, digits or '-'", st.id)));
    }
    if let Some(j) = s.stations[..i].iter().position(|o| o.id == st.id) {
        return Err(invalid(at("id"), format!("{:?} is also the id of stations[{j}]", st.id)));
    }
    if st.dir.as_os_str().is_empty() {
        return Err(invalid(at("dir"), "must name the station's folder"));
    }
    if let Some(j) = s.stations[..i].iter().position(|o| overlap(&o.dir, &st.dir)) {
        return Err(invalid(
            at("dir"),
            format!("{} is, contains or is inside the folder of stations[{j}]", st.dir.display()),
        ));
    }
    if overlap(&st.dir, &s.runtime_dir) {
        return Err(invalid(
            at("dir"),
            format!("{} is, contains or is inside the runtime folder {}", st.dir.display(), s.runtime_dir.display()),
        ));
    }
    if !st.target_lufs.is_finite() || !(-70.0..=0.0).contains(&st.target_lufs) {
        return Err(invalid(at("target_lufs"), "must be a loudness between -70 and 0 LUFS"));
    }
    let (lo, hi) = (aired_ring::MIN_LOOKAHEAD_BLOCKS, aired_ring::MAX_LOOKAHEAD_BLOCKS);
    if !(lo..=hi).contains(&st.lookahead_blocks) {
        return Err(invalid(
            at("lookahead_blocks"),
            format!("must be between {lo} and {hi} (blocks of 10 ms); it is {}", st.lookahead_blocks),
        ));
    }
    if !st.silence_dbfs.is_finite() || st.silence_dbfs > 0.0 {
        return Err(invalid(at("silence_dbfs"), "must be a level of 0 dBFS or below"));
    }
    if st.outputs.is_empty() {
        return Err(invalid(at("outputs"), "at least one output is needed; the first is the main output"));
    }
    for (k, o) in st.outputs.iter().enumerate() {
        let at = |f: &str| format!("stations[{i}].outputs[{k}].{f}");
        if !aired_log::valid_station_id(&o.name) {
            return Err(invalid(
                at("name"),
                format!("{:?} is not an output name: 1 to 32 lowercase letters, digits or '-'", o.name),
            ));
        }
        if let Some(j) = st.outputs[..k].iter().position(|p| p.name == o.name) {
            return Err(invalid(at("name"), format!("{:?} is also the name of outputs[{j}]", o.name)));
        }
        if !BACKENDS.contains(&o.backend.as_str()) {
            return Err(invalid(at("backend"), format!("{:?} is not one of cpal, portaudio, null", o.backend)));
        }
        if o.device.trim().is_empty() {
            return Err(invalid(at("device"), "must name the sound device"));
        }
        if o.first_channel == 0 || o.first_channel == u16::MAX {
            return Err(invalid(at("first_channel"), "must be between 1 and 65534"));
        }
        if o.period_frames == 0 {
            return Err(invalid(at("period_frames"), "must be at least 1"));
        }
    }
    Ok(())
}

impl StationSettings {
    /// The station's audio folder: `audio_dir`, or `<dir>/audio`.
    pub fn audio_dir(&self) -> PathBuf {
        self.audio_dir.clone().unwrap_or_else(|| self.dir.join("audio"))
    }

    /// The folder logs are handed in to: `logs_dir`, or `<dir>/logs`.
    pub fn logs_dir(&self) -> PathBuf {
        self.logs_dir.clone().unwrap_or_else(|| self.dir.join("logs"))
    }
}

impl Settings {
    /// No station yet: the supervisor runs the control API and nothing else, waiting for
    /// setup.
    pub fn setup_needed(&self) -> bool {
        self.stations.is_empty()
    }

    /// The person's key file: `<keys_dir>/operator.key`, or `<runtime dir>/api-token` without
    /// a keys folder.
    pub fn operator_key_path(&self) -> PathBuf {
        match &self.keys_dir {
            Some(k) => k.join(crate::access::OPERATOR_KEY_FILE),
            None => self.runtime_dir.join(crate::api::TOKEN_FILE),
        }
    }

    /// The assistant's key file: `assistant_key`, else `<keys_dir>/assistant.key`; None without a
    /// keys folder (there is no assistant's key then).
    pub fn assistant_key_path(&self) -> Option<PathBuf> {
        let dir = self.keys_dir.as_ref()?;
        Some(self.assistant_key.clone().unwrap_or_else(|| dir.join(crate::access::ASSISTANT_KEY_FILE)))
    }

    /// The settings in plain English, for `--check`. Warns about station folders that do not
    /// exist (yet).
    pub fn summary(&self) -> String {
        let mut lines = vec![
            format!("Runtime folder: {}", self.runtime_dir.display()),
            if self.api.port == 0 {
                format!("Control API address: {} (any free port, written to api-port in the runtime folder)", self.api.listen)
            } else {
                format!("Control API address: {}:{}", self.api.listen, self.api.port)
            },
            format!("Crash dumps: {}", if self.crash_dumps { "on" } else { "off" }),
            match &self.keys_dir {
                Some(_) => format!(
                    "Keys: the person's in {}; the assistant's in {}",
                    self.operator_key_path().display(),
                    self.assistant_key_path().unwrap_or_default().display()
                ),
                None => "Key: one, in api-token in the runtime folder".to_string(),
            },
        ];
        if self.setup_needed() {
            lines.push(
                "No stations yet: Aired is waiting for setup. It runs only the control API until a station is set up."
                    .to_string(),
            );
            return lines.join("\n") + "\n";
        }
        lines.push(format!("{} station(s):", self.stations.len()));
        for st in &self.stations {
            lines.push(format!("  {} in {}", st.id, st.dir.display()));
            if !st.dir.is_dir() {
                lines.push("    warning: this folder does not exist".to_string());
            }
            if st.audio_dir.is_some() || st.logs_dir.is_some() {
                lines.push(format!("    audio from {}; logs from {}", st.audio_dir().display(), st.logs_dir().display()));
            }
            lines.push(format!(
                "    files evened out to {} LUFS; audio kept ready {} ms ahead of air",
                st.target_lufs,
                st.lookahead_blocks * 10
            ));
            lines.push(if st.silence_seconds == 0 {
                "    silence watch off".to_string()
            } else {
                format!("    silence alarm after {} s below {} dBFS", st.silence_seconds, st.silence_dbfs)
            });
            for (k, o) in st.outputs.iter().enumerate() {
                let host = o.host_api.as_deref().map(|h| format!(" ({h})")).unwrap_or_default();
                lines.push(format!(
                    "    output {}{}: {}{host} device {:?}, channels {} and {}, {} frames per period{}",
                    o.name,
                    if k == 0 { " (main)" } else { "" },
                    o.backend,
                    o.device,
                    o.first_channel,
                    u32::from(o.first_channel) + 1,
                    o.period_frames,
                    if o.exclusive { ", exclusive" } else { "" }
                ));
            }
        }
        lines.join("\n") + "\n"
    }
}
