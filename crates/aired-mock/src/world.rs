//! Everything the mock pretends: its stations, the scenario playing (if any) and what it does
//! to the connection (dropping it, refusing it, holding answers back). One lock holds it all.
//!
//! **Scenarios.** A scenario is played from its example file (`scenario.*.json`, section 20 of
//! the contract): each step happens `at_ms` after the button was pressed. A step's
//! `ws_message` is the live status at that moment *in the example*; the mock's station keeps
//! moving on its own clock, so the mock takes from the message only what the step changes
//! compared with the scenario's first ("Normal") message: the outputs (the level, fallback),
//! the engines, `fallback_ready` and the alarms. The alarms are raised at the moment the step
//! happens, and the title of the item on air in the example ("Blue Sky Morning") is replaced
//! in their sentences by the title on air in the mock. `ws_drop`, `refuse_connections_ms`,
//! `ws_delay_ms` and `http_delay_ms` act on the connection. What the last step leaves stays
//! until **Back to normal** or another scenario.

use crate::clock::floor_ms;
use crate::command::{self, NotACommand};
use crate::examples;
use crate::station::{Done, Refusal, StationSim, time_text};
use serde_json::{Value, json};
use std::sync::{Condvar, Mutex};
use std::time::Duration;
use time::macros::offset;
use time::{Duration as TDuration, OffsetDateTime, UtcOffset};

/// The scenarios the `/mock` page offers: the name in `POST /mock/scenario/<name>`, and the
/// example file it plays.
pub const SCENARIOS: [(&str, &str); 6] = [
    ("silent", "scenario.silent"),
    ("engines-stopped", "scenario.engines-stopped"),
    ("connection-dropped", "scenario.connection-dropped"),
    ("slow", "scenario.slow"),
    ("silent.as-built", "scenario.silent.as-built"),
    ("engines-stopped.as-built", "scenario.engines-stopped.as-built"),
];

/// The name that ends any scenario.
pub const BACK_TO_NORMAL: &str = "back-to-normal";

/// Rung when anything a live status should carry at once changes (an alarm raised or
/// cleared, a connection to drop, the mock stopping).
#[derive(Default)]
pub struct Bell {
    rung: Mutex<u64>,
    cv: Condvar,
}

impl Bell {
    pub fn ring(&self) {
        let mut n = self.rung.lock().unwrap_or_else(|e| e.into_inner());
        *n += 1;
        self.cv.notify_all();
    }

    pub fn rung(&self) -> u64 {
        *self.rung.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Waits at most `wait` for a ring after `seen`; what it has rung up to.
    pub fn wait(&self, seen: u64, wait: Duration) -> u64 {
        let n = self.rung.lock().unwrap_or_else(|e| e.into_inner());
        let (n, _) = self.cv.wait_timeout_while(n, wait, |n| *n == seen).unwrap_or_else(|e| e.into_inner());
        *n
    }
}

/// What the mock does to connections.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Net {
    /// Every live status message is the status as it was this long before.
    pub ws_delay_ms: u64,
    /// Every answer (but the `/mock` page's) is held back this long.
    pub http_delay_ms: u64,
    /// Until then no connection is answered (but the `/mock` page's).
    pub refuse_until: Option<OffsetDateTime>,
    /// Raised to end every live status connection without a close frame.
    pub drop_count: u64,
}

struct Running {
    name: String,
    steps: Vec<Value>,
    /// The first step's message: what "normal" looks like in this file.
    normal: Value,
    started: OffsetDateTime,
    next: usize,
    what: Option<String>,
}

pub struct World {
    pub stations: Vec<StationSim>,
    pub net: Net,
    scenario: Option<Running>,
}

impl World {
    /// The stations of `stations.list`: the first at the example's offset (−05:00), the second
    /// an hour behind it, so the two are not the same.
    pub fn new(now: OffsetDateTime) -> World {
        let status = examples::get("status.on-air");
        let template = status["response"]["body"].clone();
        let ids: Vec<String> = examples::get("stations.list")["response"]["body"]["stations"]
            .as_array()
            .map(|a| a.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect())
            .unwrap_or_default();
        let offsets = [offset!(-5), offset!(-6)];
        let stations = ids
            .iter()
            .enumerate()
            .map(|(i, id)| {
                let offset = offsets.get(i).copied().unwrap_or(UtcOffset::UTC);
                StationSim::new(id, offset, template.clone(), now)
            })
            .collect();
        World { stations, net: Net::default(), scenario: None }
    }

    pub fn station(&mut self, id: &str) -> Option<&mut StationSim> {
        self.stations.iter_mut().find(|s| s.id == id)
    }

    pub fn station_ids(&self) -> Vec<String> {
        self.stations.iter().map(|s| s.id.clone()).collect()
    }

    /// Moves everything on to `now`: the scenario's steps that are due, in order (each at its
    /// own moment), then the stations. True when the alarms changed.
    pub fn advance(&mut self, now: OffsetDateTime) -> bool {
        let mut changed = false;
        loop {
            let Some(r) = &self.scenario else { break };
            let Some(step) = r.steps.get(r.next) else { break };
            let at = r.started + TDuration::milliseconds(step["at_ms"].as_i64().unwrap_or(0));
            if at > now {
                break;
            }
            let step = step.clone();
            for s in &mut self.stations {
                s.advance(at);
            }
            changed |= self.apply(&step, at);
        }
        for s in &mut self.stations {
            s.advance(now);
        }
        changed
    }

    /// Carries out one step at `at`. True when the alarms changed.
    fn apply(&mut self, step: &Value, at: OffsetDateTime) -> bool {
        let Some(r) = self.scenario.as_mut() else { return false };
        r.next += 1;
        r.what = step["what"].as_str().map(str::to_owned);
        let normal = r.normal.clone();
        if step["ws_drop"].as_bool() == Some(true) {
            self.net.drop_count += 1;
        }
        if let Some(ms) = step["refuse_connections_ms"].as_i64() {
            self.net.refuse_until = Some(at + TDuration::milliseconds(ms));
        }
        if let Some(ms) = step["ws_delay_ms"].as_u64() {
            self.net.ws_delay_ms = ms;
        }
        if let Some(ms) = step["http_delay_ms"].as_u64() {
            self.net.http_delay_ms = ms;
        }
        let Some(msg) = step.get("ws_message").filter(|m| m.is_object()) else { return false };
        let Some(st) = self.stations.first_mut() else { return false };
        let differs = |k: &str| (msg[k] != normal[k]).then(|| msg[k].clone());
        st.over.outputs = differs("outputs");
        st.over.engines = differs("engines");
        st.over.fallback_ready = differs("fallback_ready");
        let example_title = normal["now"]["title"].as_str().map(str::to_owned);
        let title = st.title_on_air(at);
        let alarms: Vec<Value> = differs("alarms")
            .and_then(|a| a.as_array().cloned())
            .unwrap_or_default()
            .into_iter()
            .map(|mut a| {
                a["raised"] = json!(time_text(floor_ms(at, 100)));
                if let (Some(from), Some(to)) = (&example_title, &title) {
                    for k in ["text", "happened", "doing", "todo"] {
                        if let Some(s) = a[k].as_str() {
                            a[k] = json!(s.replace(from.as_str(), to));
                        }
                    }
                }
                a
            })
            .collect();
        st.set_alarms(alarms, at)
    }

    /// Ends any scenario at `now`: the stations are their own again, and the connection is
    /// normal. True when the alarms changed.
    pub fn back_to_normal(&mut self, now: OffsetDateTime) -> bool {
        let mut changed = self.advance(now);
        self.scenario = None;
        self.net = Net { drop_count: self.net.drop_count, ..Net::default() };
        for s in &mut self.stations {
            s.over = Default::default();
            changed |= s.set_alarms(Vec::new(), now);
        }
        changed
    }

    /// Starts scenario `name` (a name of [`SCENARIOS`]) at `now`, after ending any other.
    /// None: no such scenario. Else whether the alarms changed.
    pub fn start(&mut self, name: &str, now: OffsetDateTime) -> Option<bool> {
        let (_, file) = SCENARIOS.iter().find(|(n, _)| *n == name)?;
        let scenario = examples::get(file);
        let steps: Vec<Value> = scenario["steps"].as_array().cloned().unwrap_or_default();
        // What each step changes is measured against the normal status (an as-built file has
        // only its trouble step).
        let normal = examples::get("status.on-air")["response"]["body"].clone();
        let mut changed = self.back_to_normal(now);
        self.scenario = Some(Running { name: name.to_owned(), steps, normal, started: now, next: 0, what: None });
        changed |= self.advance(now);
        Some(changed)
    }

    /// Whether connections are being refused at `now`.
    pub fn refusing(&self, now: OffsetDateTime) -> bool {
        self.net.refuse_until.is_some_and(|until| now < until)
    }

    /// What the `/mock` page shows.
    pub fn state_json(&self, now: OffsetDateTime) -> Value {
        let (name, what, seconds, done) = match &self.scenario {
            Some(r) => (Some(r.name.clone()), r.what.clone(), Some((now - r.started).whole_seconds()), r.next >= r.steps.len()),
            None => (None, None, None, false),
        };
        json!({
            "scenario": name,
            "step": what,
            "seconds": seconds,
            "finished": done,
            "refusing_connections": self.refusing(now),
            "refusing_for_seconds": self.net.refuse_until.map(|u| (u - now).whole_seconds().max(0)),
            "ws_delay_ms": self.net.ws_delay_ms,
            "http_delay_ms": self.net.http_delay_ms,
        })
    }

    /// `POST …/commands` for station `index`: read and checked, answered from memory when its
    /// request id was answered in the last 10 minutes, else carried out; audited either way.
    pub fn command(&mut self, index: usize, body: &[u8], now: OffsetDateTime) -> (u16, Value) {
        self.advance(now);
        let Some(st) = self.stations.get_mut(index) else { return (404, json!({"error": "no such station"})) };
        let audit = |st: &mut StationSim, req: &command::Request, name: Option<&str>, args: Value, outcome: Result<(&Done, bool), &str>| {
            let mut line = json!({
                "time": time_text(now),
                "station": st.id,
                "who": req.who.chars().take(command::TEXT_MAX_CHARS).collect::<String>(),
                "source": if req.source == "page" { "page" } else { "api" },
                "command": name,
                "args": args,
                "reason": req.reason.chars().take(command::TEXT_MAX_CHARS).collect::<String>(),
                "request_id": req.request_id,
            });
            match outcome {
                Ok((done, duplicate)) => {
                    line["result"] = json!(if duplicate { "duplicate" } else { "done" });
                    line["from_block"] = json!(done.from_block);
                    line["detail"] = json!(done.detail);
                }
                Err(e) => {
                    line["result"] = json!("refused");
                    line["error"] = json!(e);
                }
            }
            st.push_audit(line);
        };
        let req = match command::parse(body) {
            Ok(r) => r,
            Err(not) => {
                let NotACommand { request, command, why } = *not;
                let args = if command.is_some() { request.command.args() } else { json!({}) };
                audit(st, &request, command, args, Err(&why));
                return (400, json!({"error": why}));
            }
        };
        let name = Some(req.command.name());
        let args = req.command.args();
        if let Some(first) = req.request_id.as_deref().and_then(|id| st.remembered(id, now)) {
            let again = first.map(|d| Done { duplicate: true, ..d });
            match &again {
                Ok(done) => audit(st, &req, name, args, Ok((done, true))),
                Err((_, e)) => audit(st, &req, name, args, Err(&format!("duplicate of an earlier request: {e}"))),
            }
            return answer(again);
        }
        let result = st.carry_out(&req.command, now);
        if let Some(id) = &req.request_id {
            st.remember(id, now, result.clone());
        }
        match &result {
            Ok(done) => audit(st, &req, name, args, Ok((done, false))),
            Err((_, e)) => audit(st, &req, name, args, Err(e)),
        }
        answer(result)
    }
}

fn answer(r: Result<Done, Refusal>) -> (u16, Value) {
    match r {
        Ok(done) => (200, done.to_json()),
        Err((status, why)) => (status, json!({"error": why})),
    }
}
