//! On-air commands: skip, stop, resume (back to the log), play now, reload a log. Shared by
//! the control API and, later, the MCP server and the command line.
//!
//! A command changes what plays only through a record both engines read before every block
//! (the skip list, the stop / resume list, a published log version), with a `from_block`
//! neither engine can have rendered yet:
//!
//! - **The block.** `from_block` = the furthest playhead of the station's outputs + the
//!   look-ahead + [`COMMAND_MARGIN_BLOCKS`] (a reload: + [`crate::logs::PUBLISH_MARGIN_BLOCKS`],
//!   as for a log dropped in the folder). A stop or resume changes blocks from `from_block`
//!   minus its 50 ms fade (5 blocks), still 5 blocks past anything rendered. With no output
//!   playing, every command is refused ([`CommandError::NothingPlaying`]).
//! - **Too late.** After the record is appended and synced the playhead is read again. If the
//!   first block the record changes is less than that playhead + the look-ahead + 2 (the
//!   supervisor was held up between the two), an engine may already have rendered a block it
//!   changes: both engines are restarted, A first, then B once A is rendering again, each kill
//!   marked deliberate ([`OnAir::restart_engines`]). The command still answers at once.
//! - **What a skip skips.** The main item on air at `from_block`'s first frame: of the placed
//!   items still sounding there, the one that started last ([`item_on_air`]). Before an item's
//!   segue point that is the item itself; from its segue point on the next item has started,
//!   and the skip is for that one (the old item is already ending under it).
//! - **Play now** of an item of the stretch on air that has not started by `from_block`: one
//!   skip, all at the same `from_block`, for every placed item of that stretch that would
//!   sound between `from_block` and the chosen item's start (the one on air included). The
//!   timeline then starts the chosen item at `from_block`.
//!
//! Every command received, done or refused, is one line in `state/audit.jsonl`
//! ([`write_audit`]).

use crate::alarms::rotate_before_append;
use crate::settings::StationSettings;
use crate::{Station, logs};
use aired_render::{
    FRAMES_PER_BLOCK, Hold, HoldRecord, Placed, Planner, Settings as RenderSettings, Skip, Stretch, append_hold, append_skip,
    read_holds, stopped_at,
};
use serde_json::{Value, json};
use std::fmt;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use time::format_description::well_known::Rfc3339;
use time::macros::format_description;
use time::{Date, OffsetDateTime};

/// Blocks past the playhead plus the look-ahead from which a command takes effect (100 ms).
pub const COMMAND_MARGIN_BLOCKS: u64 = 10;
/// The fade before a stop or a resume, in blocks (50 ms: the renderer's `hard_fade_ms`).
pub const HOLD_FADE_BLOCKS: u64 = 5;
/// A record whose first changed block is less than this past the playhead plus the look-ahead
/// may meet a block an engine has rendered.
pub const LATE_MARGIN_BLOCKS: u64 = 2;
/// The audit file, in `<station-dir>/state`.
pub const AUDIT_FILE: &str = "audit.jsonl";
/// The audit file is moved to `.1` once it reaches this.
pub const AUDIT_MAX_BYTES: u64 = 10 * 1024 * 1024;
/// `who` and `reason` are at most this many characters.
pub const TEXT_MAX_CHARS: usize = 200;
/// An item id as a command names it: a log item's id, or a fill item's (`<id>+fillN`).
pub const ITEM_ID_MAX: usize = 96;

/// What a command does.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// Skip the item on air.
    Skip,
    /// Silence, with the log moving on underneath.
    Stop,
    /// Back to the log, wherever it is by then.
    Resume,
    /// Skip everything before this item of the stretch on air.
    PlayNow { item_id: String, log_date: Date },
    /// Publish `logs/<date>.json` now.
    ReloadLog { date: Date },
}

impl Command {
    /// `skip`, `stop`, `resume`, `play_now` or `reload_log`, as the API spells it.
    pub fn name(&self) -> &'static str {
        match self {
            Command::Skip => "skip",
            Command::Stop => "stop",
            Command::Resume => "resume",
            Command::PlayNow { .. } => "play_now",
            Command::ReloadLog { .. } => "reload_log",
        }
    }

    /// Its arguments, for the audit.
    pub fn args(&self) -> Value {
        match self {
            Command::PlayNow { item_id, log_date } => json!({"item_id": cap(item_id, ITEM_ID_MAX), "log_date": date_text(*log_date)}),
            Command::ReloadLog { date } => json!({"date": date_text(*date)}),
            _ => json!({}),
        }
    }
}

/// One command as received.
#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub command: Command,
    /// Who sent it (free text from the client; 1 to 200 characters, no control characters).
    pub who: String,
    /// Where it came from: `page` or `api`.
    pub source: String,
    /// Why (required; 1 to 200 characters, no control characters).
    pub reason: String,
}

/// A command carried out.
#[derive(Debug, Clone, PartialEq)]
pub struct Done {
    /// The first block it changes (a stop: the block silence is full from).
    pub from_block: u64,
    /// When that block is heard.
    pub heard_at: OffsetDateTime,
    /// What was done, in plain words.
    pub detail: String,
}

/// Why a command was not carried out. The text ([`fmt::Display`]) is plain English.
#[derive(Debug, Clone, PartialEq)]
pub enum CommandError {
    /// No output of the station is playing.
    NothingPlaying,
    /// The item named (or the item on air, for a skip) is not one the command can act on; says
    /// why.
    UnknownItem(String),
    AlreadyStopped,
    NotStopped,
    /// `logs/<date>.json` is not there.
    NoSuchLog,
    /// The log file cannot be played; says why.
    InvalidLog(String),
    /// A file could not be written or read; says which.
    Io(String),
    /// The request itself is not acceptable (a missing reason, a control character); says why.
    BadRequest(String),
    /// The supervisor's main loop did not answer in time (the API only).
    NoAnswer,
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CommandError::NothingPlaying => write!(f, "nothing is playing: no sound output of this station is running"),
            CommandError::UnknownItem(why) | CommandError::Io(why) | CommandError::BadRequest(why) => write!(f, "{why}"),
            CommandError::AlreadyStopped => write!(f, "the station is already stopped"),
            CommandError::NotStopped => write!(f, "the station is not stopped"),
            CommandError::NoSuchLog => write!(f, "there is no such log file in the log folder"),
            CommandError::InvalidLog(why) => write!(f, "the log was not loaded: {why}"),
            CommandError::NoAnswer => write!(
                f,
                "the supervisor did not answer within 2 seconds; the command may still be carried out (look at the audit)"
            ),
        }
    }
}

impl std::error::Error for CommandError {}

/// What a command needs of a station: its settings, where its outputs are playing, and the
/// staggered engine restart. [`Station`] is the real one; tests use their own.
pub trait OnAir {
    fn station_settings(&self) -> &StationSettings;
    /// The furthest playhead of the station's outputs that are playing; None when none is.
    fn playhead(&mut self) -> Option<u64>;
    /// Restarts engine A, then engine B once A is rendering again; never waits.
    fn restart_engines(&mut self);
}

impl OnAir for Station {
    fn station_settings(&self) -> &StationSettings {
        self.settings()
    }

    fn playhead(&mut self) -> Option<u64> {
        Station::playhead(self)
    }

    fn restart_engines(&mut self) {
        Station::restart_engines(self);
    }
}

/// Carries out `req` for `station` (see the module docs) and writes its audit line, done or
/// refused. Answers at once: an engine restart it starts goes on in the station's tick.
pub fn run<S: OnAir + ?Sized>(station: &mut S, req: &Request) -> Result<Done, CommandError> {
    let result = carry_out(station, req);
    let s = station.station_settings();
    let outcome = result.as_ref().map_err(ToString::to_string);
    // A command done but not audited (a full disk) is still done: the audit is a record, not
    // a gate, and the command cannot be taken back.
    let _ = write_audit(&s.dir.join("state"), &s.id, req.command.name(), req.command.args(), &req.who, &req.source, &req.reason, outcome);
    result
}

/// Whether `req` is acceptable as written: `who` and `reason` 1 to 200 characters without
/// control characters, `source` `page` or `api`, a play-now item id of the right characters.
pub fn check_request(req: &Request) -> Result<(), CommandError> {
    check_text("who", &req.who)?;
    check_text("reason", &req.reason)?;
    if !matches!(req.source.as_str(), "page" | "api") {
        return Err(CommandError::BadRequest(format!("source must be page or api, not {:?}", cap(&req.source, 20))));
    }
    if let Command::PlayNow { item_id, .. } = &req.command {
        if !valid_item_id(item_id) {
            return Err(CommandError::BadRequest(
                "item_id must be 1 to 96 letters, digits, '_', '-' or '+'".to_owned(),
            ));
        }
    }
    Ok(())
}

fn carry_out<S: OnAir + ?Sized>(station: &mut S, req: &Request) -> Result<Done, CommandError> {
    check_request(req)?;
    let settings = station.station_settings().clone();
    let state = settings.dir.join("state");
    let lookahead = settings.lookahead_blocks;
    let playhead = station.playhead().ok_or(CommandError::NothingPlaying)?;
    let from = playhead.saturating_add(lookahead).saturating_add(COMMAND_MARGIN_BLOCKS);
    // (the first block the record changes, what was done)
    let (from_block, changes_from, detail) = match &req.command {
        Command::Skip => {
            let mut planner = planner(&settings)?;
            let stretch = stretch_at(&mut planner, from)?;
            let item = stretch.as_ref().and_then(|s| item_on_air(s, from * FRAMES_PER_BLOCK)).cloned().ok_or_else(|| {
                CommandError::UnknownItem("nothing is on air to skip at that moment (no log item is playing)".to_owned())
            })?;
            append(&state, &[skip(&item, from)])?;
            (from, from, format!("skipped {}", describe(&item, stretch.as_ref())))
        }
        Command::PlayNow { item_id, log_date } => {
            let mut planner = planner(&settings)?;
            let stretch = stretch_at(&mut planner, from)?.ok_or_else(|| {
                CommandError::UnknownItem("nothing is on air, so there is nothing to play an item instead of".to_owned())
            })?;
            let skipped = play_now_skips(&stretch, item_id, *log_date, from)?;
            let skips: Vec<Skip> = skipped.iter().map(|p| skip(p, from)).collect();
            append(&state, &skips)?;
            let what = describe_id(item_id, *log_date, &stretch);
            (from, from, format!("{what} plays now ({} item(s) skipped)", skips.len()))
        }
        Command::Stop | Command::Resume => {
            let stop = req.command == Command::Stop;
            let holds = read_holds(&state).map_err(|e| CommandError::Io(format!("the stop list cannot be read: {e}")))?;
            match (stop, stopped_at(&holds, from)) {
                (true, true) => return Err(CommandError::AlreadyStopped),
                (false, false) => return Err(CommandError::NotStopped),
                _ => {}
            }
            let kind = if stop { Hold::Stop } else { Hold::Resume };
            append_hold(&state, &HoldRecord { kind, from_block: from })
                .map_err(|e| CommandError::Io(format!("the stop list cannot be written: {e}")))?;
            sync(&state.join(aired_render::COMMANDS_FILE))?;
            let detail = if stop { "stopped (silence; the log moves on underneath)" } else { "back to the log" };
            (from, from.saturating_sub(HOLD_FADE_BLOCKS), detail.to_owned())
        }
        Command::ReloadLog { date } => {
            let file = settings.dir.join(logs::LOGS_DIR).join(format!("{}.json", date_text(*date)));
            if !file.is_file() {
                return Err(CommandError::NoSuchLog);
            }
            let from = logs::from_block(playhead, lookahead);
            let (published, new) =
                logs::publish_file(&state, &settings.id, &file, from).map_err(CommandError::InvalidLog)?;
            let detail = if new {
                format!("the {} log was loaded as version {}", date_text(*date), published.version)
            } else {
                format!("the {} log is the same as version {}, already loaded; nothing changed", date_text(*date), published.version)
            };
            (published.from_block, published.from_block, detail)
        }
    };
    let mut detail = detail;
    let now = station.playhead().unwrap_or(playhead);
    if changes_from < now.saturating_add(lookahead).saturating_add(LATE_MARGIN_BLOCKS) {
        station.restart_engines();
        detail.push_str("; the supervisor was held up, so both engines are being restarted one after the other to make sure both play it");
    }
    Ok(Done { from_block, heard_at: block_time(from_block), detail })
}

/// The main item on air at program frame `frame` of `stretch`: of the placed items sounding
/// there (started at or before it, not yet ended), the one that started last. Before an
/// item's segue point that is the item itself; from its segue point on, the next item (which
/// has started under it).
pub fn item_on_air(stretch: &Stretch, frame: u64) -> Option<&Placed> {
    if frame < stretch.from_frame || frame >= stretch.to_frame {
        return None;
    }
    stretch
        .timeline
        .placed
        .iter()
        .filter(|p| p.start_frame <= frame && frame < p.end_frame())
        .max_by_key(|p| p.start_frame)
}

/// The placed items a play-now of `item_id` (of the log of `log_date`) at block `from` skips:
/// every one of `stretch` that would sound between `from` and the chosen item's start. The
/// chosen item must be placed in `stretch` and not yet started at `from`.
pub fn play_now_skips<'a>(stretch: &'a Stretch, item_id: &str, log_date: Date, from: u64) -> Result<Vec<&'a Placed>, CommandError> {
    let frame = from * FRAMES_PER_BLOCK;
    let placed = &stretch.timeline.placed;
    let chosen = placed.iter().find(|p| p.item_id == item_id && p.log_date == log_date).ok_or_else(|| {
        CommandError::UnknownItem(format!(
            "item {item_id} of the {} log is not in the part of the log on air now (up to its next timed event)",
            date_text(log_date)
        ))
    })?;
    if chosen.start_frame <= frame {
        return Err(CommandError::UnknownItem(format!("item {item_id} has already started")));
    }
    if chosen.start_frame >= stretch.to_frame {
        return Err(CommandError::UnknownItem(format!("item {item_id} is not in the part of the log on air now")));
    }
    Ok(placed
        .iter()
        .filter(|p| !std::ptr::eq(*p, chosen) && p.start_frame < chosen.start_frame && p.end_frame() > frame)
        .collect())
}

/// Whether `id` is an item id a command may name: `^[A-Za-z0-9_+-]{1,96}$`.
pub fn valid_item_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= ITEM_ID_MAX && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'+')
}

/// `who` and `reason`: 1 to 200 characters, no control characters.
fn check_text(field: &str, text: &str) -> Result<(), CommandError> {
    let n = text.chars().count();
    if n == 0 || text.trim().is_empty() {
        return Err(CommandError::BadRequest(format!("{field} is required (1 to {TEXT_MAX_CHARS} characters)")));
    }
    if n > TEXT_MAX_CHARS {
        return Err(CommandError::BadRequest(format!("{field} is longer than {TEXT_MAX_CHARS} characters")));
    }
    if text.chars().any(char::is_control) {
        return Err(CommandError::BadRequest(format!("{field} must not contain control characters (such as a line break)")));
    }
    Ok(())
}

fn planner(settings: &StationSettings) -> Result<Planner, CommandError> {
    let render = RenderSettings { target_lufs: settings.target_lufs, ..RenderSettings::default() };
    Planner::open(&settings.dir, render).map_err(|e| CommandError::Io(format!("the log cannot be read: {e}")))
}

fn stretch_at(planner: &mut Planner, block: u64) -> Result<Option<Stretch>, CommandError> {
    planner.stretch_holding(block * FRAMES_PER_BLOCK).map_err(|e| CommandError::Io(format!("the library index cannot be read: {e}")))
}

fn skip(p: &Placed, from_block: u64) -> Skip {
    Skip { log_date: p.log_date, item_id: p.item_id.clone(), from_block }
}

/// Appends `skips` and syncs the skip list.
fn append(state: &Path, skips: &[Skip]) -> Result<(), CommandError> {
    for s in skips {
        append_skip(state, s).map_err(|e| CommandError::Io(format!("the skip list cannot be written: {e}")))?;
    }
    sync(&state.join(aired_render::SKIPS_FILE))
}

/// Flushes `path` to the disk (opened for writing: Windows needs write access to flush).
fn sync(path: &Path) -> Result<(), CommandError> {
    OpenOptions::new()
        .append(true)
        .open(path)
        .and_then(|f| f.sync_data())
        .map_err(|e| CommandError::Io(format!("{} cannot be saved to the disk: {e}", path.display())))
}

/// "item i004 (Title by Artist)".
fn describe(p: &Placed, stretch: Option<&Stretch>) -> String {
    match stretch {
        Some(s) => describe_id(&p.item_id, p.log_date, s),
        None => format!("item {}", p.item_id),
    }
}

fn describe_id(item_id: &str, log_date: Date, stretch: &Stretch) -> String {
    let base = item_id.split('+').next().unwrap_or(item_id);
    let item = stretch.logs.iter().filter(|l| l.date == log_date).flat_map(|l| l.items.iter()).find(|i| i.id == base);
    match item.and_then(|i| i.title.as_deref()) {
        Some(title) => format!("item {item_id} ({title})"),
        None => format!("item {item_id}"),
    }
}

/// When block `block` is heard (its start, UTC).
pub fn block_time(block: u64) -> OffsetDateTime {
    let ns = i128::from(block) * 10_000_000;
    OffsetDateTime::from_unix_timestamp_nanos(ns).unwrap_or(OffsetDateTime::UNIX_EPOCH)
}

/// `YYYY-MM-DD`.
pub fn date_text(d: Date) -> String {
    d.format(format_description!("[year]-[month]-[day]")).unwrap_or_default()
}

/// A date given as exactly `YYYY-MM-DD`.
pub fn parse_date(text: &str) -> Option<Date> {
    let b = text.as_bytes();
    let shaped = b.len() == 10 && b[4] == b'-' && b[7] == b'-' && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit());
    if !shaped {
        return None;
    }
    Date::parse(text, format_description!("[year]-[month]-[day]")).ok()
}

/// At most `max` characters of `text`.
fn cap(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// One process-wide lock for audit appends (the API's threads and the main loop both write).
static AUDIT_LOCK: Mutex<()> = Mutex::new(());

/// `<state_dir>/audit.jsonl`.
pub fn audit_path(state_dir: &Path) -> PathBuf {
    state_dir.join(AUDIT_FILE)
}

/// Appends one audit line to `<state_dir>/audit.jsonl` with a single write and a sync (the
/// file moved to `.1` first when it would pass 10 MB):
///
/// ```text
/// {"time":"2026-12-11T10:00:00.123Z","station":"wxyz-fm","who":"Sam","source":"api","command":"skip","args":{},"reason":"wrong song","result":"done","from_block":178…,"detail":"skipped item i004"}
/// {"time":…,"command":"stop",…,"result":"refused","error":"the station is already stopped"}
/// ```
///
/// `who` and `reason` are cut to 200 characters; serde escapes whatever they hold. `command`
/// is null for a request whose body was not a command at all. The token is never written.
#[allow(clippy::too_many_arguments)]
pub fn write_audit(
    state_dir: &Path,
    station: &str,
    command: impl Into<Option<&'static str>>,
    args: Value,
    who: &str,
    source: &str,
    reason: &str,
    result: Result<&Done, String>,
) -> Result<(), String> {
    let mut line = json!({
        "time": OffsetDateTime::now_utc().format(&Rfc3339).unwrap_or_default(),
        "station": station,
        "who": cap(who, TEXT_MAX_CHARS),
        "source": cap(source, 20),
        "command": command.into(),
        "args": args,
        "reason": cap(reason, TEXT_MAX_CHARS),
    });
    match result {
        Ok(done) => {
            line["result"] = json!("done");
            line["from_block"] = json!(done.from_block);
            line["detail"] = json!(done.detail);
        }
        Err(error) => {
            line["result"] = json!("refused");
            line["error"] = json!(error);
        }
    }
    let mut bytes = line.to_string().into_bytes();
    bytes.push(b'\n');
    let path = audit_path(state_dir);
    let _guard = AUDIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    rotate_before_append(&path, bytes.len() as u64, AUDIT_MAX_BYTES);
    let mut f = OpenOptions::new().create(true).append(true).open(&path).map_err(|e| e.to_string())?;
    let n = f.write(&bytes).map_err(|e| e.to_string())?;
    if n != bytes.len() {
        return Err("the audit line was written only in part".to_owned());
    }
    f.sync_data().map_err(|e| e.to_string())
}
