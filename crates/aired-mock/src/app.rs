//! The routes contract v2 adds for the app that the mock carries out before any station does
//! ("mock only until the station has it"): `GET /api/v1/me`, `GET /api/v1/overview`, Plan 4's
//! `GET /api/v1/system`, and the body of `POST …/alarms/seen`. The station's own parts (the
//! headline, seen alarms, log versions) are in [`crate::station`].

use crate::clock::floor_ms;
use crate::command::TEXT_MAX_CHARS;
use crate::http::Shared;
use crate::station::time_text;
use crate::world::World;
use serde_json::{Value, json};
use time::OffsetDateTime;

/// The capabilities (contract section 4) the mock has built: only words whose every route and
/// field it carries out.
pub fn capabilities(app_served: bool) -> Vec<&'static str> {
    let mut c = vec!["overview", "alarm_seen", "log_versions"];
    if app_served {
        c.push("app_served");
    }
    c
}

/// `GET /api/v1/me` (`me.person-key`): the mock has one key, the person's, with every right.
/// It listens on 127.0.0.1 only, so every connection comes from this computer.
pub fn me(shared: &Shared) -> Value {
    let stations: Vec<Value> = shared
        .world_now()
        .stations
        .iter()
        .map(|s| json!({"id": s.id, "name": s.name(), "rights": ["look", "air", "log", "admin"]}))
        .collect();
    json!({
        "contract": 2,
        "kind": "person_key",
        "id": null,
        "name": "This computer",
        "pinned_simple": false,
        "this_pc": true,
        "stations": stations,
        "capabilities": capabilities(shared.app_dir.is_some()),
    })
}

/// `GET /api/v1/system` (`system.get`, Plan 4).
pub fn system(world: &World) -> Value {
    json!({
        "version": env!("CARGO_PKG_VERSION"),
        "os": std::env::consts::OS,
        "setup_needed": false,
        "stations": world.station_ids(),
        "data_dir": "(none: the mock keeps nothing on disk)",
        "run_mode": "by-hand",
    })
}

/// `GET /api/v1/overview` (`overview.get`) at `now`: one row per station, in order.
pub fn overview(world: &World, now: OffsetDateTime) -> Value {
    let t = floor_ms(now, 250);
    let age = i64::try_from((now - t).whole_milliseconds()).unwrap_or(0);
    let rows: Vec<Value> = world.stations.iter().map(|s| s.overview_row(t, age)).collect();
    json!({"time": time_text(now), "stations": rows})
}

/// The body of `POST …/alarms/seen`: `{"key": "<the alarm's key>", "who": "<optional>"}`.
/// The key, and who saw it ("unnamed" when left out, as for a command); else why not.
pub fn seen_body(body: &[u8]) -> Result<(String, String), String> {
    let shape = || "the body must be JSON: {\"key\": \"<the alarm's key>\", \"who\": \"<optional>\"}".to_owned();
    let v: Value = serde_json::from_slice(body).map_err(|_| shape())?;
    let o = v.as_object().ok_or_else(shape)?;
    if let Some(k) = o.keys().find(|k| *k != "key" && *k != "who") {
        return Err(format!("unknown field {k:?}: the body takes \"key\" and \"who\" only"));
    }
    let key = o.get("key").and_then(Value::as_str).filter(|k| !k.is_empty() && k.chars().count() <= TEXT_MAX_CHARS).ok_or_else(shape)?;
    let who = match o.get("who") {
        None | Some(Value::Null) => "unnamed".to_owned(),
        Some(Value::String(w)) if w.chars().count() <= TEXT_MAX_CHARS => {
            if w.trim().is_empty() { "unnamed".to_owned() } else { w.trim().to_owned() }
        }
        Some(_) => return Err(format!("who must be text of at most {TEXT_MAX_CHARS} characters")),
    };
    Ok((key.to_owned(), who))
}
