//! The status snapshot: what one station is playing and how its processes are, as the API
//! and the status page show it.
//!
//! Each station has a status producer ([`start_producer`], a thread of its own) that builds a
//! [`Status`] about four times a second ([`snapshot`]) and publishes it as an `Arc<Status>` in
//! a shared slot ([`StatusShared::latest`]). The API only takes the latest one: it never opens
//! a file or reads the library index for a status. The producer reads the outputs' control
//! files and the fallback ring through read-only mappings, the stop list when it changed, the
//! published logs and the library index through its own [`Planner`], the active alarms under
//! a short lock, and what the supervisor's tick shares about the processes
//! ([`StatusShared::procs`]); the free space on disk is the one the slow watch last measured.
//!
//! What is on air is read at the furthest playhead of the station's outputs (the wall clock's
//! block when none plays): `now` is the main item on air there (the rule a skip uses,
//! [`crate::commands::item_on_air`]), `next` the next three to start, `next_hard` the next
//! hard-timed item of the logs in force. Times are written with the offset of the log item
//! they belong to.

use crate::access::AccessShared;
use crate::alarms::{Alarm, Alarms};
use crate::commands::{date_text, item_on_air};
use crate::procs::{Kind, ProcState};
use crate::settings::StationSettings;
use crate::Station;
use aired_log::Log;
use aired_render::{FRAMES_PER_BLOCK, HoldRecord, Outcome, Placed, Planner, RecordKind, Settings as RenderSettings, read_holds, stopped_at};
use aired_ring::{ControlView, Role, RingView, ctl_path, ring_path};
use serde_json::{Value, json};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use time::format_description::well_known::Rfc3339;
use time::{Date, OffsetDateTime, UtcOffset};

/// How often a status is built.
pub const STATUS_EVERY: Duration = Duration::from_millis(250);
/// An output (or the fallback player) counts as running while its heartbeat is this fresh.
const FRESH_MS: u64 = 2_000;
/// An output counts as playing while its playhead moved this recently.
const PLAYING_WITHIN: Duration = Duration::from_secs(3);
/// How many items `next` holds.
const NEXT_ITEMS: usize = 3;
/// `log-runs-out` is raised when nothing is scheduled from a moment this near (30 min).
pub const RUNS_OUT_WITHIN_BLOCKS: u64 = 30 * 60 * 100;
/// How often the status thread looks for the end of the log.
const RUNS_OUT_EVERY: Duration = Duration::from_secs(10);
/// Levels below this are written as this.
const FLOOR_DBFS: f32 = -120.0;

/// One item, on air or coming.
#[derive(Debug, Clone, PartialEq)]
pub struct NowItem {
    pub item_id: String,
    pub log_date: Date,
    /// The log item's kind (`song`, `spot`, ...); `fill` for fill.
    pub kind: String,
    pub title: Option<String>,
    pub artist: Option<String>,
    /// When it starts (started), in the offset of its log item.
    pub started: OffsetDateTime,
    /// When it ends.
    pub ends: OffsetDateTime,
    /// Milliseconds since it started at the playhead (negative: not started yet).
    pub progress_ms: i64,
}

/// One sound output.
#[derive(Debug, Clone, PartialEq)]
pub struct OutputStatus {
    pub name: String,
    pub device: String,
    /// Running, and its heartbeat fresh.
    pub running: bool,
    /// Running, and its playhead moved in the last 3 s: it has a sound device open and audio
    /// goes to it. (An output can run without playing: no device, or the device lost.)
    pub playing: bool,
    /// What it took the last block from: `a`, `b`, `fallback`, `silence` (None before any).
    pub source: Option<&'static str>,
    /// The last block's peaks, dBFS (None when not known).
    pub peak_l: Option<f32>,
    pub peak_r: Option<f32>,
    /// Its playhead's distance from the computer's clock, and the correction applied.
    pub offset_ms: f64,
    pub ppm: f32,
}

/// One engine.
#[derive(Debug, Clone, PartialEq)]
pub struct EngineState {
    pub role: &'static str,
    pub running: bool,
    pub pid: Option<u32>,
    pub restarts: u32,
}

/// One station's status.
#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    pub station: String,
    pub time: OffsetDateTime,
    /// The block the status was read at (the furthest playhead; None when nothing plays).
    pub playhead_block: Option<u64>,
    pub stopped: bool,
    pub now: Option<NowItem>,
    /// The next three items to start.
    pub next: Vec<NowItem>,
    /// The next hard-timed item's time and the milliseconds until it.
    pub next_hard: Option<(OffsetDateTime, i64)>,
    pub outputs: Vec<OutputStatus>,
    pub engines: Vec<EngineState>,
    /// The fallback player runs and its heartbeat is fresh.
    pub fallback_ready: bool,
    pub alarms: Vec<Alarm>,
    /// As the slow watch last measured it (None before the first measure).
    pub disk_free_bytes: Option<u64>,
    /// The assistant may ask for on-air changes on this station (each allowed by a person).
    pub assistant_on_air: bool,
    /// The assistant's requests waiting for a person ([`AccessShared::waiting`]).
    pub waiting: Vec<Value>,
}

fn time_text(t: OffsetDateTime) -> String {
    t.format(&Rfc3339).unwrap_or_default()
}

/// An alarm as the API writes it.
/// `happened`, `doing` and `todo` are null for an alarm raised with one text.
pub fn alarm_json(a: &Alarm) -> Value {
    let part = |k: &str| a.parts.as_ref().map_or(Value::Null, |p| p.parts_json()[k].clone());
    json!({
        "key": a.key,
        "severity": a.severity.name(),
        "text": a.text,
        "happened": part("happened"),
        "doing": part("doing"),
        "todo": part("todo"),
        "raised": time_text(a.raised),
        "count": a.count,
    })
}

impl NowItem {
    fn to_json(&self) -> Value {
        json!({
            "item_id": self.item_id,
            "log_date": date_text(self.log_date),
            "kind": self.kind,
            "title": self.title,
            "artist": self.artist,
            "started": time_text(self.started),
            "ends": time_text(self.ends),
            "progress_ms": self.progress_ms,
        })
    }
}

impl Status {
    /// The status as the API sends it.
    pub fn to_json(&self) -> Value {
        json!({
            "station": self.station,
            "time": time_text(self.time),
            "playhead_block": self.playhead_block,
            "stopped": self.stopped,
            "now": self.now.as_ref().map(NowItem::to_json),
            "next": self.next.iter().map(NowItem::to_json).collect::<Vec<_>>(),
            "next_hard": self.next_hard.map(|(t, ms)| json!({"time": time_text(t), "in_ms": ms})),
            "outputs": self.outputs.iter().map(|o| json!({
                "name": o.name,
                "device": o.device,
                "running": o.running,
                "playing": o.playing,
                "source": o.source,
                "peak_l": o.peak_l,
                "peak_r": o.peak_r,
                "offset_ms": o.offset_ms,
                "ppm": o.ppm,
            })).collect::<Vec<_>>(),
            "engines": self.engines.iter().map(|e| json!({
                "role": e.role,
                "running": e.running,
                "pid": e.pid,
                "restarts": e.restarts,
            })).collect::<Vec<_>>(),
            "fallback_ready": self.fallback_ready,
            "alarms": self.alarms.iter().map(alarm_json).collect::<Vec<_>>(),
            "disk_free_bytes": self.disk_free_bytes,
            "assistant_on_air": self.assistant_on_air,
            "waiting": self.waiting,
        })
    }
}

/// One process as the supervisor's tick last saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcInfo {
    pub kind: Kind,
    pub pid: Option<u32>,
    /// Running: started and its heartbeat seen.
    pub running: bool,
    pub restarts: u32,
}

/// What a station's tick shares with its status producer, and the producer with the API.
#[derive(Default)]
pub struct StatusShared {
    /// Written by the supervisor's tick (with `try_lock`: a tick never waits for it).
    pub procs: Mutex<Vec<ProcInfo>>,
    /// The latest status, for the API.
    pub latest: Mutex<Option<Arc<Status>>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl StatusShared {
    /// The latest status (None before the first).
    pub fn latest(&self) -> Option<Arc<Status>> {
        lock(&self.latest).clone()
    }

    /// Called by the supervisor's tick: shares `station`'s processes if the lock is free (else
    /// the next tick does).
    pub fn share_procs(&self, station: &Station) {
        if let Ok(mut procs) = self.procs.try_lock() {
            let now: Vec<ProcInfo> = station
                .procs()
                .iter()
                .map(|p| ProcInfo { kind: p.kind().clone(), pid: p.pid(), running: p.state() == ProcState::Running, restarts: p.restarts() })
                .collect();
            if *procs != now {
                *procs = now;
            }
        }
    }
}

/// Everything a station's status producer reads.
pub struct StatusSource {
    station: StationSettings,
    state_dir: PathBuf,
    ctls: Vec<Option<PathBuf>>,
    views: Vec<Option<ControlView>>,
    /// Per output: its playhead at the last status, and when it was last seen to change.
    moved: Vec<(Option<u64>, Option<Instant>)>,
    fallback_path: Option<PathBuf>,
    fallback: Option<RingView>,
    planner: Option<Planner>,
    /// When the end of the log was last looked for.
    runs_out_checked: Option<Instant>,
    /// The newest log version handed in that is not on air yet: the block it takes over at,
    /// and the `log-edit-waits` alarm's text.
    edit_waits: Option<(u64, String)>,
    holds: Vec<HoldRecord>,
    holds_len: Option<u64>,
    shared: Arc<StatusShared>,
    alarms: Arc<Mutex<Alarms>>,
    disk_free: Arc<AtomicU64>,
    access: Option<Arc<AccessShared>>,
}

impl StatusSource {
    /// The producer's reading of `station` (runtime folder `runtime_dir`), with the alarms and
    /// the free-space measure of its watch.
    pub fn new(
        station: &StationSettings,
        runtime_dir: &Path,
        shared: Arc<StatusShared>,
        alarms: Arc<Mutex<Alarms>>,
        disk_free: Arc<AtomicU64>,
    ) -> StatusSource {
        let ctls: Vec<Option<PathBuf>> = station.outputs.iter().map(|o| ctl_path(runtime_dir, &station.id, &o.name).ok()).collect();
        StatusSource {
            state_dir: station.dir.join("state"),
            views: ctls.iter().map(|_| None).collect(),
            moved: ctls.iter().map(|_| (None, None)).collect(),
            ctls,
            fallback_path: ring_path(runtime_dir, &station.id, Role::Fallback).ok(),
            fallback: None,
            planner: None,
            runs_out_checked: None,
            edit_waits: None,
            holds: Vec::new(),
            holds_len: None,
            station: station.clone(),
            shared,
            alarms,
            disk_free,
            access: None,
        }
    }

    /// The station's access state, for `assistant_on_air` and `waiting` (without it: off,
    /// and nothing waits).
    pub fn with_access(mut self, access: Arc<AccessShared>) -> StatusSource {
        self.access = Some(access);
        self
    }

    /// (Re)opens the mappings that are missing or name a replaced file.
    fn open_views(&mut self) {
        for (v, path) in self.views.iter_mut().zip(&self.ctls) {
            let Some(path) = path else { continue };
            if !v.as_ref().is_some_and(|v| v.still_at(path)) {
                *v = ControlView::open(path);
            }
        }
        if let Some(path) = &self.fallback_path {
            if !self.fallback.as_ref().is_some_and(|r| r.still_at(path)) {
                self.fallback = RingView::open(path);
            }
        }
        let len = std::fs::metadata(self.state_dir.join(aired_render::COMMANDS_FILE)).ok().map(|m| m.len());
        if len != self.holds_len {
            if let Ok(h) = read_holds(&self.state_dir) {
                self.holds = h;
                self.holds_len = len;
            }
        }
    }
}

/// The heartbeat (wall ms) in engine `role`'s status record in `state_dir`, if the record can
/// be read: for tools that look at a station from outside (the proof run).
pub fn engine_heartbeat_ms(state_dir: &Path, role: &str) -> Option<u64> {
    aired_engine::read_status(state_dir, role).map(|s| s.heartbeat_ms)
}

/// Peak (absolute sample) as dBFS, floored at -120; None when not known (NaN).
fn dbfs(peak: f32) -> Option<f32> {
    if peak.is_nan() {
        None
    } else if peak > 0.0 {
        Some((20.0 * peak.log10()).max(FLOOR_DBFS))
    } else {
        Some(FLOOR_DBFS)
    }
}

fn source_name(b: u8) -> Option<&'static str> {
    match b {
        1 => Some("a"),
        2 => Some("b"),
        3 => Some("fallback"),
        4 => Some("silence"),
        _ => None,
    }
}

fn wall_ms() -> u64 {
    aired_ring::wall_ns() / 1_000_000
}

/// The instant of program frame `frame`, in `offset`.
fn frame_time(frame: u64, offset: UtcOffset) -> OffsetDateTime {
    let ns = i128::from(frame) * 1_000_000_000 / 48_000;
    OffsetDateTime::from_unix_timestamp_nanos(ns).unwrap_or(OffsetDateTime::UNIX_EPOCH).to_offset(offset)
}

/// One placed item as status shows it, at program frame `at`.
fn now_item(p: &Placed, logs: &[Arc<Log>], at: u64) -> NowItem {
    let base = p.item_id.split('+').next().unwrap_or(&p.item_id);
    let item = logs.iter().filter(|l| l.date == p.log_date).flat_map(|l| l.items.iter()).find(|i| i.id == base);
    let offset = item.map_or(UtcOffset::UTC, |i| i.time.offset());
    let fill = p.role == Outcome::Fill;
    let at = i128::from(at);
    NowItem {
        item_id: p.item_id.clone(),
        log_date: p.log_date,
        kind: if fill { "fill".to_owned() } else { item.map_or("unknown", |i| i.kind.name()).to_owned() },
        title: if fill { None } else { item.and_then(|i| i.title.clone()) },
        artist: if fill { None } else { item.and_then(|i| i.artist.clone()) },
        started: frame_time(p.start_frame, offset),
        ends: frame_time(p.end_frame(), offset),
        // 0 for an item not started yet.
        progress_ms: i64::try_from((at - i128::from(p.start_frame)).max(0) / 48).unwrap_or(0),
    }
}

/// Adds to `next` (up to three) the items of `stretch` that start after `frame`, in order.
fn add_coming(next: &mut Vec<NowItem>, stretch: &aired_render::Stretch, frame: u64) {
    let mut coming: Vec<&Placed> = stretch
        .timeline
        .placed
        .iter()
        .filter(|p| p.start_frame > frame && p.start_frame >= stretch.from_frame && p.start_frame < stretch.to_frame)
        .collect();
    coming.sort_by_key(|p| p.start_frame);
    for p in coming.into_iter().take(NEXT_ITEMS.saturating_sub(next.len())) {
        next.push(now_item(p, &stretch.logs, frame));
    }
}

/// The block from which nothing is scheduled any more, when something is scheduled at `block`
/// and that moment is less than `within_blocks` away: the log simply ends there (no later
/// item, no next day's log). None when the schedule goes on past that, when nothing is
/// scheduled at `block` itself (the `no-log` alarm's business), or when it cannot be planned.
pub fn runs_out_at(planner: &mut Planner, block: u64, within_blocks: u64) -> Option<u64> {
    let frame = block * FRAMES_PER_BLOCK;
    let until = frame + within_blocks * FRAMES_PER_BLOCK;
    let mut at = frame;
    // Piece by piece (pieces end at UTC midnights and where a version comes into force).
    for _ in 0..64 {
        match planner.stretch_holding(at) {
            Ok(Some(s)) => at = s.to_frame.max(at + 1),
            Ok(None) => return (at > frame).then_some(at.div_ceil(FRAMES_PER_BLOCK)),
            Err(_) => return None,
        }
        if at >= until {
            return None;
        }
    }
    None
}

/// Raises or clears `log-runs-out` (see [`runs_out_at`]).
fn runs_out_alarm(planner: &mut Planner, block: u64, alarms: &Mutex<Alarms>) {
    match runs_out_at(planner, block, RUNS_OUT_WITHIN_BLOCKS) {
        Some(end) => {
            let offset = planner.logs_at(block).iter().find_map(|l| l.items.first().map(|i| i.time.offset())).unwrap_or(UtcOffset::UTC);
            let t = frame_time(end * FRAMES_PER_BLOCK, offset);
            let text = format!(
                "The log runs out at {:02}:{:02}:{:02}: nothing is scheduled after that. Unless a log for the time after it is handed in, the station will go silent then (and to its fallback audio after the silence time).",
                t.hour(),
                t.minute(),
                t.second()
            );
            lock(alarms).hold("log-runs-out", crate::alarms::Severity::Warning, &text);
        }
        None => lock(alarms).clear("log-runs-out"),
    }
}

/// Whether the log version in force from `from_block` waits ([`Planner::edit_waits_until`]):
/// the block it takes over at, and the `log-edit-waits` alarm's text. None: it is on air
/// from its first block (or changes nothing before it takes over).
pub fn edit_waits(planner: &mut Planner, from_block: u64) -> Option<(u64, String)> {
    let until = planner.edit_waits_until(from_block).ok().flatten()?;
    let offset = planner.logs_at(from_block).iter().find_map(|l| l.items.first().map(|i| i.time.offset())).unwrap_or(UtcOffset::UTC);
    let until = until.div_ceil(FRAMES_PER_BLOCK);
    let (t, c) = (frame_time(until * FRAMES_PER_BLOCK, offset), frame_time(from_block * FRAMES_PER_BLOCK, offset));
    let text = format!(
        "The change to the log handed in at {:02}:{:02}:{:02} is not on air yet. What is on air plays on as it was, and the changed log takes over at {:02}:{:02}:{:02} (the next fixed-time item, or the end of the run of items on air). Changes to items before that time are not heard.",
        c.hour(),
        c.minute(),
        c.second(),
        t.hour(),
        t.minute(),
        t.second()
    );
    Some((until, text))
}

/// Holds or clears `log-edit-waits`. `waiting` is what is waiting so far (the block the
/// versions in force take over at, the alarm's text); `handed_in` is `Some` when a version
/// was handed in since the last look, with what [`edit_waits`] says at the newest one's
/// first block. That answer compares everything in force with what is on air, so it covers
/// every edit still waiting, not only the newest hand-in: `None` there means nothing in
/// force differs from what is on air before the takeover (or the versions in force are on
/// air), and only then is the alarm cleared early. Otherwise it is held until the playhead
/// (`block`) reaches the takeover.
pub fn edit_waits_alarm(waiting: &mut Option<(u64, String)>, handed_in: Option<Option<(u64, String)>>, block: u64, alarms: &mut Alarms) {
    if let Some(newest) = handed_in {
        *waiting = newest;
    }
    if waiting.as_ref().is_some_and(|(until, _)| *until <= block) {
        *waiting = None;
    }
    match waiting {
        Some((_, text)) => alarms.hold("log-edit-waits", crate::alarms::Severity::Warning, text),
        None => alarms.clear("log-edit-waits"),
    }
}

/// What is on air at `block`: (now, next three, next hard item).
fn on_air(planner: &mut Planner, block: u64) -> (Option<NowItem>, Vec<NowItem>, Option<(OffsetDateTime, i64)>) {
    let frame = block * FRAMES_PER_BLOCK;
    let mut now = None;
    let mut next = Vec::new();
    if let Ok(Some(stretch)) = planner.stretch_holding(frame) {
        now = item_on_air(&stretch, frame).map(|p| now_item(p, &stretch.logs, frame));
        add_coming(&mut next, &stretch, frame);
        // The answer is given piece by piece (to the next UTC midnight, or to where a version
        // comes into force): a few pieces on, for the items coming.
        let mut to = stretch.to_frame;
        for _ in 0..4 {
            if next.len() >= NEXT_ITEMS {
                break;
            }
            let Ok(Some(after)) = planner.stretch_holding(to) else { break };
            add_coming(&mut next, &after, frame);
            to = after.to_frame.max(to + 1);
        }
    }
    let hard = planner
        .logs_at(block)
        .iter()
        .flat_map(|l| l.fixed_starts())
        .filter(|i| i.start_block() > block)
        .min_by_key(|i| i.time)
        .map(|i| {
            let ms = (i.time.unix_timestamp_nanos() / 1_000_000) - i128::from(block) * 10;
            (i.time, i64::try_from(ms).unwrap_or(i64::MAX))
        });
    (now, next, hard)
}

/// Builds the station's status now (see the module docs). Reads mappings, the stop list when it
/// changed and the planner; never the tick's state other than [`StatusShared::procs`].
pub fn snapshot(src: &mut StatusSource) -> Status {
    src.open_views();
    let wall = wall_ms();
    let procs = lock(&src.shared.procs).clone();
    let proc_of = |k: &Kind| procs.iter().find(|p| &p.kind == k);
    let fresh = |hb: u64| hb != 0 && wall.abs_diff(hb) <= FRESH_MS;
    let mut playhead: Option<u64> = None;
    let mut outputs = Vec::new();
    let now = Instant::now();
    for ((o, v), moved) in src.station.outputs.iter().zip(&src.views).zip(&mut src.moved) {
        let p = proc_of(&Kind::Output(o.name.clone()));
        let view = v.as_ref().filter(|v| p.and_then(|p| p.pid) == Some(v.pid()));
        let running = p.is_some_and(|p| p.running) && view.is_some_and(|v| fresh(v.heartbeat_ms()));
        if running {
            if let Some(ph) = view.and_then(ControlView::playhead_block) {
                playhead = Some(playhead.map_or(ph, |b| b.max(ph)));
            }
        }
        let at = view.and_then(ControlView::playhead_block);
        if let (Some(before), Some(at)) = (moved.0, at) {
            if at != before {
                moved.1 = Some(now);
            }
        }
        moved.0 = at;
        let playing = running && moved.1.is_some_and(|t| now.saturating_duration_since(t) <= PLAYING_WITHIN);
        let (pl, pr, source) = view.map_or((f32::NAN, f32::NAN, 0), ControlView::levels);
        let (offset_ns, ppm) = view.map_or((0, 0.0), ControlView::clock);
        outputs.push(OutputStatus {
            name: o.name.clone(),
            device: o.device.clone(),
            running,
            playing,
            source: source_name(source),
            peak_l: dbfs(pl),
            peak_r: dbfs(pr),
            offset_ms: offset_ns as f64 / 1e6,
            ppm,
        });
    }
    let engines = [("a", Kind::EngineA), ("b", Kind::EngineB)]
        .into_iter()
        .map(|(role, k)| {
            let p = proc_of(&k);
            EngineState { role, running: p.is_some_and(|p| p.running), pid: p.and_then(|p| p.pid), restarts: p.map_or(0, |p| p.restarts) }
        })
        .collect();
    let fallback_ready = proc_of(&Kind::Fallback).is_some_and(|p| p.running && p.pid.is_some())
        && src.fallback.as_ref().is_some_and(|r| Some(r.writer_pid()) == proc_of(&Kind::Fallback).and_then(|p| p.pid) && fresh(r.writer_heartbeat_ms()));
    let block = playhead.unwrap_or(aired_ring::wall_ns() / 10_000_000);
    if src.planner.is_none() {
        let render = RenderSettings { target_lufs: src.station.target_lufs, ..RenderSettings::default() };
        src.planner = Planner::open(&src.station.dir, render).ok();
    }
    let (now, next, next_hard) = match src.planner.as_mut() {
        Some(planner) => {
            planner.refresh();
            let _ = planner.take_events();
            // A log version handed in since the last look: does it wait? (The newest decides:
            // one that takes over at once is on air instead of any that was waiting.)
            let handed_in = planner.take_new_records().into_iter().filter(|r| r.kind == RecordKind::Log).map(|r| r.from_block).max();
            let handed_in = handed_in.map(|from_block| edit_waits(planner, from_block));
            edit_waits_alarm(&mut src.edit_waits, handed_in, block, &mut lock(&src.alarms));
            let at = Instant::now();
            if src.runs_out_checked.is_none_or(|t| at.saturating_duration_since(t) >= RUNS_OUT_EVERY) {
                src.runs_out_checked = Some(at);
                runs_out_alarm(planner, block, &src.alarms);
            }
            on_air(planner, block)
        }
        None => (None, Vec::new(), None),
    };
    let alarms = lock(&src.alarms).active();
    let free = src.disk_free.load(Ordering::SeqCst);
    Status {
        station: src.station.id.clone(),
        time: OffsetDateTime::now_utc(),
        playhead_block: playhead,
        stopped: stopped_at(&src.holds, block),
        now,
        next,
        next_hard,
        outputs,
        engines,
        fallback_ready,
        alarms,
        disk_free_bytes: (free != crate::watch::DISK_FREE_UNKNOWN).then_some(free),
        assistant_on_air: src.access.as_ref().is_some_and(|a| a.assistant_on_air()),
        waiting: src.access.as_ref().map(|a| a.waiting()).unwrap_or_default(),
    }
}

/// Starts the station's status producer: a [`snapshot`] every [`STATUS_EVERY`] into
/// `shared.latest`, until `stop`. A pass that panics is let go (its planner opened afresh) and
/// the next one tried a second later.
pub fn start_producer(mut src: StatusSource, stop: &'static AtomicBool) -> std::io::Result<JoinHandle<()>> {
    let name = format!("status-{}", src.station.id);
    std::thread::Builder::new().name(name).spawn(move || {
        while !stop.load(Ordering::SeqCst) {
            let began = Instant::now();
            match catch_unwind(AssertUnwindSafe(|| snapshot(&mut src))) {
                Ok(status) => *lock(&src.shared.latest) = Some(Arc::new(status)),
                Err(_) => {
                    src.planner = None;
                    std::thread::sleep(Duration::from_secs(1));
                }
            }
            let rest = STATUS_EVERY.saturating_sub(began.elapsed());
            std::thread::sleep(rest.max(Duration::from_millis(20)));
        }
    })
}
