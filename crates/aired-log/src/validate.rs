//! Rules a parsed log must satisfy.

use std::collections::HashSet;

use time::{Duration, Time};

use crate::format::{Item, Kind, Log, LogError, Timing};

/// The station id rule: 1 to 32 characters, each a lowercase ASCII letter, a digit or `-`.
/// Station ids name folders and files, so the rule also keeps them free of path characters.
pub fn valid_station_id(s: &str) -> bool {
    (1..=32).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn valid_id(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn escapes(path: &str) -> bool {
    let b = path.as_bytes();
    path.starts_with('/')
        || path.contains('\\')
        || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
        || path.split('/').any(|seg| seg == "..")
}

fn check_audio(item: &Item) -> Result<(), LogError> {
    let id = &item.id;
    match (item.kind == Kind::Command, item.audio.as_deref()) {
        (true, Some(_)) => Err(LogError::CommandHasAudio(id.clone())),
        (true, None) => Ok(()),
        (false, None | Some("")) => Err(LogError::AudioMissing(id.clone())),
        (false, Some(p)) if escapes(p) => Err(LogError::AudioPathEscapes(id.clone())),
        (false, Some(_)) => Ok(()),
    }
}

/// What a log needs, beyond being valid, to be played cleanly: its first item must be hard
/// (have a fixed time). That item anchors the day: without one the programme is timed from
/// "the first item of the oldest log the engines read", which moves as days pass, so what is
/// on air can shift (see `docs/engine/log-format.md`). A valid log that fails this is still
/// accepted and played; callers that take logs in (the supervisor) warn about it.
pub fn check_for_air(log: &Log) -> Result<(), LogError> {
    match log.items.first() {
        Some(first) if first.timing != Timing::Hard => Err(LogError::FirstItemNotHard),
        _ => Ok(()),
    }
}

pub(crate) fn validate(log: &Log) -> Result<(), LogError> {
    if !valid_station_id(&log.station) {
        return Err(LogError::BadStation(log.station.clone()));
    }
    if log.items.is_empty() {
        return Err(LogError::Empty);
    }
    // A local day lies within a day of its UTC day; anything further off is a typo (a wrong
    // day or month) that would silently merge into another day's timeline.
    let midnight = log.date.with_time(Time::MIDNIGHT).assume_utc();
    let window = (midnight - Duration::days(1))..(midnight + Duration::days(2));
    let mut seen = HashSet::new();
    let mut prev = None;
    let mut last_hard = None;
    for item in &log.items {
        if !valid_id(&item.id) {
            return Err(LogError::BadId(item.id.clone()));
        }
        if !seen.insert(item.id.as_str()) {
            return Err(LogError::DuplicateId(item.id.clone()));
        }
        check_audio(item)?;
        if item.hour.is_some_and(|h| h > 24) {
            return Err(LogError::BadHour(item.id.clone()));
        }
        if !window.contains(&item.time) {
            return Err(LogError::TimeOutsideDate(item.id.clone()));
        }
        if prev.is_some_and(|p| item.time < p) {
            return Err(LogError::OutOfOrder(item.id.clone()));
        }
        prev = Some(item.time);
        if item.timing == Timing::Hard {
            if last_hard == Some(item.time) {
                return Err(LogError::HardTimesCollide(item.id.clone()));
            }
            last_hard = Some(item.time);
        }
    }
    Ok(())
}
