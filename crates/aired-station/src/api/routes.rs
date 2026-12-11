//! The station routes: `/api/v1/system`, `/api/v1/stations` and `/api/v1/stations/{id}/{status,
//! log, aired, alarms, audit, commands, events}`, and the commands' bodies.

use super::auth::origin_allowed;
use super::history::{aired_reply, tail_lines};
use super::http::{Body, HttpRequest, Reply, query};
use super::{Backend, Principal, Shared, TAIL_LINES};
use crate::access::{self, Gate};
use crate::alarms::ALARMS_FILE;
use crate::commands::{self, AuditEntry, AuditResult, Command, CommandError, Request, date_text, parse_date, source_of, valid_item_id};
use crate::status::{Status, alarm_json};
use serde::Deserialize;
use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use time::format_description::well_known::Rfc3339;
use time::{Date, OffsetDateTime};

fn date_param(req: &HttpRequest) -> Result<Date, Reply> {
    let q = query(req, &["date"]).ok_or_else(|| Reply::error(400, "the only query parameter here is date=YYYY-MM-DD"))?;
    q.get("date")
        .and_then(|d| parse_date(d))
        .ok_or_else(|| Reply::error(400, "date must be a date such as 2026-12-31 (date=YYYY-MM-DD)"))
}

const STATION_ROUTES: [&str; 7] = ["status", "log", "aired", "alarms", "audit", "commands", "events"];

/// Answers a station route (the key was checked already: it is `who`'s; `segments` is the
/// path split at `/`, so the first is empty). None: not a station route.
pub(super) fn station_routes(req: &HttpRequest, segments: &[&str], shared: &Shared, who: Principal) -> Option<Reply> {
    let backend = &*shared.backend;
    let reply = match segments[..] {
        ["", "api", "v1", "system"] => {
            if req.method != "GET" {
                return Some(method_not_allowed("GET"));
            }
            if query(req, &[]).is_none() {
                return Some(Reply::error(400, "system takes no query parameters"));
            }
            system_reply(backend)
        }
        ["", "api", "v1", "stations"] => {
            if req.method != "GET" {
                return Some(method_not_allowed("GET"));
            }
            Reply::ok(json!({"stations": backend.station_ids()}))
        }
        ["", "api", "v1", "stations", id, what] if STATION_ROUTES.contains(&what) => {
            let want = if what == "commands" { "POST" } else { "GET" };
            if req.method != want {
                return Some(method_not_allowed(want));
            }
            let Some(state) = Some(id).filter(|id| aired_log::valid_station_id(id)).and_then(|id| backend.state_dir(id)) else {
                return Some(Reply::error(404, "no such station"));
            };
            match what {
                "status" => status_reply(backend.status(id)),
                "log" => match date_param(req) {
                    Ok(date) => backend.log(id, date).map_or_else(|(code, why)| Reply::error(code, why), Reply::ok),
                    Err(r) => r,
                },
                // With no date: the station's current log date (commands::current_log_date,
                // the rule a reload without a date follows), not the client's clock.
                "aired" => match query(req, &["date"]).map(|q| q.contains_key("date")) {
                    Some(false) => match commands::current_log_date(&state, OffsetDateTime::now_utc()) {
                        Some(date) => aired_reply(&state, date),
                        None => Reply::error(404, "no log has been published for this station yet, so there is no record of what aired"),
                    },
                    _ => match date_param(req) {
                        Ok(date) => aired_reply(&state, date),
                        Err(r) => r,
                    },
                },
                "alarms" => alarms_reply(req, backend, id, &state),
                "events" => events_reply(req, shared, id),
                "audit" => match query(req, &[]) {
                    Some(_) => Reply::ok(json!({"audit": tail_lines(&commands::audit_path(&state), TAIL_LINES)})),
                    None => Reply::error(400, "audit takes no query parameters"),
                },
                _ => command_reply(req, backend, id, &state, who),
            }
        }
        _ => return None,
    };
    Some(reply)
}

/// What this installation is: `{"version", "os", "setup_needed", "stations", "data_dir",
/// "run_mode"}`.
fn system_reply(backend: &dyn Backend) -> Reply {
    let stations = backend.station_ids();
    let system = backend.system();
    Reply::ok(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "os": std::env::consts::OS,
        "setup_needed": stations.is_empty(),
        "stations": stations,
        "data_dir": system.data_dir.map(|d| d.display().to_string()),
        "run_mode": system.run_mode.name(),
    }))
}

/// A live status request: checked (the token was already), then to be upgraded. Its `Origin`,
/// when sent, must be `http://` and the request's own `Host` (a page of another site cannot
/// open it); it must ask for WebSocket version 13 with a key.
fn events_reply(req: &HttpRequest, shared: &Shared, id: &str) -> Reply {
    if query(req, &["token"]).is_none() {
        return Reply::error(400, "the only query parameter here is token=<the API token>");
    }
    if let Some(origin) = req.header("Origin") {
        if !origin_allowed(origin, req.header("Host"), &shared.hosts, shared.port, shared.any_ip) {
            return Reply::error(403, "the live status opens only from the status page of this PC (the Origin header)");
        }
    }
    let has = |name: &str, word: &str| {
        req.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case(name)).flat_map(|(_, v)| v.split(',')).any(|w| w.trim().eq_ignore_ascii_case(word))
    };
    if !has("Upgrade", "websocket") || !has("Connection", "upgrade") || req.header("Sec-WebSocket-Version") != Some("13") {
        return Reply(Body::Json {
            status: 426,
            body: json!({"error": "this route is the live status: open it as a WebSocket (version 13)"}),
            extra: vec![("Upgrade", "websocket"), ("Sec-WebSocket-Version", "13")],
        });
    }
    let key = req.header("Sec-WebSocket-Key").unwrap_or("");
    let key_ok = key.len() == 24 && key.ends_with("==") && key[..22].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/');
    if !key_ok {
        return Reply::error(400, "the Sec-WebSocket-Key is missing or not 16 bytes in base64");
    }
    Reply(Body::Upgrade { station: id.to_owned(), accept: tungstenite::handshake::derive_accept_key(key.as_bytes()) })
}

/// A status older than this is not served as current.
pub const STATUS_MAX_AGE_MS: i64 = 3_000;

/// The latest status with its age (`age_ms`), or 503 when there is none or it is over 3 s old
/// (its producer is stuck).
fn status_reply(status: Option<Arc<Status>>) -> Reply {
    let Some(s) = status else { return Reply::error(503, "the status is not ready yet; try again in a moment") };
    let age_ms = i64::try_from((OffsetDateTime::now_utc() - s.time).whole_milliseconds()).unwrap_or(i64::MAX);
    if age_ms > STATUS_MAX_AGE_MS {
        return Reply::error(503, format!("status not available: the newest is {} s old", age_ms / 1000));
    }
    let mut body = s.to_json();
    body["age_ms"] = json!(age_ms.max(0));
    Reply::ok(body)
}

pub(super) fn method_not_allowed(allow: &'static str) -> Reply {
    Reply(Body::Json { status: 405, body: json!({"error": format!("this route answers {allow} only")}), extra: vec![("Allow", allow)] })
}

fn alarms_reply(req: &HttpRequest, backend: &dyn Backend, id: &str, state: &Path) -> Reply {
    let Some(q) = query(req, &["history"]) else { return Reply::error(400, "the only query parameter here is history=1") };
    match q.get("history").map(String::as_str) {
        None => match backend.alarms(id) {
            Some(a) => Reply::ok(json!({"alarms": a.iter().map(alarm_json).collect::<Vec<_>>()})),
            None => Reply::error(404, "no such station"),
        },
        Some("1") => Reply::ok(json!({"history": tail_lines(&state.join(ALARMS_FILE), TAIL_LINES)})),
        Some(_) => Reply::error(400, "history must be 1"),
    }
}

/// A command's body.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommandBody {
    command: String,
    /// `play_now`: the item to play. `skip`: optional, with `log_date`: the item meant.
    #[serde(default)]
    item_id: Option<String>,
    #[serde(default)]
    log_date: Option<String>,
    #[serde(default)]
    date: Option<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    who: Option<String>,
    #[serde(default)]
    request_id: Option<String>,
    /// `page` from the status page, `cli`, `mcp`; `api` (the default) for anything else.
    #[serde(default)]
    source: Option<String>,
}

/// Why a body is not a command: its name for the audit (if it got that far) and why.
struct NotACommand {
    command: Option<&'static str>,
    why: String,
}

/// The command a body asks for, as a request from `principal` through the API; or why it is
/// not one, with what of the request could be read (for its audit line). The body cannot say
/// who confirmed it (an unknown field is refused).
fn parse_command(body: &[u8], principal: Principal) -> Result<Request, (Request, NotACommand)> {
    let b: CommandBody = match serde_json::from_slice(body) {
        Ok(b) => b,
        Err(e) => {
            let empty = Request {
                command: Command::Skip,
                who: String::new(),
                source: "api".into(),
                reason: String::new(),
                request_id: None,
                principal,
                confirmed_by: None,
            };
            return Err((empty, NotACommand { command: None, why: format!("the body is not a command: {e}") }));
        }
    };
    let mut req = Request {
        command: Command::Skip,
        who: b.who.clone().unwrap_or_else(|| "unnamed".to_owned()),
        source: source_of(b.source.as_deref()).to_owned(),
        reason: b.reason.clone().unwrap_or_default(),
        request_id: b.request_id.clone(),
        principal,
        confirmed_by: None,
    };
    let fail = |req: &Request, name: Option<&'static str>, why: String| Err((req.clone(), NotACommand { command: name, why }));
    let date = |v: &Option<String>| v.as_deref().and_then(parse_date);
    req.command = match b.command.as_str() {
        // With an item: skipped only if that item is the one on air when the skip lands.
        "skip" => match (&b.item_id, &b.log_date) {
            (None, None) => Command::Skip,
            (Some(id), Some(_)) => {
                if !valid_item_id(id) {
                    return fail(&req, Some("skip"), "item_id must be 1 to 96 letters, digits, '_', '-' or '+'".to_owned());
                }
                let Some(log_date) = date(&b.log_date) else {
                    return fail(&req, Some("skip"), "log_date must be a date such as 2026-12-31".to_owned());
                };
                Command::SkipItem { item_id: id.clone(), log_date }
            }
            _ => return fail(&req, Some("skip"), "a skip that names its item needs both item_id and log_date".to_owned()),
        },
        "stop" => Command::Stop,
        "resume" => Command::Resume,
        "play_now" => {
            let id = b.item_id.clone().unwrap_or_default();
            if !valid_item_id(&id) {
                return fail(&req, Some("play_now"), "item_id must be 1 to 96 letters, digits, '_', '-' or '+'".to_owned());
            }
            let Some(log_date) = date(&b.log_date) else {
                return fail(&req, Some("play_now"), "log_date must be a date such as 2026-12-31".to_owned());
            };
            Command::PlayNow { item_id: id, log_date }
        }
        // No date: the station's current log date, decided when it is carried out.
        "reload_log" => match (&b.date, date(&b.date)) {
            (None, _) => Command::ReloadLog { date: None },
            (Some(_), Some(date)) => Command::ReloadLog { date: Some(date) },
            (Some(_), None) => return fail(&req, Some("reload_log"), "date must be a date such as 2026-12-31".to_owned()),
        },
        _ => return fail(&req, None, "command must be one of skip, stop, resume, play_now, reload_log".to_owned()),
    };
    Ok(req)
}

fn command_reply(req: &HttpRequest, backend: &dyn Backend, id: &str, state: &Path, who: Principal) -> Reply {
    if query(req, &[]).is_none() {
        return Reply::error(400, "commands take no query parameters");
    }
    let audit_refusal = |r: &Request, command: Option<&'static str>, result: AuditResult| {
        let entry = AuditEntry {
            station: id,
            command,
            args: if command.is_some() { r.command.args() } else { json!({}) },
            who: &r.who,
            source: source_of(Some(&r.source)),
            reason: &r.reason,
            request_id: r.request_id.as_deref(),
            principal: r.principal,
            confirmed_by: r.confirmed_by.as_deref(),
            result,
        };
        let _ = commands::write_audit(state, &entry);
    };
    let refuse = |r: &Request, command: Option<&'static str>, why: String| {
        audit_refusal(r, command, AuditResult::Refused(why.clone()));
        Reply::error(400, why)
    };
    let request = match parse_command(&req.body, who) {
        Ok(r) => r,
        Err((r, not)) => return refuse(&r, not.command, not.why),
    };
    let refuse_code = |r: &Request, code: &'static str, words: String| {
        audit_refusal(r, Some(r.command.name()), AuditResult::RefusedCode { code, error: words.clone() });
        Reply::refused(403, code, words)
    };
    match commands::check_request(&request) {
        Ok(()) => {}
        Err(e @ CommandError::NeverForAssistant) => return refuse_code(&request, access::NEVER_FOR_ASSISTANT, e.to_string()),
        Err(e) => return refuse(&request, Some(request.command.name()), e.to_string()),
    }
    // Who may send it: the one place every command is checked against its key.
    match access::gate(&request, backend.access(id).as_deref()) {
        Gate::Go => {}
        Gate::Refuse { status, code, words } => {
            audit_refusal(&request, Some(request.command.name()), AuditResult::RefusedCode { code, error: words.clone() });
            return Reply::refused(status, code, words);
        }
        // Audited here, so no step is missed: 202 (waiting for a person) as asked, 429 (too
        // many asks) as refused. Any other status is a fault in the gate: nothing was done,
        // and a 200 must never look like a command carried out.
        Gate::Answer { status: 202, body } => {
            audit_refusal(&request, Some(request.command.name()), AuditResult::Asked);
            return Reply::json(202, body);
        }
        Gate::Answer { status: 429, body } => {
            let why = body.get("error").and_then(|e| e.as_str()).unwrap_or("too many requests are waiting for a person").to_owned();
            audit_refusal(&request, Some(request.command.name()), AuditResult::Refused(why));
            return Reply::json(429, body);
        }
        Gate::Answer { status, .. } => {
            let why = format!("not carried out: the access check gave an answer it may not give ({status})");
            audit_refusal(&request, Some(request.command.name()), AuditResult::Refused(why.clone()));
            debug_assert!(false, "{why}");
            return Reply::error(500, why);
        }
    }
    match backend.command(id, request) {
        Ok(done) => Reply::ok(json!({
            "from_block": done.from_block,
            "heard_at": done.heard_at.format(&Rfc3339).unwrap_or_default(),
            "detail": done.detail,
            "duplicate": done.duplicate,
            "unchanged": done.unchanged,
            "date": done.date.map(date_text),
        })),
        Err(e) => {
            let status = match e {
                CommandError::NothingPlaying | CommandError::AlreadyStopped | CommandError::NotStopped | CommandError::NotOnAir(_) => 409,
                CommandError::UnknownItem(_) | CommandError::NoSuchLog => 404,
                CommandError::InvalidLog(_) => 422,
                CommandError::BadRequest(_) => 400,
                CommandError::NoAnswer => 503,
                CommandError::NeverForAssistant => return Reply::refused(403, access::NEVER_FOR_ASSISTANT, e.to_string()),
                CommandError::Io(_) => 500,
            };
            Reply::error(status, e.to_string())
        }
    }
}
