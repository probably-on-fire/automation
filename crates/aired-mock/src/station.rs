//! One pretend station: its logs (from [`crate::schedule`]), what is on air at any moment, the
//! five on-air commands and what they change, the record of what aired, the active alarms and
//! their history, the audit, and what a scenario puts over all this (outputs, engines, alarms).
//!
//! The station moves with the clock: the item on air is the one whose planned time holds the
//! moment asked about, so items follow one another, the countdown counts and the level moves
//! without anything having to run. A command changes the plan (a skip cuts the item on air and
//! brings the rest of the part on air forward, with fill before the next timed item, as Aired
//! does), and [`StationSim::advance`] writes what aired as items end.

use crate::clock::{block_of, block_time};
use crate::schedule::{DayPlan, Entry, day_plan};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, VecDeque};
use time::format_description::well_known::Rfc3339;
use time::{Date, Duration as TDuration, OffsetDateTime, UtcOffset};

/// Lines kept for `alarms?history=1` and `audit`.
pub const TAIL_LINES: usize = 500;
/// A request id is remembered this long.
pub const REQUEST_ID_MEMORY: TDuration = TDuration::minutes(10);
/// The engines' look-ahead plus the margin: a command is heard this many blocks after it is
/// taken (0.3 s + 0.1 s).
pub const HEARD_AFTER_BLOCKS: u64 = 40;
/// When the mock starts, the last this-long of items are written to what aired (with a gap
/// line before), so the screen of what aired is not empty.
const SEEDED_RECORD: TDuration = TDuration::minutes(30);
/// Log files the pretend log folder holds: from the day before today to this many days after.
const FILE_DAYS_AHEAD: i64 = 1;

pub fn time_text(t: OffsetDateTime) -> String {
    t.format(&Rfc3339).unwrap_or_default()
}

pub fn date_text(d: Date) -> String {
    format!("{:04}-{:02}-{:02}", d.year(), u8::from(d.month()), d.day())
}

/// Which entry: its log date, whether it is fill, its id.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Key {
    pub date: Date,
    pub fill: bool,
    pub id: String,
}

/// One command, checked.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Skip,
    SkipItem { item_id: String, log_date: Date },
    Stop,
    Resume,
    PlayNow { item_id: String, log_date: Date },
    ReloadLog { date: Option<Date> },
}

impl Command {
    pub fn name(&self) -> &'static str {
        match self {
            Command::Skip | Command::SkipItem { .. } => "skip",
            Command::Stop => "stop",
            Command::Resume => "resume",
            Command::PlayNow { .. } => "play_now",
            Command::ReloadLog { .. } => "reload_log",
        }
    }

    /// The command's own fields, for the audit.
    pub fn args(&self) -> Value {
        match self {
            Command::SkipItem { item_id, log_date } | Command::PlayNow { item_id, log_date } => {
                json!({"item_id": item_id, "log_date": date_text(*log_date)})
            }
            Command::ReloadLog { date } => json!({"date": date.map(date_text)}),
            _ => json!({}),
        }
    }
}

/// A command carried out.
#[derive(Debug, Clone, PartialEq)]
pub struct Done {
    pub from_block: u64,
    pub heard_at: OffsetDateTime,
    pub detail: String,
    pub duplicate: bool,
    pub unchanged: bool,
    pub date: Option<Date>,
}

impl Done {
    pub fn to_json(&self) -> Value {
        json!({
            "from_block": self.from_block,
            "heard_at": time_text(self.heard_at),
            "detail": self.detail,
            "duplicate": self.duplicate,
            "unchanged": self.unchanged,
            "date": self.date.map(date_text),
        })
    }
}

/// A command refused: the HTTP status and Aired's sentence.
pub type Refusal = (u16, String);

/// What a scenario puts over the station (None: the station's own).
#[derive(Debug, Clone, Default)]
pub struct Overrides {
    pub outputs: Option<Value>,
    pub engines: Option<Value>,
    pub fallback_ready: Option<Value>,
}

pub struct StationSim {
    pub id: String,
    offset: UtcOffset,
    /// `status.on-air`'s body: the outputs, engines and disk of a station as built.
    template: Value,
    days: BTreeMap<Date, DayPlan>,
    /// Logs published by a reload (version, from block), for days not made yet.
    published: BTreeMap<Date, (u32, u64)>,
    /// Stops: from, and until (None: still stopped).
    stops: Vec<(OffsetDateTime, Option<OffsetDateTime>)>,
    pub over: Overrides,
    /// The active alarms, as sent.
    alarms: Vec<Value>,
    history: VecDeque<Value>,
    audit: VecDeque<Value>,
    aired: BTreeMap<Date, Vec<Value>>,
    /// Request ids answered: when, and the answer.
    recent: HashMap<String, (OffsetDateTime, Result<Done, Refusal>)>,
    /// What aired is accounted up to here.
    accounted: OffsetDateTime,
    /// The published versions of each day's log, oldest first (`GET …/log/versions`).
    versions: BTreeMap<Date, Vec<Version>>,
    /// The headline (contract 6.2) as last seen, and since when.
    headline: Option<(&'static str, Option<OffsetDateTime>)>,
}

/// One published version of a day's log.
#[derive(Debug, Clone)]
pub struct Version {
    pub version: u32,
    pub takes_over: OffsetDateTime,
    pub published: OffsetDateTime,
    pub by: Option<String>,
    pub principal: Option<&'static str>,
    pub source: &'static str,
    pub reason: Option<String>,
}

impl StationSim {
    /// A station at `offset`, started at `now`.
    pub fn new(id: &str, offset: UtcOffset, template: Value, now: OffsetDateTime) -> StationSim {
        let mut s = StationSim {
            id: id.to_owned(),
            offset,
            template,
            days: BTreeMap::new(),
            published: BTreeMap::new(),
            stops: Vec::new(),
            over: Overrides::default(),
            alarms: Vec::new(),
            history: VecDeque::new(),
            audit: VecDeque::new(),
            aired: BTreeMap::new(),
            recent: HashMap::new(),
            accounted: now,
            versions: BTreeMap::new(),
            headline: None,
        };
        s.ensure_days(now);
        // A record of what aired starts half an hour back; before that, a gap line says so.
        let seed_from = now - SEEDED_RECORD;
        let today = s.local_date(now);
        let day_start = today.midnight().assume_offset(offset);
        s.aired.entry(today).or_default().push(json!({
            "gap": true,
            "from_block": block_of(day_start),
            "to_block": block_of(seed_from),
            "reason": "no record kept",
        }));
        for d in s.days.values_mut() {
            for e in d.items.iter_mut().chain(d.fill.iter_mut()) {
                if e.end().is_some_and(|end| end <= seed_from) {
                    e.recorded = true;
                }
            }
        }
        s.advance(now);
        s
    }

    /// The station's name as people write it ("WXYZ-FM").
    pub fn name(&self) -> String {
        self.id.to_uppercase()
    }

    pub fn local_date(&self, t: OffsetDateTime) -> Date {
        t.to_offset(self.offset).date()
    }

    /// The days around `now` are made (yesterday to tomorrow), older ones forgotten.
    fn ensure_days(&mut self, now: OffsetDateTime) {
        let today = self.local_date(now);
        for d in [today.previous_day(), Some(today), today.next_day()].into_iter().flatten() {
            self.make_day(d);
        }
        if let Some(old) = today.previous_day().and_then(Date::previous_day) {
            self.days.retain(|d, _| *d >= old);
            self.aired.retain(|d, _| *d >= old);
            self.versions.retain(|d, _| *d >= old);
        }
    }

    fn make_day(&mut self, d: Date) {
        if !self.days.contains_key(&d) {
            let (version, from_block) = self.published.get(&d).copied().unwrap_or_else(|| {
                // Published the evening before.
                (3, block_of(d.midnight().assume_offset(self.offset) - TDuration::hours(6)))
            });
            self.days.insert(d, day_plan(d, self.offset, version, from_block));
            let takes_over = block_time(from_block).to_offset(self.offset);
            // Two versions dropped in the log folder, then the one in force, put right by
            // someone through the API (as `log.versions` has it).
            let folder = |version: u32, hours: i64| Version {
                version,
                takes_over: takes_over - TDuration::hours(hours),
                published: takes_over - TDuration::hours(hours) - TDuration::minutes(30) + TDuration::seconds(11),
                by: None,
                principal: None,
                source: "folder",
                reason: None,
            };
            let mut list = vec![folder(1, 8), folder(2, 4)];
            if version >= 3 {
                list.push(Version {
                    version: 3,
                    takes_over,
                    published: takes_over - TDuration::seconds(2),
                    by: Some("unnamed".into()),
                    principal: Some("operator"),
                    source: "api",
                    reason: Some("fixed the log".into()),
                });
            }
            list.retain(|v| v.version <= version);
            self.versions.entry(d).or_insert(list);
        }
    }

    fn entry(&self, k: &Key) -> Option<&Entry> {
        let d = self.days.get(&k.date)?;
        let list = if k.fill { &d.fill } else { &d.items };
        list.iter().find(|e| e.item_id == k.id)
    }

    fn entry_mut(&mut self, k: &Key) -> Option<&mut Entry> {
        let d = self.days.get_mut(&k.date)?;
        let list = if k.fill { &mut d.fill } else { &mut d.items };
        list.iter_mut().find(|e| e.item_id == k.id)
    }

    /// Every placed item and fill, in order of start.
    fn placed(&self) -> Vec<(OffsetDateTime, OffsetDateTime, Key)> {
        let mut v: Vec<_> = self
            .days
            .values()
            .flat_map(|d| d.items.iter().chain(&d.fill))
            .filter_map(|e| e.planned.map(|(s, end)| (s, end, Key { date: e.log_date, fill: e.fill, id: e.item_id.clone() })))
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    /// The item on air at `t`.
    fn on_air(&self, t: OffsetDateTime) -> Option<Key> {
        self.placed().into_iter().find(|(s, e, _)| *s <= t && t < *e).map(|(_, _, k)| k)
    }

    pub fn stopped_at(&self, t: OffsetDateTime) -> bool {
        self.stops.iter().any(|(from, to)| *from <= t && to.is_none_or(|to| t < to))
    }

    fn stopped_now(&self) -> bool {
        self.stops.iter().any(|(_, to)| to.is_none())
    }

    fn main_output_source(&self) -> String {
        self.over
            .outputs
            .as_ref()
            .and_then(|o| o[0]["source"].as_str())
            .unwrap_or("a")
            .to_owned()
    }

    // --- the status --------------------------------------------------------------------------

    fn item_json(&self, k: &Key, t: OffsetDateTime) -> Value {
        let Some(e) = self.entry(k) else { return Value::Null };
        let (s, end) = e.planned.unwrap_or((e.time, e.time));
        let progress = if s <= t { (t - s).whole_milliseconds() } else { 0 };
        json!({
            "item_id": e.item_id,
            "log_date": date_text(e.log_date),
            "kind": if e.fill { "fill" } else { e.kind.as_str() },
            "title": e.title,
            "artist": e.artist,
            "started": time_text(s),
            "ends": time_text(end),
            "progress_ms": i64::try_from(progress).unwrap_or(0),
        })
    }

    /// The status as it was at `t` (a status tick), `age_ms` old when sent.
    pub fn status_json(&self, t: OffsetDateTime, age_ms: i64) -> Value {
        let placed = self.placed();
        let now = placed.iter().find(|(s, e, _)| *s <= t && t < *e).map(|(_, _, k)| k.clone());
        let next: Vec<Value> = placed.iter().filter(|(s, _, _)| *s > t).take(3).map(|(_, _, k)| self.item_json(k, t)).collect();
        let next_hard = placed
            .iter()
            .filter(|(s, _, k)| *s > t && self.entry(k).is_some_and(|e| e.timing == "hard"))
            .map(|(s, _, _)| json!({"time": time_text(*s), "in_ms": i64::try_from((*s - t).whole_milliseconds()).unwrap_or(0)}))
            .next();
        let stopped = self.stopped_at(t);
        let outputs = match &self.over.outputs {
            Some(o) => o.clone(),
            None => {
                let mut o = self.template["outputs"].clone();
                let (l, r) = if stopped { (-120.0, -120.0) } else { level(t) };
                if let Some(main) = o.get_mut(0) {
                    main["peak_l"] = json!(l);
                    main["peak_r"] = json!(r);
                }
                o
            }
        };
        json!({
            "station": self.id,
            "name": self.name(),
            "local_time": time_text(t.to_offset(self.offset)),
            "time": time_text(t),
            "age_ms": age_ms,
            "playhead_block": block_of(t),
            "stopped": stopped,
            "now": now.map(|k| self.item_json(&k, t)),
            "next": next,
            "next_hard": next_hard,
            "outputs": outputs,
            "engines": self.over.engines.clone().unwrap_or_else(|| self.template["engines"].clone()),
            "fallback_ready": self.over.fallback_ready.clone().unwrap_or_else(|| self.template["fallback_ready"].clone()),
            "alarms": self.alarms,
            "disk_free_bytes": self.template["disk_free_bytes"],
        })
    }

    /// The title of the item on air at `t`, if it has one.
    pub fn title_on_air(&self, t: OffsetDateTime) -> Option<String> {
        self.on_air(t).and_then(|k| self.entry(&k).and_then(|e| e.title.clone()))
    }

    // --- moving on ---------------------------------------------------------------------------

    /// Accounts the time up to `now` (what reached the air) and writes the rows of what aired
    /// for every item that has ended.
    pub fn advance(&mut self, now: OffsetDateTime) {
        self.ensure_days(now);
        self.note_headline(now);
        let (a, b) = (self.accounted, now);
        if b > a {
            let source = self.main_output_source();
            let stops = self.stops.clone();
            for (s, e, k) in self.placed() {
                let (from, to) = (s.max(a), e.min(b));
                if from >= to {
                    continue;
                }
                let ms = |d: TDuration| i64::try_from(d.whole_milliseconds()).unwrap_or(0);
                let stopped: i64 = stops
                    .iter()
                    .map(|(sf, st)| {
                        let (x, y) = (from.max(*sf), st.map_or(to, |st| to.min(st)));
                        if x < y { ms(y - x) } else { 0 }
                    })
                    .sum();
                if let Some(entry) = self.entry_mut(&k) {
                    match source.as_str() {
                        "fallback" => entry.fallback_ms += ms(to - from),
                        "silence" => entry.silence_ms += ms(to - from),
                        _ => {}
                    }
                    entry.stopped_ms += stopped;
                }
            }
            self.accounted = b;
        }
        let mut rows: Vec<(OffsetDateTime, Date, Value)> = Vec::new();
        for d in self.days.values_mut() {
            for e in d.items.iter_mut().chain(d.fill.iter_mut()) {
                if let Some((_, end)) = e.planned.filter(|(_, end)| *end <= now && !e.recorded) {
                    e.recorded = true;
                    rows.push((end, e.log_date, aired_row(e, None)));
                }
            }
        }
        // Oldest first.
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        for (_, date, row) in rows {
            self.aired.entry(date).or_default().push(row);
        }
    }

    // --- alarms ------------------------------------------------------------------------------

    pub fn alarms(&self) -> &[Value] {
        &self.alarms
    }

    /// Makes `new` the active alarms at `t`: an alarm already active keeps when it was raised
    /// and its count; one that goes is written to the history as cleared, one that comes as
    /// raised. True when the set of keys changed.
    pub fn set_alarms(&mut self, new: Vec<Value>, t: OffsetDateTime) -> bool {
        let key = |a: &Value| a["key"].as_str().unwrap_or("").to_owned();
        let mut changed = false;
        for old in &self.alarms {
            if !new.iter().any(|n| key(n) == key(old)) {
                changed = true;
                self.history.push_back(json!({
                    "time": time_text(t), "event": "cleared", "key": key(old), "station": self.id, "count": old["count"],
                }));
            }
        }
        let mut next = Vec::new();
        for mut n in new {
            match self.alarms.iter().find(|o| key(o) == key(&n)) {
                Some(o) => {
                    n["raised"] = o["raised"].clone();
                    n["count"] = o["count"].clone();
                    if o.get("seen").is_some() {
                        n["seen"] = o["seen"].clone();
                    }
                }
                None => {
                    changed = true;
                    self.history.push_back(json!({
                        "time": time_text(t), "event": "raised", "key": key(&n), "station": self.id,
                        "severity": n["severity"], "text": n["text"],
                    }));
                }
            }
            next.push(n);
        }
        while self.history.len() > TAIL_LINES {
            self.history.pop_front();
        }
        self.alarms = next;
        changed
    }

    pub fn history(&self) -> Vec<Value> {
        self.history.iter().cloned().collect()
    }

    /// `POST …/alarms/seen`: marks the active alarm `key` as seen by `by` at `at`; its `seen`,
    /// or None when no such alarm is active (it has cleared).
    pub fn mark_seen(&mut self, key: &str, by: &str, at: OffsetDateTime) -> Option<Value> {
        let a = self.alarms.iter_mut().find(|a| a["key"].as_str() == Some(key))?;
        a["seen"] = json!({"by": by, "at": time_text(at)});
        Some(a["seen"].clone())
    }

    // --- the headline and the overview ------------------------------------------------------

    /// The headline of contract 6.2 at `t`, as `overview`'s word (never `live`, `starting` or
    /// `stale` here: the mock has no live sources and its status is always fresh).
    pub fn headline_at(&self, t: OffsetDateTime) -> &'static str {
        let outputs = self.over.outputs.as_ref().unwrap_or(&self.template["outputs"]);
        let main = &outputs[0];
        if !main.is_object() || main["running"].as_bool() == Some(false) || main["playing"].as_bool() == Some(false) {
            return "not_playing";
        }
        if self.stopped_at(t) {
            return "stopped";
        }
        match main["source"].as_str() {
            Some("fallback") => "fallback",
            Some("silence") => "silence",
            _ => "on_air",
        }
    }

    /// Notes the headline at `now`: when it changes, since when. The first time, a station on
    /// air has been since its item started (as `overview.get` has it); else since `now`.
    fn note_headline(&mut self, now: OffsetDateTime) {
        let word = self.headline_at(now);
        if self.headline.is_some_and(|(w, _)| w == word) {
            return;
        }
        // Back from a stop: since the stop ended (the resume was heard).
        let resumed = self.headline.is_some_and(|(w, _)| w == "stopped").then(|| self.stops.iter().filter_map(|(_, to)| *to).filter(|to| *to <= now).max()).flatten();
        let since = match word {
            _ if resumed.is_some() => resumed,
            "stopped" => self.stops.iter().find(|(_, to)| to.is_none()).map(|(from, _)| *from).or(Some(now)),
            "on_air" if self.headline.is_none() => self.on_air(now).and_then(|k| self.entry(&k).and_then(Entry::start)).or(Some(now)),
            _ => Some(now),
        };
        self.headline = Some((word, since));
    }

    /// This station's row of `GET /api/v1/overview` at `t` (its status `age_ms` old).
    pub fn overview_row(&self, t: OffsetDateTime, age_ms: i64) -> Value {
        let word = self.headline_at(t);
        let since = self.headline.filter(|(w, _)| *w == word).and_then(|(_, s)| s).map(|s| s.to_offset(self.offset));
        let on_air = (word == "on_air").then(|| self.on_air(t)).flatten().and_then(|k| self.entry(&k).cloned());
        let rank = |s: &str| match s {
            "critical" => 3,
            "info" => 1,
            _ => 2,
        };
        let worst = self.alarms.iter().filter_map(|a| a["severity"].as_str()).max_by_key(|s| rank(s)).map(|s| match rank(s) {
            3 => "critical",
            1 => "info",
            _ => "warning",
        });
        json!({
            "id": self.id,
            "name": self.name(),
            "state": word,
            "live_on_air": false,
            "title": on_air.as_ref().and_then(|e| e.title.clone()),
            "artist": on_air.as_ref().and_then(|e| e.artist.clone()),
            "since": since.map(time_text),
            "alarms": {"count": self.alarms.len(), "worst": worst},
            "age_ms": age_ms,
        })
    }

    // --- the log and what aired --------------------------------------------------------------

    /// Whether the log of `date` is in force (it has been published).
    fn in_force(&self, date: Date, now: OffsetDateTime) -> bool {
        let today = self.local_date(now);
        let near = today.previous_day().is_some_and(|y| date >= y) && today.next_day().is_some_and(|t| date <= t);
        near || self.published.get(&date).is_some_and(|(_, from)| *from <= block_of(now)) || self.days.contains_key(&date)
    }

    /// `GET …/log?date=`: the log of `date` in force now, with planned times.
    pub fn log_json(&mut self, date: Date, now: OffsetDateTime) -> Result<Value, Refusal> {
        if !self.in_force(date, now) {
            return Err((404, format!("no log for {} is in force now", date_text(date))));
        }
        self.make_day(date);
        let Some(d) = self.days.get(&date) else { return Err((404, format!("no log for {} is in force now", date_text(date)))) };
        let items: Vec<Value> = d
            .items
            .iter()
            .map(|e| {
                json!({
                    "item_id": e.item_id,
                    "kind": e.kind,
                    "title": e.title,
                    "artist": e.artist,
                    "time": time_text(e.time),
                    "timing": e.timing,
                    "planned_start": e.start().map(time_text),
                    "planned_end": e.end().map(time_text),
                    "outcome": if e.planned.is_some() { e.outcome.clone() } else { None },
                    "dropped": if e.planned.is_none() { e.dropped.clone() } else { None },
                })
            })
            .collect();
        let fill: Vec<Value> = d
            .fill
            .iter()
            .filter_map(|e| e.planned.map(|(s, end)| json!({"item_id": e.item_id, "planned_start": time_text(s), "planned_end": time_text(end)})))
            .collect();
        Ok(json!({"date": date_text(date), "version": d.version, "from_block": d.from_block, "items": items, "fill": fill}))
    }

    /// `GET …/log/versions?date=`: the published versions of `date`, newest first.
    pub fn versions_json(&mut self, date: Date, now: OffsetDateTime) -> Result<Value, Refusal> {
        if !self.in_force(date, now) {
            return Err((404, format!("there is no log for {}", date_text(date))));
        }
        self.make_day(date);
        let in_force = self.days.get(&date).map(|d| d.version);
        let list: Vec<Value> = self
            .versions
            .get(&date)
            .into_iter()
            .flatten()
            .rev()
            .map(|v| {
                json!({
                    "version": v.version,
                    "in_force": Some(v.version) == in_force,
                    "takes_over_at": time_text(v.takes_over.to_offset(self.offset)),
                    "published_at": time_text(v.published.to_offset(self.offset)),
                    "by": v.by,
                    "principal": v.principal,
                    "source": v.source,
                    "reason": v.reason,
                })
            })
            .collect();
        Ok(json!({"date": date_text(date), "versions": list}))
    }

    /// `GET …/log?date=&version=N`: that version in the shape of `log.get.v2`. The mock's
    /// versions all hold the same items; the planned fields (and `on_air`) are null unless it
    /// is the version in force.
    pub fn log_version_json(&mut self, date: Date, version: u32, now: OffsetDateTime) -> Result<Value, Refusal> {
        let mut log = self.log_json(date, now)?;
        let Some(v) = self.versions.get(&date).and_then(|l| l.iter().find(|v| v.version == version)).cloned() else {
            return Err((404, format!("there is no version {version} of the {} log", date_text(date))));
        };
        let newest = self.versions.get(&date).and_then(|l| l.iter().map(|v| v.version).max()).unwrap_or(version);
        let in_force = self.days.get(&date).map(|d| d.version) == Some(version);
        let extra = crate::examples::get("log.get.v2");
        let extra_items = extra["response"]["body"]["items"].as_array().cloned().unwrap_or_default();
        let Some(d) = self.days.get(&date) else { return Err((404, format!("no log for {} is in force now", date_text(date)))) };
        if let Some(items) = log["items"].as_array_mut() {
            for (item, e) in items.iter_mut().zip(&d.items) {
                // The example's item of the same id (its id in the example's hour).
                let base = e.item_id.split('-').next().unwrap_or(&e.item_id);
                let ex = extra_items.iter().find(|x| x["item_id"].as_str() == Some(base));
                let hard = e.timing == "hard";
                item["audio"] = json!(e.path);
                item["segue"] = ex.map_or_else(|| json!(if hard { "cut" } else { "cue" }), |x| x["segue"].clone());
                item["droppable"] = ex.map_or(json!(false), |x| x["droppable"].clone());
                item["hour"] = json!(e.time.to_offset(self.offset).hour());
                item["break_id"] = ex.map_or(Value::Null, |x| x["break_id"].clone());
                item["command"] = ex.map_or(Value::Null, |x| x["command"].clone());
                item["seconds"] = ex.map_or_else(
                    || e.planned.map_or(Value::Null, |(s, end)| json!((end - s).as_seconds_f64())),
                    |x| x["seconds"].clone(),
                );
                if !in_force {
                    for k in ["planned_start", "planned_end", "outcome", "dropped"] {
                        item[k] = Value::Null;
                    }
                }
            }
        }
        let on_air = if in_force { self.on_air_part(date, now) } else { Value::Null };
        log["version"] = json!(version);
        log["from_block"] = json!(block_of(v.takes_over));
        log["on_air"] = on_air;
        log["newest_version"] = json!(newest);
        if !in_force {
            log["fill"] = json!([]);
        }
        Ok(log)
    }

    /// The part of `date`'s log on air at `now`: from its timed item to the next.
    fn on_air_part(&self, date: Date, now: OffsetDateTime) -> Value {
        let Some(d) = self.days.get(&date) else { return Value::Null };
        let hard: Vec<OffsetDateTime> = d.items.iter().filter(|e| e.timing == "hard").map(|e| e.time).collect();
        let (Some(from), Some(to)) = (hard.iter().filter(|t| **t <= now).max(), hard.iter().filter(|t| **t > now).min()) else {
            return Value::Null;
        };
        let ids: Vec<&str> = d.items.iter().filter(|e| e.time >= *from && e.time < *to).map(|e| e.item_id.as_str()).collect();
        json!({"from": time_text(from.to_offset(self.offset)), "to": time_text(to.to_offset(self.offset)), "item_ids": ids})
    }

    /// The rows of what aired for `date` (None: no record).
    pub fn aired_rows(&self, date: Date) -> Option<&Vec<Value>> {
        self.aired.get(&date)
    }

    // --- commands ----------------------------------------------------------------------------

    /// The answer remembered for `request_id` (within 10 minutes of `now`).
    pub fn remembered(&mut self, request_id: &str, now: OffsetDateTime) -> Option<Result<Done, Refusal>> {
        self.recent.retain(|_, (at, _)| now - *at < REQUEST_ID_MEMORY);
        self.recent.get(request_id).map(|(_, r)| r.clone())
    }

    pub fn remember(&mut self, request_id: &str, now: OffsetDateTime, result: Result<Done, Refusal>) {
        self.recent.insert(request_id.to_owned(), (now, result));
    }

    pub fn push_audit(&mut self, line: Value) {
        self.audit.push_back(line);
        while self.audit.len() > TAIL_LINES {
            self.audit.pop_front();
        }
    }

    pub fn audit(&self) -> Vec<Value> {
        self.audit.iter().cloned().collect()
    }

    /// Carries out `cmd`, taken at `now`.
    pub fn carry_out(&mut self, cmd: &Command, now: OffsetDateTime) -> Result<Done, Refusal> {
        self.advance(now);
        let from_block = block_of(now) + HEARD_AFTER_BLOCKS;
        let heard = block_time(from_block);
        let done = |detail: String| Done { from_block, heard_at: heard, detail, duplicate: false, unchanged: false, date: None };
        if !matches!(cmd, Command::ReloadLog { .. }) {
            let running = self.over.outputs.as_ref().is_none_or(|o| o[0]["running"].as_bool().unwrap_or(true));
            if !running {
                return Err((409, "nothing is playing: no sound output of this station is running".into()));
            }
        }
        match cmd {
            Command::Skip | Command::SkipItem { .. } => {
                let current = self.on_air(heard);
                if let Command::SkipItem { item_id, log_date } = cmd {
                    let named = self.days.get(log_date).and_then(|d| d.items.iter().find(|e| &e.item_id == item_id));
                    let is_it = current.as_ref().is_some_and(|c| !c.fill && &c.id == item_id && c.date == *log_date);
                    if !is_it {
                        let named_title = named.map(Entry::title_in_brackets).unwrap_or_default();
                        let now_is = match current.as_ref().and_then(|c| self.entry(c)) {
                            Some(c) => format!("it is now item {}{}", c.item_id, c.title_in_brackets()),
                            None => "nothing is on air now".to_owned(),
                        };
                        return Err((409, format!("item {item_id}{named_title} is no longer the item on air ({now_is}), so nothing was skipped")));
                    }
                }
                let Some(current) = current else {
                    return Err((404, "nothing is on air to skip at that moment (no log item is playing)".into()));
                };
                let what = self.entry(&current).map(|e| format!("skipped item {}{}", e.item_id, e.title_in_brackets())).unwrap_or_default();
                self.cut_and_go_on(&current, heard, None);
                Ok(done(what))
            }
            Command::Stop => {
                if self.stopped_now() {
                    return Err((409, "the station is already stopped".into()));
                }
                self.stops.push((heard, None));
                Ok(done("stopped (silence; the log moves on underneath)".into()))
            }
            Command::Resume => {
                let Some(open) = self.stops.iter_mut().find(|(_, to)| to.is_none()) else {
                    return Err((409, "the station is not stopped".into()));
                };
                open.1 = Some(heard.max(open.0));
                Ok(done("back to the log".into()))
            }
            Command::PlayNow { item_id, log_date } => {
                let current = self.on_air(heard);
                let target = Key { date: *log_date, fill: false, id: item_id.clone() };
                let started = self.entry(&target).and_then(Entry::start).is_some_and(|s| s <= heard);
                if current.as_ref() == Some(&target) || started {
                    return Err((404, format!("item {item_id} has already started")));
                }
                let not_in_part = || (404, format!("item {item_id} of the {} log is not in the part of the log on air now (up to its next timed event)", date_text(*log_date)));
                let Some(current) = current else { return Err(not_in_part()) };
                let part = self.part_after(&current);
                let Some(pos) = part.iter().position(|(_, _, k)| *k == target) else { return Err(not_in_part()) };
                let skipped = 1 + part[..pos].iter().filter(|(_, _, k)| !k.fill).count();
                let title = self.entry(&target).map(Entry::title_in_brackets).unwrap_or_default();
                self.cut_and_go_on(&current, heard, Some(&target));
                Ok(done(format!("item {item_id}{title} plays now ({skipped} item(s) skipped)")))
            }
            Command::ReloadLog { date } => {
                let today = self.local_date(now);
                let date = date.unwrap_or(today);
                let first = today.previous_day().unwrap_or(today);
                let last = today.checked_add(TDuration::days(FILE_DAYS_AHEAD)).unwrap_or(today);
                if date < first || date > last {
                    return Err((404, "there is no such log file in the log folder".into()));
                }
                let version = self.days.get(&date).map(|d| d.version).or_else(|| self.published.get(&date).map(|p| p.0)).unwrap_or(0) + 1;
                self.published.insert(date, (version, from_block));
                // Loading the log again reads the file in the log folder: a folder version.
                self.versions.entry(date).or_default().push(Version {
                    version,
                    takes_over: block_time(from_block),
                    published: now,
                    by: None,
                    principal: None,
                    source: "folder",
                    reason: None,
                });
                if let Some(d) = self.days.get_mut(&date) {
                    d.version = version;
                    d.from_block = from_block;
                }
                Ok(Done { date: Some(date), ..done(format!("the {} log was loaded as version {version}", date_text(date))) })
            }
        }
    }

    /// The part of the log on air after `current`: the placed items and fill that start after
    /// it, up to (not including) the next timed item.
    fn part_after(&self, current: &Key) -> Vec<(OffsetDateTime, OffsetDateTime, Key)> {
        let placed = self.placed();
        let Some(i) = placed.iter().position(|(_, _, k)| k == current) else { return Vec::new() };
        placed[i + 1..]
            .iter()
            .take_while(|(_, _, k)| self.entry(k).is_none_or(|e| e.timing != "hard"))
            .cloned()
            .collect()
    }

    /// The next timed item after `current`.
    fn next_hard_after(&self, current: &Key) -> Option<(OffsetDateTime, Key)> {
        let placed = self.placed();
        let i = placed.iter().position(|(_, _, k)| k == current)?;
        placed[i + 1..].iter().find(|(_, _, k)| self.entry(k).is_some_and(|e| e.timing == "hard")).map(|(s, _, k)| (*s, k.clone()))
    }

    /// Cuts `current` at `at` and goes on: with `jump_to`, from that item (the items before it
    /// are skipped); else from the next. The rest of the part on air comes forward, and fill
    /// takes up what is left before the next timed item.
    fn cut_and_go_on(&mut self, current: &Key, at: OffsetDateTime, jump_to: Option<&Key>) {
        // Times in the log are written at the station's offset.
        let at = at.to_offset(self.offset);
        let part = self.part_after(current);
        let hard = self.next_hard_after(current);
        if let Some(e) = self.entry_mut(current) {
            if let Some((s, _)) = e.planned {
                e.planned = Some((s, at.max(s)));
                e.cut = true;
            }
        }
        let mut skipping = jump_to.is_some();
        let mut shift: Option<TDuration> = None;
        let mut last_end = at;
        let mut last_item: Option<Key> = None;
        for (s, end, k) in part {
            if k.fill {
                // Fill is made again below.
                if let Some(d) = self.days.get_mut(&k.date) {
                    d.fill.retain(|f| f.item_id != k.id);
                }
                continue;
            }
            if skipping && Some(&k) == jump_to {
                skipping = false;
            }
            if skipping {
                // Skipped: never started. Its row says so.
                if let Some(e) = self.entry_mut(&k) {
                    e.planned = None;
                    e.outcome = None;
                    e.dropped = Some("skipped".into());
                    e.recorded = true;
                    let row = aired_row(e, Some(at));
                    let date = e.log_date;
                    self.aired.entry(date).or_default().push(row);
                }
                continue;
            }
            let by = *shift.get_or_insert(s - at);
            if let Some(e) = self.entry_mut(&k) {
                e.planned = Some((s - by, end - by));
            }
            last_end = end - by;
            last_item = Some(k);
        }
        if let Some((hard_start, _)) = hard {
            if last_end < hard_start {
                let before = last_item.unwrap_or_else(|| current.clone());
                let Some(proto) = self.entry(&before).cloned() else { return };
                let Some(day) = self.days.get_mut(&proto.log_date) else { return };
                let mut n = 1;
                while day.fill.iter().any(|f| f.item_id == format!("{}+fill{n}", proto.item_id)) {
                    n += 1;
                }
                day.fill.push(Entry {
                    item_id: format!("{}+fill{n}", proto.item_id),
                    kind: "fill".into(),
                    title: None,
                    artist: None,
                    time: last_end,
                    timing: "none".into(),
                    planned: Some((last_end, hard_start)),
                    outcome: Some("fill".into()),
                    dropped: None,
                    fill: true,
                    path: "fill/bed-3.wav".into(),
                    cut: false,
                    recorded: false,
                    fallback_ms: 0,
                    silence_ms: 0,
                    stopped_ms: 0,
                    ..proto
                });
            }
        }
    }
}

/// The level of the programme at `t`: a pretend meter that moves, between about −17 and
/// −7 dBFS, left and right a little apart.
fn level(t: OffsetDateTime) -> (f64, f64) {
    let s = (t.unix_timestamp_nanos() % 86_400_000_000_000) as f64 / 1e9;
    let l = -12.0 + 3.0 * (s * 3.7).sin() + 1.5 * (s * 11.3).sin();
    let r = -12.0 + 3.0 * (s * 3.7 + 0.4).sin() + 1.5 * (s * 9.1).sin();
    let round = |x: f64| (x * 10.0).round() / 10.0;
    (round(l), round(r))
}

/// The row of what aired for `e` (`skipped_at`: it was skipped then, before it started).
fn aired_row(e: &Entry, skipped_at: Option<OffsetDateTime>) -> Value {
    let (start, end) = match skipped_at {
        Some(at) => (at, at),
        None => e.planned.unwrap_or((e.time, e.time)),
    };
    let ms = |d: TDuration| i64::try_from(d.whole_milliseconds()).unwrap_or(0);
    let len = ms(end - start);
    let missing = (e.fallback_ms + e.silence_ms + e.stopped_ms).min(len);
    let on_air = len - missing;
    // Some of it aired, and no more than 500 ms (or a tenth of it, if less) is missing.
    let aired = on_air > 0 && missing <= 500.min(len / 10);
    let mut faults = Vec::new();
    if e.fallback_ms > 0 {
        faults.push(format!("fallback {} ms", e.fallback_ms));
    }
    if e.silence_ms > 0 {
        faults.push(format!("silence {} ms", e.silence_ms));
    }
    if e.stopped_ms > 0 {
        faults.push("stopped".to_owned());
    }
    let ended = if skipped_at.is_some() {
        "skipped"
    } else if !aired {
        "not_aired"
    } else if e.cut || e.outcome.as_deref() == Some("cut") {
        "cut"
    } else {
        "complete"
    };
    let played_as = if e.fill {
        "fill"
    } else if e.outcome.as_deref() == Some("stand_in") {
        "stand_in"
    } else {
        "scheduled"
    };
    let mut row = json!({
        "item_id": e.item_id,
        "log_date": date_text(e.log_date),
        "path": e.path,
        "start": time_text(start.to_offset(UtcOffset::UTC)),
        "end": time_text(end.to_offset(UtcOffset::UTC)),
        "start_block": block_of(start),
        "end_block": block_of(end),
        "played_as": played_as,
        "ended": ended,
        "on_air_ms": on_air,
        "aired": aired,
        "faults": faults,
    });
    if played_as == "scheduled" {
        row["kind"] = json!(e.kind);
        row["title"] = json!(e.title);
        row["artist"] = json!(e.artist);
    }
    if played_as == "stand_in" {
        row["for_item"] = json!(e.item_id);
    }
    row
}
