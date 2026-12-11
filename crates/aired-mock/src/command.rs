//! A command's body, read and checked exactly as `aired-station` reads and checks it (the same
//! fields, the same order of checks and the same sentences), so that the app meets the real
//! refusals here first.

use crate::station::Command;
use serde::Deserialize;
use time::Date;
use time::macros::format_description;

/// `who` and `reason` are at most this many characters.
pub const TEXT_MAX_CHARS: usize = 200;

/// A command's body.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommandBody {
    command: String,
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
    #[serde(default)]
    source: Option<String>,
}

/// One command as received.
#[derive(Debug, Clone)]
pub struct Request {
    pub command: Command,
    pub who: String,
    pub source: String,
    pub reason: String,
    pub request_id: Option<String>,
}

/// Why a body is not a command: what of it could be read (for the audit line), the command's
/// name if it got that far, and why.
pub struct NotACommand {
    pub request: Request,
    pub command: Option<&'static str>,
    pub why: String,
}

/// A date written exactly `YYYY-MM-DD`.
pub fn parse_date(text: &str) -> Option<Date> {
    let b = text.as_bytes();
    let shaped = b.len() == 10 && b[4] == b'-' && b[7] == b'-' && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit());
    if !shaped {
        return None;
    }
    Date::parse(text, format_description!("[year]-[month]-[day]")).ok()
}

/// `^[A-Za-z0-9_+-]{1,96}$`.
pub fn valid_item_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 96 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'+')
}

/// `^[A-Za-z0-9_+-]{1,64}$`.
pub fn valid_request_id(id: &str) -> bool {
    id.len() <= 64 && valid_item_id(id)
}

/// 1 to 32 of `a-z`, `0-9`, `-`.
pub fn valid_station_id(s: &str) -> bool {
    (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Reads a command's body, then checks it as written.
pub fn parse(body: &[u8]) -> Result<Request, Box<NotACommand>> {
    let b: CommandBody = match serde_json::from_slice(body) {
        Ok(b) => b,
        Err(e) => {
            let empty = Request { command: Command::Skip, who: String::new(), source: "api".into(), reason: String::new(), request_id: None };
            return Err(Box::new(NotACommand { request: empty, command: None, why: format!("the body is not a command: {e}") }));
        }
    };
    let mut req = Request {
        command: Command::Skip,
        who: b.who.clone().unwrap_or_else(|| "unnamed".to_owned()),
        source: b.source.clone().unwrap_or_else(|| "api".to_owned()),
        reason: b.reason.clone().unwrap_or_default(),
        request_id: b.request_id.clone(),
    };
    let fail = |req: &Request, name: Option<&'static str>, why: &str| Err(Box::new(NotACommand { request: req.clone(), command: name, why: why.to_owned() }));
    let date = |v: &Option<String>| v.as_deref().and_then(parse_date);
    req.command = match b.command.as_str() {
        "skip" => match (&b.item_id, &b.log_date) {
            (None, None) => Command::Skip,
            (Some(id), Some(_)) => {
                if !valid_item_id(id) {
                    return fail(&req, Some("skip"), "item_id must be 1 to 96 letters, digits, '_', '-' or '+'");
                }
                let Some(log_date) = date(&b.log_date) else { return fail(&req, Some("skip"), "log_date must be a date such as 2026-12-31") };
                Command::SkipItem { item_id: id.clone(), log_date }
            }
            _ => return fail(&req, Some("skip"), "a skip that names its item needs both item_id and log_date"),
        },
        "stop" => Command::Stop,
        "resume" => Command::Resume,
        "play_now" => {
            let id = b.item_id.clone().unwrap_or_default();
            if !valid_item_id(&id) {
                return fail(&req, Some("play_now"), "item_id must be 1 to 96 letters, digits, '_', '-' or '+'");
            }
            let Some(log_date) = date(&b.log_date) else { return fail(&req, Some("play_now"), "log_date must be a date such as 2026-12-31") };
            Command::PlayNow { item_id: id, log_date }
        }
        "reload_log" => match (&b.date, date(&b.date)) {
            (None, _) => Command::ReloadLog { date: None },
            (Some(_), Some(d)) => Command::ReloadLog { date: Some(d) },
            (Some(_), None) => return fail(&req, Some("reload_log"), "date must be a date such as 2026-12-31"),
        },
        _ => return fail(&req, None, "command must be one of skip, stop, resume, play_now, reload_log"),
    };
    if let Err(why) = check(&req) {
        let name = req.command.name();
        return Err(Box::new(NotACommand { request: req, command: Some(name), why }));
    }
    Ok(req)
}

fn check_text(field: &str, text: &str) -> Result<(), String> {
    let n = text.chars().count();
    if n == 0 || text.trim().is_empty() {
        return Err(format!("{field} is required (1 to {TEXT_MAX_CHARS} characters)"));
    }
    if n > TEXT_MAX_CHARS {
        return Err(format!("{field} is longer than {TEXT_MAX_CHARS} characters"));
    }
    if text.chars().any(char::is_control) {
        return Err(format!("{field} must not contain control characters (such as a line break)"));
    }
    Ok(())
}

/// `who` and `reason` 1 to 200 characters without control characters, `source` `page` or
/// `api`, and a request id of the right characters.
fn check(req: &Request) -> Result<(), String> {
    check_text("who", &req.who)?;
    check_text("reason", &req.reason)?;
    if !matches!(req.source.as_str(), "page" | "api") {
        let shown: String = req.source.chars().take(20).collect();
        return Err(format!("source must be page or api, not {shown:?}"));
    }
    if let Some(id) = &req.request_id {
        if !valid_request_id(id) {
            return Err("request_id must be 1 to 64 letters, digits, '_', '-' or '+'".to_owned());
        }
    }
    Ok(())
}
