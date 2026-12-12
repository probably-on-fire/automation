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
//!   minus its 50 ms fade (5 blocks), still 5 blocks past anything rendered. It never goes
//!   back before the `from_block` of the station's previous skip, stop, resume or play-now
//!   while that is within 2 s ([`CLOCK_STEP_BLOCKS`]); further than that, the clock moved
//!   back, and the command takes effect from now (its detail says so, the station raises
//!   `clock-moved-back`). A reload does not hold later commands back: a published version, a
//!   skip and a stop are separate lists, each a pure function of the block, so a Stop sent
//!   right after a reload is heard as quickly as any other. The playhead is read again after
//!   planning (planned again if it moved on, up to three times), so planning time does not eat
//!   into the margin (a fourth plan's time would; the "too late" check below is the backstop).
//!   With no output playing, every command but a reload is refused
//!   ([`CommandError::NothingPlaying`]); a reload then counts from the wall clock's block, as
//!   the log folder does.
//! - **Too late.** Right after the record is appended (the engines can read it from that
//!   moment; the sync to disk that follows only makes it durable, and its time is not
//!   counted) the playhead is read again. If the first block the record changes is less than
//!   that playhead + the look-ahead + 2 (the supervisor was held up before the append), an
//!   engine may already have rendered a block it
//!   changes: both engines are restarted, one at a time and only while the other renders,
//!   each kill marked deliberate ([`OnAir::restart_engines`], [`crate::restart`]). The
//!   command still answers at once.
//! - **What a skip skips.** The main item on air at `from_block`'s first frame: of the placed
//!   items still sounding there, the one that started last ([`item_on_air`]). Before an item's
//!   segue point that is the item itself; from its segue point on the next item has started,
//!   and the skip is for that one (the old item is already ending under it). A skip may name
//!   the item it means ([`Command::SkipItem`]: the one the operator saw when pressing the
//!   button); when another item is on air by `from_block`, nothing is skipped
//!   ([`CommandError::NotOnAir`]).
//! - **Play now** of an item of the stretch on air that has not started by `from_block`: one
//!   skip, all at the same `from_block`, for every placed item of that stretch that would
//!   sound between `from_block` and the chosen item's start (the one on air included). The
//!   timeline then starts the chosen item at `from_block`.
//!
//! Every command received, done or refused, is one line in `state/audit.jsonl`
//! ([`write_audit`]).
//!
//! **From the API.** A command reaches the main loop as a [`CommandMsg`]; the main loop takes
//! it ([`handle`]) or the API gives it up after 2 s ([`send_and_wait`]), one atomic swap
//! deciding which, so "no answer" always means "not carried out". A request id seen in the
//! last 10 minutes is answered with its first result ([`RecentIds`]); a supervisor that starts
//! reads the ids of the commands done in the last 10 minutes back from the audit
//! ([`RecentIds::from_audit`]), so a retry after a restart is not carried out twice either.

use crate::access::Principal;
use crate::alarms::rotate_before_append;
use crate::settings::StationSettings;
use crate::{Station, logs};
use aired_render::{
    FRAMES_PER_BLOCK, Hold, HoldRecord, Placed, Planner, Settings as RenderSettings, Skip, Stretch, append_hold, append_skip,
    read_holds, stopped_at,
};
use serde_json::{Value, json};
use std::fmt;
use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use time::format_description::well_known::Rfc3339;
use time::macros::format_description;
use time::{Date, OffsetDateTime};

/// A station's previous `from_block` holds a new command back only while it is at most this
/// far (2 s) past the block computed now; further means the clock moved back.
pub const CLOCK_STEP_BLOCKS: u64 = 200;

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
    /// Skip this item, if it is the item on air when the skip takes effect (else nothing).
    SkipItem { item_id: String, log_date: Date },
    /// Silence, with the log moving on underneath.
    Stop,
    /// Back to the log, wherever it is by then.
    Resume,
    /// Skip everything before this item of the stretch on air.
    PlayNow { item_id: String, log_date: Date },
    /// Publish `logs/<date>.json` now; None: the log of the station's current date
    /// ([`current_log_date`]).
    ReloadLog { date: Option<Date> },
}

impl Command {
    /// `skip`, `stop`, `resume`, `play_now` or `reload_log`, as the API spells it.
    pub fn name(&self) -> &'static str {
        match self {
            Command::Skip | Command::SkipItem { .. } => "skip",
            Command::Stop => "stop",
            Command::Resume => "resume",
            Command::PlayNow { .. } => "play_now",
            Command::ReloadLog { .. } => "reload_log",
        }
    }

    /// Its arguments, for the audit.
    pub fn args(&self) -> Value {
        match self {
            Command::PlayNow { item_id, log_date } | Command::SkipItem { item_id, log_date } => {
                json!({"item_id": cap(item_id, ITEM_ID_MAX), "log_date": date_text(*log_date)})
            }
            Command::ReloadLog { date } => json!({"date": date.map(date_text)}),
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
    /// Where it came from: one of [`SOURCES`] (`page`, `api`, `cli`, `mcp`).
    pub source: String,
    /// Why (required; 1 to 200 characters, no control characters).
    pub reason: String,
    /// The client's own id for this request (optional; 1 to 64 letters, digits, `_`, `-`,
    /// `+`). The same id again within 10 minutes is answered with the first result and not
    /// carried out again ([`RecentIds`]).
    pub request_id: Option<String>,
    /// Who the key says it is. **Rule:** only the API sets it, from the key the request carried
    /// (`api/auth.rs`), and a route set copies the `who` it was handed. No other code may write
    /// `Principal::Operator` into a request: that would let anything it builds act as the
    /// person. A test scans the sources for it (`access::tests::nothing_but_the_key_makes_an_operator`).
    pub principal: Principal,
    /// The person who pressed Allow for it (an assistant's request a person confirmed; track
    /// A). None otherwise.
    pub confirmed_by: Option<String>,
}

/// Where a request may say it came from; the API takes anything else as `api`.
pub const SOURCES: [&str; 4] = ["page", "api", "cli", "mcp"];

/// `source` as the API takes it: one of [`SOURCES`], anything else `api`.
pub fn source_of(given: Option<&str>) -> &'static str {
    given.and_then(|g| SOURCES.iter().find(|s| **s == g)).copied().unwrap_or("api")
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
    /// The answer to a request id seen before: the first result, not carried out again.
    pub duplicate: bool,
    /// A reload of a log identical to the one in use: nothing changed.
    pub unchanged: bool,
    /// A reload: the date of the log it loaded (the server chooses it when none is given).
    pub date: Option<Date>,
}

/// Why a command was not carried out. The text ([`fmt::Display`]) is plain English.
#[derive(Debug, Clone, PartialEq)]
pub enum CommandError {
    /// No output of the station is playing.
    NothingPlaying,
    /// The item named (or the item on air, for a skip) is not one the command can act on; says
    /// why.
    UnknownItem(String),
    /// A skip named an item that is not the one on air when it would take effect; says what
    /// is. Nothing was skipped.
    NotOnAir(String),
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
    /// The supervisor's main loop did not take the command within 2 seconds, and it never
    /// will: not carried out (the API only).
    NoAnswer,
    /// The assistant's key sent a command only a person may send (a stop): refused wherever it
    /// is checked, whatever route it came by ([`check_request`]). Its code is
    /// [`crate::access::NEVER_FOR_ASSISTANT`].
    NeverForAssistant,
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CommandError::NothingPlaying => write!(f, "nothing is playing: no sound output of this station is running"),
            CommandError::UnknownItem(why) | CommandError::NotOnAir(why) | CommandError::Io(why) | CommandError::BadRequest(why) => {
                write!(f, "{why}")
            }
            CommandError::AlreadyStopped => write!(f, "the station is already stopped"),
            CommandError::NotStopped => write!(f, "the station is not stopped"),
            CommandError::NoSuchLog => write!(f, "there is no such log file in the log folder"),
            CommandError::InvalidLog(why) => write!(f, "the log was not loaded: {why}"),
            CommandError::NeverForAssistant => f.write_str(crate::access::NEVER_FOR_ASSISTANT_WORDS),
            CommandError::NoAnswer => write!(
                f,
                "not carried out: the supervisor did not take the command within 2 seconds; it is safe to send it again"
            ),
        }
    }
}

impl std::error::Error for CommandError {}

/// What a command needs of a station: its settings, where its outputs are playing, and the
/// staggered engine restart. [`Station`] is the real one; tests use their own.
pub trait OnAir {
    fn station_settings(&self) -> &StationSettings;
    /// The latest `from_block` a command of this station took effect from (0: none yet).
    fn last_from_block(&mut self) -> &mut u64;
    /// The furthest playhead of the station's outputs that are playing; None when none is.
    fn playhead(&mut self) -> Option<u64>;
    /// Restarts engine A, then engine B once A is rendering again; never waits.
    fn restart_engines(&mut self);
    /// The station's clock moved back (a command's floor was dropped): for the
    /// `clock-moved-back` alarm.
    fn clock_moved_back(&mut self);
    /// A reload loaded the log for `date`; `fixed` is whether its first item has a fixed time
    /// (for the supervisor's `log_loaded` event line).
    fn log_start(&mut self, _date: Date, _fixed: bool) {}
    /// Where the station keeps a planner open between commands, so that a command does not
    /// pay for opening one (the library index, the lists, the chain of the last days): None
    /// when it keeps none (a planner is then opened for each command).
    fn planner_slot(&mut self) -> Option<&mut Option<Planner>> {
        None
    }
}

impl OnAir for Station {
    fn station_settings(&self) -> &StationSettings {
        self.settings()
    }

    fn playhead(&mut self) -> Option<u64> {
        Station::playhead(self)
    }

    fn last_from_block(&mut self) -> &mut u64 {
        Station::last_from_block(self)
    }

    fn restart_engines(&mut self) {
        Station::restart_engines(self);
    }

    fn clock_moved_back(&mut self) {
        Station::note_clock_moved_back(self);
    }

    fn log_start(&mut self, date: Date, fixed: bool) {
        Station::note_log_start(self, date, fixed);
    }

    fn planner_slot(&mut self) -> Option<&mut Option<Planner>> {
        Some(Station::command_planner(self))
    }
}

/// Carries out `req` for `station` (see the module docs) and writes its audit line, done or
/// refused. Answers at once: an engine restart it starts goes on in the station's tick.
pub fn run<S: OnAir + ?Sized>(station: &mut S, req: &Request) -> Result<Done, CommandError> {
    let result = carry_out(station, req);
    // A reload does not hold later commands back (see the module docs): its from_block is
    // 2 s further out than a command's, and a Stop sent right after it must not wait for it.
    if let (Ok(done), false) = (&result, matches!(req.command, Command::ReloadLog { .. })) {
        let floor = station.last_from_block();
        *floor = (*floor).max(done.from_block);
    }
    let outcome = match &result {
        Ok(done) => AuditResult::Done(done),
        Err(CommandError::NeverForAssistant) => {
            AuditResult::RefusedCode { code: crate::access::NEVER_FOR_ASSISTANT, error: CommandError::NeverForAssistant.to_string() }
        }
        Err(e) => AuditResult::Refused(e.to_string()),
    };
    // A command done but not audited (a full disk) is still done: the audit is a record, not
    // a gate, and the command cannot be taken back.
    audit_request(station.station_settings(), req, outcome);
    result
}

/// Writes `req`'s audit line for `station`.
fn audit_request(station: &StationSettings, req: &Request, result: AuditResult<'_>) {
    let _ = write_audit(
        &station.dir.join("state"),
        &AuditEntry {
            station: &station.id,
            command: Some(req.command.name()),
            args: req.command.args(),
            who: &req.who,
            source: &req.source,
            reason: &req.reason,
            request_id: req.request_id.as_deref(),
            principal: req.principal,
            confirmed_by: req.confirmed_by.as_deref(),
            result,
        },
    );
}

/// How long a request id is remembered.
pub const REQUEST_ID_KEPT: Duration = Duration::from_secs(600);
/// At most this many request ids are remembered per station (the oldest forgotten first).
pub const REQUEST_IDS_MAX: usize = 4096;
/// The longest request id.
pub const REQUEST_ID_MAX: usize = 64;

/// The request ids a station has carried out (done or refused) in the last 10 minutes, with
/// their results, kept apart per [`Principal`]: the same id from the assistant and from the
/// person are two different requests, so neither can learn or replay the other's result. Kept in memory by the supervisor's main loop; a supervisor that starts
/// reads those done back from the audit ([`RecentIds::from_audit`]).
#[derive(Debug, Default)]
pub struct RecentIds {
    /// (the principal's name as the audit spells it, the id, when, the result)
    ids: VecDeque<(String, String, Instant, Result<Done, CommandError>)>,
}

/// Audit lines read back when a supervisor starts.
const AUDIT_SEED_BYTES: u64 = 256 * 1024;

impl RecentIds {
    /// The ids of the commands the audit in `state_dir` shows done in the 10 minutes before
    /// `now_wall`, each with its result, as if this supervisor had carried them out: the same
    /// id sent again (a page's "Try again" after the supervisor was restarted) is answered,
    /// not carried out a second time. Reads the end of the audit only. Refused commands are
    /// not read back: refusing again is harmless.
    pub fn from_audit(state_dir: &Path, now_wall: OffsetDateTime, now: Instant) -> RecentIds {
        let mut ids = RecentIds::default();
        let Ok(mut f) = std::fs::File::open(audit_path(state_dir)) else { return ids };
        let len = f.metadata().map_or(0, |m| m.len());
        let mut bytes = Vec::new();
        if f.seek(SeekFrom::Start(len.saturating_sub(AUDIT_SEED_BYTES))).is_err() || f.read_to_end(&mut bytes).is_err() {
            return ids;
        }
        for v in bytes.split(|&b| b == b'\n').filter_map(|l| serde_json::from_slice::<Value>(l).ok()) {
            let (Some(id), Some("done"), Some(from_block)) = (v["request_id"].as_str(), v["result"].as_str(), v["from_block"].as_u64()) else {
                continue;
            };
            // Lines written before the principal was recorded were the person's.
            let whose = v["principal"].as_str().unwrap_or("operator").to_owned();
            let Some(at) = v["time"].as_str().and_then(|t| OffsetDateTime::parse(t, &Rfc3339).ok()) else { continue };
            let age = now_wall - at;
            if age.is_negative() || age >= REQUEST_ID_KEPT {
                continue;
            }
            let Some(seen) = now.checked_sub(age.unsigned_abs()) else { continue };
            let done = Done {
                from_block,
                heard_at: block_time(from_block),
                detail: v["detail"].as_str().unwrap_or("done").to_owned(),
                duplicate: false,
                unchanged: false,
                date: v["args"]["date"].as_str().and_then(parse_date),
            };
            ids.push(whose, id, seen, Ok(done));
        }
        ids
    }

    /// The first result for `id` from `principal`, if it was seen in the last 10 minutes.
    pub fn get(&mut self, principal: Principal, id: &str, now: Instant) -> Option<Result<Done, CommandError>> {
        self.ids.retain(|(_, _, at, _)| now.saturating_duration_since(*at) < REQUEST_ID_KEPT);
        self.ids.iter().find(|(p, i, _, _)| p == principal.name() && i == id).map(|(_, _, _, r)| r.clone())
    }

    /// Records the result for `id` from `principal`.
    pub fn insert(&mut self, principal: Principal, id: &str, now: Instant, result: Result<Done, CommandError>) {
        self.push(principal.name().to_owned(), id, now, result);
    }

    fn push(&mut self, whose: String, id: &str, now: Instant, result: Result<Done, CommandError>) {
        if self.ids.len() >= REQUEST_IDS_MAX {
            self.ids.pop_front();
        }
        self.ids.push_back((whose, id.to_owned(), now, result));
    }
}

/// A command waiting for the main loop: taken ([`CLAIMED`]) by the main loop, or given up
/// ([`ABANDONED`]) by the API after 2 s, whichever comes first (one compare-and-swap each).
pub const PENDING: u8 = 0;
pub const CLAIMED: u8 = 1;
pub const ABANDONED: u8 = 2;

/// A command sent by the API to the supervisor's main loop.
pub struct CommandMsg {
    /// The station (its index in the settings).
    pub station: usize,
    pub request: Request,
    /// [`PENDING`], [`CLAIMED`] or [`ABANDONED`].
    pub state: Arc<AtomicU8>,
    pub reply: Sender<Result<Done, CommandError>>,
}

/// The API's side: sends `req` for station `station` and waits for the answer. When the main
/// loop has not taken it within `wait`, it is given up (it will never be carried out) and
/// [`CommandError::NoAnswer`] is answered; once taken, the answer is always waited for.
pub fn send_and_wait(tx: &Sender<CommandMsg>, station: usize, req: Request, wait: Duration) -> Result<Done, CommandError> {
    let state = Arc::new(AtomicU8::new(PENDING));
    let (reply, rx) = channel();
    tx.send(CommandMsg { station, request: req, state: state.clone(), reply }).map_err(|_| CommandError::NoAnswer)?;
    // Its answer was dropped without being sent. Never taken: not carried out (the supervisor
    // is stopping). Taken: the supervisor failed part-way, and nobody knows how far it got.
    let dropped = |state: &AtomicU8| {
        if state.load(Ordering::SeqCst) == CLAIMED { Err(failed_part_way()) } else { Err(CommandError::NoAnswer) }
    };
    match rx.recv_timeout(wait) {
        Ok(r) => r,
        Err(RecvTimeoutError::Timeout) => {
            if state.compare_exchange(PENDING, ABANDONED, Ordering::SeqCst, Ordering::SeqCst).is_ok() {
                return Err(CommandError::NoAnswer);
            }
            // Taken: it is being carried out now.
            rx.recv().unwrap_or_else(|_| dropped(&state))
        }
        Err(RecvTimeoutError::Disconnected) => dropped(&state),
    }
}

/// The answer for a command the supervisor took and then failed on (a panic while carrying it
/// out): unlike [`CommandError::NoAnswer`], it may have been done.
pub fn failed_part_way() -> CommandError {
    CommandError::Io(
        "the supervisor failed while carrying this out; it may or may not have been done: check the status before sending it again"
            .to_owned(),
    )
}

/// The main loop's side: takes `msg` and carries it out for `station` (or, given up by the API
/// already, only audits it as expired; or, a request id seen in the last 10 minutes, answers
/// the first result again, marked duplicate), then answers.
pub fn handle<S: OnAir + ?Sized>(station: &mut S, recent: &mut RecentIds, msg: CommandMsg) {
    let req = &msg.request;
    if msg.state.compare_exchange(PENDING, CLAIMED, Ordering::SeqCst, Ordering::SeqCst).is_err() {
        audit_request(station.station_settings(), req, AuditResult::Expired);
        return;
    }
    let now = Instant::now();
    // An earlier result is given only for a request that is acceptable as it is, from the same
    // principal: a refused one goes on to be refused (and audited) below.
    let first = match (&req.request_id, check_request(req)) {
        (Some(id), Ok(())) => recent.get(req.principal, id, now),
        _ => None,
    };
    if let Some(first) = first {
        let again = first.map(|d| Done { duplicate: true, ..d });
        let outcome = match &again {
            Ok(done) => AuditResult::Duplicate(done),
            Err(e) => AuditResult::Refused(format!("duplicate of an earlier request: {e}")),
        };
        audit_request(station.station_settings(), req, outcome);
        let _ = msg.reply.send(again);
        return;
    }
    let result = run(station, req);
    if let Some(id) = &req.request_id {
        recent.insert(req.principal, id, now, result.clone());
    }
    let _ = msg.reply.send(result);
}

/// Whether `req` is acceptable as written: `who` and `reason` 1 to 200 characters without
/// control characters, `source` one of [`SOURCES`], a play-now item id and a request id of the
/// right characters; and never a command only a person may send ([`crate::access::Level::Person`], a stop)
/// with the assistant's key ([`CommandError::NeverForAssistant`]). It runs in the API and again
/// in the main loop, so that rule holds whichever route a command came by.
pub fn check_request(req: &Request) -> Result<(), CommandError> {
    if req.principal == Principal::Assistant && crate::access::level_of(&req.command) == crate::access::Level::Person {
        return Err(CommandError::NeverForAssistant);
    }
    check_text("who", &req.who)?;
    check_text("reason", &req.reason)?;
    if !SOURCES.contains(&req.source.as_str()) {
        return Err(CommandError::BadRequest(format!("source must be page, api, cli or mcp, not {:?}", cap(&req.source, 20))));
    }
    if let Some(by) = &req.confirmed_by {
        check_text("confirmed_by", by)?;
    }
    if let Command::PlayNow { item_id, .. } | Command::SkipItem { item_id, .. } = &req.command {
        if !valid_item_id(item_id) {
            return Err(CommandError::BadRequest(
                "item_id must be 1 to 96 letters, digits, '_', '-' or '+'".to_owned(),
            ));
        }
    }
    if let Some(id) = &req.request_id {
        if !valid_request_id(id) {
            return Err(CommandError::BadRequest("request_id must be 1 to 64 letters, digits, '_', '-' or '+'".to_owned()));
        }
    }
    Ok(())
}

fn carry_out<S: OnAir + ?Sized>(station: &mut S, req: &Request) -> Result<Done, CommandError> {
    check_request(req)?;
    let settings = station.station_settings().clone();
    let state = settings.dir.join("state");
    let lookahead = settings.lookahead_blocks;
    let playhead = match (station.playhead(), &req.command) {
        (Some(p), _) => p,
        // A log can be loaded with nothing playing: from the wall clock's block, as the log
        // folder does.
        (None, Command::ReloadLog { .. }) => aired_ring::wall_ns() / 10_000_000,
        (None, _) => return Err(CommandError::NothingPlaying),
    };
    // Never before a block an earlier command of this station took effect from.
    // The block it would take effect from by the playhead alone.
    let computed = match req.command {
        Command::ReloadLog { .. } => logs::from_block(playhead, lookahead),
        _ => playhead.saturating_add(lookahead).saturating_add(COMMAND_MARGIN_BLOCKS),
    };
    let mut floor = *station.last_from_block();
    // A floor more than 2 s ahead of now means the clock moved back: it is dropped (else
    // every command would wait out the step), and the station is told once the command is
    // done (a command refused changes nothing).
    let clock_moved = floor > computed.saturating_add(CLOCK_STEP_BLOCKS);
    if clock_moved {
        floor = 0;
    }
    let at = |p: u64| p.saturating_add(lookahead).saturating_add(COMMAND_MARGIN_BLOCKS).max(floor);
    let mut from = at(playhead);
    let mut unchanged = false;
    let mut loaded_date = None;
    // The playhead right after the record was appended (before its sync): what the "too
    // late" check is made against.
    let mut after_append: Option<u64> = None;
    // (the first block the record changes, what was done)
    let (from_block, changes_from, detail) = match &req.command {
        Command::Skip | Command::SkipItem { .. } => {
            let expect = match &req.command {
                Command::SkipItem { item_id, log_date } => Some((item_id.as_str(), *log_date)),
                _ => None,
            };
            let mut planner = warm_planner(station, &settings)?;
            let planning = planned(station, &mut from, at, |from| {
                let stretch = stretch_at(&mut planner, from)?;
                let item = stretch.as_ref().and_then(|s| item_on_air(s, from * FRAMES_PER_BLOCK)).cloned();
                if let Some((id, date)) = expect {
                    if !item.as_ref().is_some_and(|p| p.item_id == id && p.log_date == date) {
                        let wanted = stretch.as_ref().map_or_else(|| format!("item {id}"), |s| describe_id(id, date, s));
                        let now = match &item {
                            Some(p) => format!("it is now {}", describe(p, stretch.as_ref())),
                            None => "nothing is on air now".to_owned(),
                        };
                        return Err(CommandError::NotOnAir(format!("{wanted} is no longer the item on air ({now}), so nothing was skipped")));
                    }
                }
                let item = item.ok_or_else(|| {
                    CommandError::UnknownItem("nothing is on air to skip at that moment (no log item is playing)".to_owned())
                })?;
                Ok((item, stretch))
            });
            keep_planner_unless_broken(station, planner, &planning);
            let (item, stretch) = planning?;
            append_skips(&state, &[skip(&item, from)])?;
            after_append = station.playhead();
            sync(&state.join(aired_render::SKIPS_FILE))?;
            (from, from, format!("skipped {}", describe(&item, stretch.as_ref())))
        }
        Command::PlayNow { item_id, log_date } => {
            let mut planner = warm_planner(station, &settings)?;
            let planning = planned(station, &mut from, at, |from| {
                let stretch = stretch_at(&mut planner, from)?.ok_or_else(|| {
                    CommandError::UnknownItem("nothing is on air, so there is nothing to play an item instead of".to_owned())
                })?;
                let skips: Vec<Skip> = play_now_skips(&stretch, item_id, *log_date, from)?.iter().map(|p| skip(p, from)).collect();
                Ok((skips, stretch))
            });
            keep_planner_unless_broken(station, planner, &planning);
            let (skips, stretch) = planning?;
            append_skips(&state, &skips)?;
            after_append = station.playhead();
            sync(&state.join(aired_render::SKIPS_FILE))?;
            let what = describe_id(item_id, *log_date, &stretch);
            (from, from, format!("{what} plays now ({} item(s) skipped)", skips.len()))
        }
        Command::Stop | Command::Resume => {
            let stop = req.command == Command::Stop;
            let holds = read_holds(&state).map_err(|e| CommandError::Io(format!("the stop list cannot be read: {e}")))?;
            from = from.max(station.playhead().map_or(0, at));
            match (stop, stopped_at(&holds, from)) {
                (true, true) => return Err(CommandError::AlreadyStopped),
                (false, false) => return Err(CommandError::NotStopped),
                _ => {}
            }
            let kind = if stop { Hold::Stop } else { Hold::Resume };
            append_hold(&state, &HoldRecord { kind, from_block: from })
                .map_err(|e| CommandError::Io(format!("the stop list cannot be written: {e}")))?;
            after_append = station.playhead();
            sync(&state.join(aired_render::COMMANDS_FILE))?;
            let detail = if stop { "stopped (silence; the log moves on underneath)" } else { "back to the log" };
            (from, from.saturating_sub(HOLD_FADE_BLOCKS), detail.to_owned())
        }
        Command::ReloadLog { date } => {
            let date = match date {
                Some(d) => *d,
                None => current_log_date(&state, OffsetDateTime::now_utc()).ok_or_else(|| {
                    CommandError::BadRequest(
                        "no log has been published for this station yet, so its date today is not known: give the date".to_owned(),
                    )
                })?,
            };
            let file = settings.dir.join(logs::LOGS_DIR).join(format!("{}.json", date_text(date)));
            if !file.is_file() {
                return Err(CommandError::NoSuchLog);
            }
            // The block is fixed once the file has been read and checked, from the playhead
            // then: reading a large file never eats into the margin.
            let loaded = logs::publish_file(&state, &settings.id, &file, || {
                logs::from_block(station.playhead().map_or(playhead, |p| p.max(playhead)), lookahead).max(floor)
            })
            .map_err(CommandError::InvalidLog)?;
            let (published, new) = (loaded.published, loaded.new);
            station.log_start(date, loaded.fixed_start);
            loaded_date = Some(date);
            if new {
                let detail = format!("the {} log was loaded as version {}", date_text(date), published.version);
                (published.from_block, published.from_block, detail)
            } else {
                // Nothing written, so nothing can be late: no engine restart. from_block is
                // the block that version has been in use from.
                let detail = format!(
                    "that log is already the one in use (the {} log, version {}); nothing changed",
                    date_text(date),
                    published.version
                );
                unchanged = true;
                (published.from_block, u64::MAX, detail)
            }
        }
    };
    let mut detail = detail;
    if clock_moved {
        *station.last_from_block() = 0;
        station.clock_moved_back();
        detail.push_str(
            "; the station's clock moved back, so this takes effect from now (a command sent just before the clock moved may take effect later than this one)",
        );
    }
    // A reload's list line is synced in the same call that appends it: its check is made now.
    let now = after_append.or_else(|| station.playhead()).unwrap_or(playhead);
    if changes_from < now.saturating_add(lookahead).saturating_add(LATE_MARGIN_BLOCKS) {
        station.restart_engines();
        detail.push_str("; the supervisor was held up, so both engines are being restarted one after the other to make sure both play it");
    }
    Ok(Done { from_block, heard_at: block_time(from_block), detail, duplicate: false, unchanged, date: loaded_date })
}

/// The station's planner for a command: the one it keeps open, brought up to date, or a new
/// one. Handed back with [`keep_planner_unless_broken`] after planning; when the planner
/// itself failed it is dropped, and the next command opens one afresh.
fn warm_planner<S: OnAir + ?Sized>(station: &mut S, settings: &StationSettings) -> Result<Planner, CommandError> {
    match station.planner_slot().and_then(Option::take) {
        Some(mut p) => {
            p.refresh();
            // Its events and new records are the engines' business, not a command's.
            let _ = p.take_events();
            let _ = p.take_new_records();
            Ok(p)
        }
        None => planner(settings),
    }
}

/// Hands the planner back to the station unless the planning failed on the planner itself
/// (it could not read the index or the log: [`CommandError::Io`]). A command refused for what
/// is on air (nothing to skip, another item) leaves the planner as good as before.
fn keep_planner_unless_broken<S: OnAir + ?Sized, T>(station: &mut S, planner: Planner, planning: &Result<T, CommandError>) {
    if matches!(planning, Err(CommandError::Io(_))) {
        return;
    }
    if let Some(slot) = station.planner_slot() {
        *slot = Some(planner);
    }
}

/// The date of the station's log now, for a reload (or a record of what aired) that names
/// none: of the logs in force at `now` for the dates around it (yesterday, today and tomorrow
/// by UTC: the dates a log on air can have), the date of the one whose item started last at or
/// before `now` (the item on air, or the last one that started), so that just before local
/// midnight it is still the day on air even when the next day's first item is nearer; when
/// none has started yet, the date of the one whose item is scheduled nearest to `now`. With
/// none of those dates in force, the date at `now` in the UTC offset of the newest published
/// log's first item (the station's last-known offset). None when no log has ever been
/// published. Reads at most three log versions, however many the station has published.
pub fn current_log_date(state_dir: &Path, now: OffsetDateTime) -> Option<Date> {
    let list = aired_log::read_published(state_dir).ok()?;
    let ns = now.unix_timestamp_nanos();
    let block = u64::try_from(ns.div_euclid(10_000_000)).unwrap_or(0);
    // Only the dates a log on air now can have (an item lies within its log's date − 1 and
    // + 2 days; the planner reads the same three): never every log the station ever published.
    let today = now.date();
    let near: Vec<aired_log::Published> = list.iter().filter(|p| (p.date - today).whole_days().abs() <= 1).cloned().collect();
    let items: Vec<(i128, Date)> = aired_log::in_force(&near, block)
        .iter()
        .filter_map(|p| aired_log::load_version(state_dir, p).ok())
        .flat_map(|log| log.items.into_iter().map(move |i| (i.time.unix_timestamp_nanos(), log.date)))
        .collect();
    let started = items.iter().filter(|(t, _)| *t <= ns).max_by_key(|(t, _)| *t);
    let nearest = started
        .or_else(|| items.iter().min_by_key(|(t, _)| t.abs_diff(ns)))
        .map(|(_, date)| *date);
    if nearest.is_some() {
        return nearest;
    }
    let newest = list.iter().max_by_key(|p| (p.date, p.version))?;
    let offset = aired_log::load_version(state_dir, newest).ok()?.items.first().map(|i| i.time.offset())?;
    Some(now.to_offset(offset).date())
}

/// Plans a command at `from` with `plan`, then reads the playhead again: when planning took
/// long enough for `from` to move on, plans again at the new `from` (at most three times), so
/// that the time spent planning never eats into the margin.
fn planned<S: OnAir + ?Sized, T>(
    station: &mut S,
    from: &mut u64,
    at: impl Fn(u64) -> u64,
    mut plan: impl FnMut(u64) -> Result<T, CommandError>,
) -> Result<T, CommandError> {
    let mut result = plan(*from)?;
    for _ in 0..3 {
        let now = station.playhead().map_or(*from, &at);
        if now <= *from {
            break;
        }
        *from = now;
        result = plan(*from)?;
    }
    Ok(result)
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
    // (The stretch's own end, not `stretch.to_frame`: that is only how far this answer was
    // given for, and stops at a UTC midnight or where a version comes into force.)
    if chosen.start_frame >= stretch.timeline.to_frame {
        return Err(CommandError::UnknownItem(format!("item {item_id} is not in the part of the log on air now")));
    }
    Ok(placed
        .iter()
        .filter(|p| !std::ptr::eq(*p, chosen) && p.start_frame < chosen.start_frame && p.end_frame() > frame)
        .collect())
}

/// Whether `id` is a request id a client may give: `^[A-Za-z0-9_+-]{1,64}$`.
pub fn valid_request_id(id: &str) -> bool {
    id.len() <= REQUEST_ID_MAX && valid_item_id(id)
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

/// Appends `skips` to the skip list (the caller syncs it).
fn append_skips(state: &Path, skips: &[Skip]) -> Result<(), CommandError> {
    for s in skips {
        append_skip(state, s).map_err(|e| CommandError::Io(format!("the skip list cannot be written: {e}")))?;
    }
    Ok(())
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

/// How a command received ended, for the audit.
#[derive(Debug, Clone)]
pub enum AuditResult<'a> {
    Done(&'a Done),
    /// Refused; why (cut to 300 characters).
    Refused(String),
    /// Refused by the access gate, with its code ([`crate::access::gate`]).
    RefusedCode { code: &'static str, error: String },
    /// Given up by the API before the main loop took it: never carried out.
    Expired,
    /// A request id seen before: answered with the first result, not carried out again.
    Duplicate(&'a Done),
    /// An assistant's request, now waiting for a person to allow it (track A).
    Asked,
    /// A person did not allow it; `by` is who.
    Declined { by: &'a str },
    /// Nobody answered in time: not carried out.
    Unanswered,
    /// Given up before it was carried out; why.
    Withdrawn(String),
}

/// One audit line.
#[derive(Debug, Clone)]
pub struct AuditEntry<'a> {
    pub station: &'a str,
    /// None for a request whose body was not a command at all.
    pub command: Option<&'static str>,
    pub args: Value,
    pub who: &'a str,
    pub source: &'a str,
    pub reason: &'a str,
    pub request_id: Option<&'a str>,
    /// Who the key says it is.
    pub principal: Principal,
    /// The person who allowed it, for an assistant's request.
    pub confirmed_by: Option<&'a str>,
    pub result: AuditResult<'a>,
}

/// The longest error text in the audit (and in the API's answers).
pub const ERROR_MAX_CHARS: usize = 300;

/// Appends one audit line to `<state_dir>/audit.jsonl` with a single write and a sync (the
/// file moved to `.1` first when it would pass 10 MB):
///
/// ```text
/// {"time":"2026-12-11T10:00:00.123Z","station":"wxyz-fm","who":"Sam","source":"api","source_claimed":true,"command":"skip","args":{},"reason":"wrong song","request_id":null,"principal":"operator","confirmed_by":null,"result":"done","from_block":178…,"detail":"skipped item i004"}
/// {"time":…,"command":"stop",…,"result":"refused","error":"the station is already stopped"}
/// {"time":…,"principal":"assistant",…,"result":"refused","code":"never_for_assistant","error":"…"}
/// {"time":…,"result":"expired","error":"not carried out: …"}
/// {"time":…,"result":"duplicate","from_block":…,"detail":…}
/// {"time":…,"principal":"assistant",…,"result":"asked"}
/// {"time":…,"result":"declined","by":"Sam"}
/// {"time":…,"result":"unanswered"}
/// {"time":…,"result":"withdrawn","error":"…why…"}
/// ```
///
/// `who`, `reason`, `confirmed_by` and `by` are cut to 200 characters, the error to 300; serde escapes whatever
/// they hold. A last line left unfinished (a write cut short) is ended first, in the same
/// write, so it never runs into this one. The token is never written.
pub fn write_audit(state_dir: &Path, e: &AuditEntry<'_>) -> Result<(), String> {
    let mut line = json!({
        "time": OffsetDateTime::now_utc().format(&Rfc3339).unwrap_or_default(),
        "station": e.station,
        "who": cap(e.who, TEXT_MAX_CHARS),
        "source": cap(e.source, 20),
        // `source` is what the client said it is; only `principal` (from the key) is known.
        "source_claimed": true,
        "command": e.command,
        "args": e.args,
        "reason": cap(e.reason, TEXT_MAX_CHARS),
        "request_id": e.request_id.map(|id| cap(id, REQUEST_ID_MAX)),
        "principal": e.principal.name(),
        "confirmed_by": e.confirmed_by.map(|by| cap(by, TEXT_MAX_CHARS)),
    });
    match &e.result {
        AuditResult::Done(done) | AuditResult::Duplicate(done) => {
            line["result"] = json!(if matches!(e.result, AuditResult::Done(_)) { "done" } else { "duplicate" });
            line["from_block"] = json!(done.from_block);
            line["detail"] = json!(cap(&done.detail, ERROR_MAX_CHARS));
        }
        AuditResult::Refused(error) => {
            line["result"] = json!("refused");
            line["error"] = json!(cap(error, ERROR_MAX_CHARS));
        }
        AuditResult::RefusedCode { code, error } => {
            line["result"] = json!("refused");
            line["code"] = json!(code);
            line["error"] = json!(cap(error, ERROR_MAX_CHARS));
        }
        AuditResult::Expired => {
            line["result"] = json!("expired");
            line["error"] = json!("not carried out: the supervisor had not taken it within 2 seconds");
        }
        AuditResult::Asked => line["result"] = json!("asked"),
        AuditResult::Declined { by } => {
            line["result"] = json!("declined");
            line["by"] = json!(cap(by, TEXT_MAX_CHARS));
        }
        AuditResult::Unanswered => line["result"] = json!("unanswered"),
        AuditResult::Withdrawn(why) => {
            line["result"] = json!("withdrawn");
            line["error"] = json!(cap(why, ERROR_MAX_CHARS));
        }
    }
    let mut bytes = line.to_string().into_bytes();
    bytes.push(b'\n');
    let path = audit_path(state_dir);
    let _guard = AUDIT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    rotate_before_append(&path, bytes.len() as u64 + 1, AUDIT_MAX_BYTES);
    let mut f = OpenOptions::new().create(true).append(true).read(true).open(&path).map_err(|e| e.to_string())?;
    if ends_unfinished(&mut f).map_err(|e| e.to_string())? {
        bytes.insert(0, b'\n');
    }
    let n = f.write(&bytes).map_err(|e| e.to_string())?;
    if n != bytes.len() {
        return Err("the audit line was written only in part".to_owned());
    }
    f.sync_data().map_err(|e| e.to_string())
}

/// True when the file is not empty and its last byte is not a line end.
fn ends_unfinished(file: &mut std::fs::File) -> std::io::Result<bool> {
    if file.seek(SeekFrom::End(0))? == 0 {
        return Ok(false);
    }
    file.seek(SeekFrom::End(-1))?;
    let mut last = [0u8; 1];
    file.read_exact(&mut last)?;
    Ok(last[0] != b'\n')
}
