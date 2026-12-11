//! Log types, JSON reading and writing.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use time::format_description::well_known::Rfc3339;
use time::macros::format_description;
use time::{Date, OffsetDateTime, PrimitiveDateTime};

use crate::validate::validate;

/// One station's schedule for one day.
#[derive(Debug, Clone, PartialEq)]
pub struct Log {
    pub station: String,
    pub date: Date,
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Song,
    VoiceTrack,
    Spot,
    Imaging,
    Liner,
    Id,
    Sweeper,
    Bed,
    Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timing {
    Hard,
    Soft,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Segue {
    Cue,
    Cut,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// Unique within the log, `^[A-Za-z0-9_-]{1,64}$`.
    pub id: String,
    pub kind: Kind,
    /// Path relative to `<station-dir>/audio`, forward slashes; `None` for commands.
    pub audio: Option<String>,
    /// Scheduled start; the offset is required.
    pub time: OffsetDateTime,
    pub timing: Timing,
    pub segue: Segue,
    pub droppable: bool,
    /// The log hour this item belongs to, 0..=24.
    pub hour: Option<u8>,
    pub break_id: Option<String>,
    pub title: Option<String>,
    pub artist: Option<String>,
    /// Command items only.
    pub command: Option<String>,
}

impl Kind {
    /// The name a log file uses for it: `song`, `voice_track`, `spot`, ...
    pub fn name(self) -> &'static str {
        name_of(&KINDS, self)
    }
}

impl Item {
    /// Start time in 10 ms blocks since the Unix epoch (UTC), rounded down.
    pub fn start_block(&self) -> u64 {
        let nanos = self.time.unix_timestamp_nanos().div_euclid(10_000_000);
        u64::try_from(nanos).unwrap_or(0)
    }
}

impl Log {
    /// Whether item `index` starts at its scheduled time, cutting whatever is still playing:
    /// a hard item, or the first item of a log that has no hard item at all.
    ///
    /// The second half is what keeps a log without any fixed time on the clock: such a log is
    /// started at its first item's time exactly as if that item were hard, so every day has
    /// an anchor that depends on nothing but the log itself.
    pub fn fixed_start(&self, index: usize) -> bool {
        match self.items.get(index) {
            Some(item) if item.timing == Timing::Hard => true,
            Some(_) => index == 0 && !self.has_hard_item(),
            None => false,
        }
    }

    /// Whether any item is hard.
    pub fn has_hard_item(&self) -> bool {
        self.items.iter().any(|i| i.timing == Timing::Hard)
    }

    /// The items that start at their scheduled time ([`Log::fixed_start`]), in log order.
    pub fn fixed_starts(&self) -> impl Iterator<Item = &Item> {
        let first_stands_in = !self.has_hard_item();
        self.items.iter().enumerate().filter(move |(i, item)| item.timing == Timing::Hard || (*i == 0 && first_stands_in)).map(|(_, item)| item)
    }

    /// FNV-1a 64 of the canonical JSON.
    pub fn fnv(&self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in to_json(self).bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    }
}

/// Every variant carries the offending item id (or index/value where no id exists).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogError {
    Json(String),
    Version(u64),
    BadStation(String),
    BadId(String),
    DuplicateId(String),
    MissingOffset(String),
    OutOfOrder(String),
    HardTimesCollide(String),
    AudioMissing(String),
    AudioPathEscapes(String),
    CommandHasAudio(String),
    BadHour(String),
    /// An item's time is outside [log date - 1 day, log date + 2 days) UTC.
    TimeOutsideDate(String),
    Empty,
    /// A published version's file could not be read.
    Io(String),
    /// A published version's file is not there (removed from outside: `publish` writes it
    /// before listing it, and nothing deletes listed versions).
    NotFound(String),
    /// A published version's file does not hash to the fnv its list line names.
    FnvMismatch { expected: u64, found: u64 },
    /// The log's first item is not marked hard ([`crate::check_for_air`]): not an error of
    /// form, the log is valid and is played.
    FirstItemNotHard,
}

impl fmt::Display for LogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LogError::Json(m) => write!(f, "log is not valid: {m}"),
            LogError::Version(v) => write!(f, "unknown aired_log version {v}"),
            LogError::BadStation(s) => write!(f, "bad station id {s:?}"),
            LogError::BadId(i) => write!(f, "bad item id {i:?}"),
            LogError::DuplicateId(i) => write!(f, "duplicate item id {i:?}"),
            LogError::MissingOffset(i) => write!(f, "item {i:?}: time has no UTC offset"),
            LogError::OutOfOrder(i) => write!(f, "item {i:?} is earlier than the item before it"),
            LogError::HardTimesCollide(i) => {
                write!(f, "item {i:?}: two hard items at the same time")
            }
            LogError::AudioMissing(i) => write!(f, "item {i:?} has no audio"),
            LogError::AudioPathEscapes(i) => {
                write!(f, "item {i:?}: audio path must be relative with forward slashes")
            }
            LogError::CommandHasAudio(i) => write!(f, "command item {i:?} must not have audio"),
            LogError::BadHour(i) => write!(f, "item {i:?}: hour must be 0..=24"),
            LogError::TimeOutsideDate(i) => write!(
                f,
                "item {i:?}: time is too far from the log's date (allowed: from the day before to the day after, UTC)"
            ),
            LogError::Empty => write!(f, "log has no items"),
            LogError::Io(m) | LogError::NotFound(m) => write!(f, "{m}"),
            LogError::FirstItemNotHard => {
                write!(f, "the first item of the log has no fixed time (it should be hard: it anchors the day)")
            }
            LogError::FnvMismatch { expected, found } => write!(
                f,
                "the file does not match its published version (fnv {found:016x}, listed as {expected:016x})"
            ),
        }
    }
}

impl std::error::Error for LogError {}

#[derive(Deserialize, Serialize)]
struct RawLog {
    aired_log: u64,
    station: String,
    date: String,
    items: Vec<RawItem>,
}

#[derive(Deserialize, Serialize)]
struct RawItem {
    id: String,
    kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    audio: Option<String>,
    time: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timing: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    segue: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    droppable: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hour: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    break_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    artist: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    command: Option<String>,
}

const KINDS: [(&str, Kind); 9] = [
    ("song", Kind::Song),
    ("voice_track", Kind::VoiceTrack),
    ("spot", Kind::Spot),
    ("imaging", Kind::Imaging),
    ("liner", Kind::Liner),
    ("id", Kind::Id),
    ("sweeper", Kind::Sweeper),
    ("bed", Kind::Bed),
    ("command", Kind::Command),
];
const TIMINGS: [(&str, Timing); 3] =
    [("hard", Timing::Hard), ("soft", Timing::Soft), ("none", Timing::None)];
const SEGUES: [(&str, Segue); 2] = [("cue", Segue::Cue), ("cut", Segue::Cut)];

fn name_of<T: PartialEq + Copy>(table: &[(&'static str, T)], v: T) -> &'static str {
    table.iter().find(|(_, t)| *t == v).map_or("", |(n, _)| n)
}

fn lookup<T: Copy>(
    table: &[(&str, T)],
    what: &str,
    item: &str,
    value: &str,
) -> Result<T, LogError> {
    table
        .iter()
        .find(|(n, _)| *n == value)
        .map(|(_, t)| *t)
        .ok_or_else(|| LogError::Json(format!("item {item:?}: unknown {what} {value:?}")))
}

fn parse_time(item: &str, s: &str) -> Result<OffsetDateTime, LogError> {
    if let Ok(t) = OffsetDateTime::parse(s, &Rfc3339) {
        return Ok(t);
    }
    let naive = format_description!(
        "[year]-[month]-[day]T[hour]:[minute]:[second][optional [.[subsecond]]]"
    );
    if PrimitiveDateTime::parse(s, &naive).is_ok() {
        return Err(LogError::MissingOffset(item.to_string()));
    }
    Err(LogError::Json(format!("item {item:?}: bad time {s:?}")))
}

pub(crate) const DATE_FORMAT: &[time::format_description::BorrowedFormatItem<'static>] =
    format_description!("[year]-[month]-[day]");

/// Read and validate a log.
pub fn parse(json: &str) -> Result<Log, LogError> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|e| LogError::Json(e.to_string()))?;
    if let Some(v) = value.get("aired_log").and_then(serde_json::Value::as_u64) {
        if v != 1 {
            return Err(LogError::Version(v));
        }
    }
    let raw: RawLog = serde_json::from_value(value).map_err(|e| LogError::Json(e.to_string()))?;
    let date = Date::parse(&raw.date, DATE_FORMAT)
        .map_err(|_| LogError::Json(format!("bad date {:?}", raw.date)))?;
    let mut items = Vec::with_capacity(raw.items.len());
    for r in raw.items {
        let id = r.id;
        let hour = match r.hour {
            None => None,
            Some(h) => Some(u8::try_from(h).map_err(|_| LogError::BadHour(id.clone()))?),
        };
        items.push(Item {
            kind: lookup(&KINDS, "kind", &id, &r.kind)?,
            time: parse_time(&id, &r.time)?,
            timing: match r.timing {
                Some(t) => lookup(&TIMINGS, "timing", &id, &t)?,
                None => Timing::None,
            },
            segue: match r.segue {
                Some(s) => lookup(&SEGUES, "segue", &id, &s)?,
                None => Segue::Cue,
            },
            droppable: r.droppable.unwrap_or(false),
            audio: r.audio,
            hour,
            break_id: r.break_id,
            title: r.title,
            artist: r.artist,
            command: r.command,
            id,
        });
    }
    let log = Log { station: raw.station, date, items };
    validate(&log)?;
    Ok(log)
}

/// Canonical JSON; `parse(to_json(l)) == l` for any valid log.
pub fn to_json(log: &Log) -> String {
    let raw = RawLog {
        aired_log: 1,
        station: log.station.clone(),
        date: log.date.format(DATE_FORMAT).expect("date formats"),
        items: log
            .items
            .iter()
            .map(|i| RawItem {
                id: i.id.clone(),
                kind: name_of(&KINDS, i.kind).to_string(),
                audio: i.audio.clone(),
                time: i.time.format(&Rfc3339).expect("time formats"),
                timing: Some(name_of(&TIMINGS, i.timing).to_string()),
                segue: Some(name_of(&SEGUES, i.segue).to_string()),
                droppable: Some(i.droppable),
                hour: i.hour.map(i64::from),
                break_id: i.break_id.clone(),
                title: i.title.clone(),
                artist: i.artist.clone(),
                command: i.command.clone(),
            })
            .collect(),
    };
    serde_json::to_string_pretty(&raw).expect("log serializes")
}

/// `<station-dir>/logs/<YYYY-MM-DD>.json`
pub fn log_path(station_dir: &Path, date: Date) -> PathBuf {
    let name = format!("{}.json", date.format(DATE_FORMAT).expect("date formats"));
    station_dir.join("logs").join(name)
}
