//! The pretend station's logs. Each day is made of hours cut from the example log
//! (`log.get`): an hour like the example's 3 pm hour (its items at their own minutes, with the
//! fill before the next hour) and an hour like its 4 pm hour, taking turns (odd hours, even
//! hours). The gaps the example leaves (it is "shortened to nine items") are filled with a
//! fixed rotation of pretend songs, spots and liners, so the station always has something on
//! air. In the example's own hours the example's item ids are kept; in other hours they get
//! the hour added (`s0412-09`), so ids stay unique in the day.
//!
//! Everything here is a pure function of the date and the station's offset: the same day is
//! the same every time it is made.

use crate::examples;
use serde_json::Value;
use std::sync::OnceLock;
use time::format_description::well_known::Rfc3339;
use time::{Date, Duration as TDuration, OffsetDateTime, PrimitiveDateTime, Time, UtcOffset};

/// One item of a day: a log item (placed or dropped) or fill.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub item_id: String,
    pub log_date: Date,
    /// The log's kind (`song`, `id`, …), or `fill`.
    pub kind: String,
    pub title: Option<String>,
    pub artist: Option<String>,
    /// The time the log writes (the station's offset).
    pub time: OffsetDateTime,
    /// `hard`, `soft` or `none`.
    pub timing: String,
    /// Where it plays: start and end. None: not placed (dropped).
    pub planned: Option<(OffsetDateTime, OffsetDateTime)>,
    /// `as_scheduled`, `cut`, `stand_in` (None when not placed).
    pub outcome: Option<String>,
    /// Why it will not play (None when placed).
    pub dropped: Option<String>,
    /// Fill Aired adds before a timed item.
    pub fill: bool,
    /// The audio file, under the audio folder.
    pub path: String,
    /// Cut short by a command (it ends at its planned end, which the command moved).
    pub cut: bool,
    /// Its row of what aired is written.
    pub recorded: bool,
    /// Milliseconds of it that the main output did not take from an engine, by cause.
    pub fallback_ms: i64,
    pub silence_ms: i64,
    pub stopped_ms: i64,
}

impl Entry {
    pub fn start(&self) -> Option<OffsetDateTime> {
        self.planned.map(|p| p.0)
    }

    pub fn end(&self) -> Option<OffsetDateTime> {
        self.planned.map(|p| p.1)
    }

    /// `title`, for sentences: ` (Blue Sky Morning)`, or nothing.
    pub fn title_in_brackets(&self) -> String {
        self.title.as_ref().map(|t| format!(" ({t})")).unwrap_or_default()
    }
}

/// One day's log as published, and the fill the timeline adds.
#[derive(Debug, Clone)]
pub struct DayPlan {
    pub date: Date,
    pub version: u32,
    pub from_block: u64,
    /// Log order.
    pub items: Vec<Entry>,
    pub fill: Vec<Entry>,
}

/// An item of the example's hours, relative to the start of its hour.
#[derive(Debug, Clone)]
struct TemplateItem {
    id: String,
    kind: String,
    title: Option<String>,
    artist: Option<String>,
    time_s: i64,
    timing: String,
    planned: Option<(i64, i64)>,
    outcome: Option<String>,
    dropped: Option<String>,
    fill: bool,
}

/// The example's hours: (hour of the day, its items).
fn templates() -> &'static Vec<(u8, Vec<TemplateItem>)> {
    static T: OnceLock<Vec<(u8, Vec<TemplateItem>)>> = OnceLock::new();
    T.get_or_init(|| {
        let log = examples::get("log.get");
        let body = &log["response"]["body"];
        let mut hours: Vec<(u8, Vec<TemplateItem>)> = Vec::new();
        let mut add = |at: OffsetDateTime, item: TemplateItem| {
            let h = at.hour();
            match hours.iter_mut().find(|(x, _)| *x == h) {
                Some((_, v)) => v.push(item),
                None => hours.push((h, vec![item])),
            }
        };
        let rel = |hour_of: OffsetDateTime, t: OffsetDateTime| -> i64 {
            let start = hour_of.replace_minute(0).and_then(|t| t.replace_second(0)).and_then(|t| t.replace_nanosecond(0)).unwrap_or(hour_of);
            (t - start).whole_seconds()
        };
        for i in body["items"].as_array().into_iter().flatten() {
            let Some(time) = parse_time(&i["time"]) else { continue };
            let planned = match (parse_time(&i["planned_start"]), parse_time(&i["planned_end"])) {
                (Some(s), Some(e)) => Some((rel(time, s), rel(time, e))),
                _ => None,
            };
            add(
                time,
                TemplateItem {
                    id: text(&i["item_id"]).unwrap_or_default(),
                    kind: text(&i["kind"]).unwrap_or_default(),
                    title: text(&i["title"]),
                    artist: text(&i["artist"]),
                    time_s: rel(time, time),
                    timing: text(&i["timing"]).unwrap_or_else(|| "none".into()),
                    planned,
                    outcome: text(&i["outcome"]),
                    dropped: text(&i["dropped"]),
                    fill: false,
                },
            );
        }
        for f in body["fill"].as_array().into_iter().flatten() {
            let (Some(s), Some(e)) = (parse_time(&f["planned_start"]), parse_time(&f["planned_end"])) else { continue };
            add(
                s,
                TemplateItem {
                    id: text(&f["item_id"]).unwrap_or_default(),
                    kind: "fill".into(),
                    title: None,
                    artist: None,
                    time_s: rel(s, s),
                    timing: "none".into(),
                    planned: Some((rel(s, s), rel(s, e))),
                    outcome: Some("fill".into()),
                    dropped: None,
                    fill: true,
                },
            );
        }
        hours.sort_by_key(|(h, _)| *h);
        hours
    })
}

fn parse_time(v: &Value) -> Option<OffsetDateTime> {
    v.as_str().and_then(|s| OffsetDateTime::parse(s, &Rfc3339).ok())
}

fn text(v: &Value) -> Option<String> {
    v.as_str().map(str::to_owned)
}

/// The pretend audio the gaps are filled with, in turn: kind, title, artist, seconds.
const ROTATION: [(&str, &str, Option<&str>, i64); 13] = [
    ("song", "Paper Lanterns", Some("The Quiet Engines"), 214),
    ("song", "Northbound", Some("Ada Vale"), 247),
    ("liner", "More music, less talk", None, 8),
    ("song", "Salt and Cedar", Some("The Harbour Lights"), 198),
    ("spot", "Hillside Bakery", None, 30),
    ("spot", "City Library", None, 30),
    ("song", "Harbour Town", Some("Marta Reyes"), 226),
    ("song", "Late Bus Home", Some("Juniper Row"), 231),
    ("imaging", "Station promo", None, 15),
    ("song", "Copper Sky", Some("Ada Vale"), 205),
    ("song", "Small Hours", Some("The Quiet Engines"), 252),
    ("id", "Station ID", None, 6),
    ("song", "Long Way Round", Some("Marta Reyes"), 219),
];

/// A gap shorter than this at the end is added to the item before it.
const STRETCH_BELOW_S: i64 = 20;

fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_owned()
}

/// The audio file `log.get.v2` gives the example's item `id`, if it has one.
fn example_audio(id: &str) -> Option<String> {
    static A: OnceLock<Vec<(String, String)>> = OnceLock::new();
    A.get_or_init(|| {
        let v2 = examples::get("log.get.v2");
        v2["response"]["body"]["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|i| Some((text(&i["item_id"])?, text(&i["audio"])?)))
            .collect()
    })
    .iter()
    .find(|(i, _)| i == id)
    .map(|(_, a)| a.clone())
}

fn path_for(kind: &str, title: Option<&str>, artist: Option<&str>) -> String {
    let t = slug(title.unwrap_or(kind));
    match kind {
        "song" => format!("music/{}/{t}.wav", slug(artist.unwrap_or("unknown"))),
        "id" => format!("ids/{t}.wav"),
        "spot" => format!("spots/{t}.wav"),
        "fill" => "fill/bed-3.wav".to_owned(),
        _ => format!("imaging/{t}.wav"),
    }
}

/// The id of a template item in hour `h` (`hour_of_example`: the example's own hour, whose ids
/// are kept as they are).
fn id_in_hour(id: &str, h: u8, hour_of_example: u8) -> String {
    if h == hour_of_example {
        return id.to_owned();
    }
    match id.split_once('+') {
        Some((base, rest)) => format!("{base}-{h:02}+{rest}"),
        None => format!("{id}-{h:02}"),
    }
}

/// The day's log of `date` for a station at `offset`, at `version` in force from `from_block`.
pub fn day_plan(date: Date, offset: UtcOffset, version: u32, from_block: u64) -> DayPlan {
    let mut items = Vec::new();
    let mut fill = Vec::new();
    let hours = templates();
    for h in 0..24u8 {
        let Some((example_hour, template)) = hours.iter().find(|(x, _)| x % 2 == h % 2).or(hours.first()) else { continue };
        let hour_start = PrimitiveDateTime::new(date, Time::from_hms(h, 0, 0).unwrap_or(Time::MIDNIGHT)).assume_offset(offset);
        let at = |s: i64| hour_start + TDuration::seconds(s);
        let mut occupied: Vec<(i64, i64)> = Vec::new();
        for t in template {
            let e = Entry {
                item_id: id_in_hour(&t.id, h, *example_hour),
                log_date: date,
                kind: t.kind.clone(),
                title: t.title.clone(),
                artist: t.artist.clone(),
                time: at(t.time_s),
                timing: t.timing.clone(),
                planned: t.planned.map(|(s, e)| (at(s), at(e))),
                outcome: t.outcome.clone(),
                dropped: t.dropped.clone(),
                fill: t.fill,
                path: example_audio(&t.id).unwrap_or_else(|| path_for(&t.kind, t.title.as_deref(), t.artist.as_deref())),
                cut: false,
                recorded: false,
                fallback_ms: 0,
                silence_ms: 0,
                stopped_ms: 0,
            };
            if let Some(p) = t.planned {
                occupied.push(p);
            }
            if t.fill {
                fill.push(e);
            } else {
                items.push(e);
            }
        }
        occupied.sort_unstable();
        let mut turn = usize::from(h) * 5 + usize::from(date.ordinal());
        let mut counter = 0u32;
        let mut cursor = 0i64;
        let mut gaps = Vec::new();
        for (s, e) in &occupied {
            if *s > cursor {
                gaps.push((cursor, *s));
            }
            cursor = cursor.max(*e);
        }
        if cursor < 3600 {
            gaps.push((cursor, 3600));
        }
        for (from, to) in gaps {
            let first_of_gap = items.len();
            let mut t = from;
            while t < to {
                let rest = to - t;
                let (kind, title, artist, len) = ROTATION[turn % ROTATION.len()];
                turn += 1;
                let len = if len <= rest {
                    len
                } else if rest < STRETCH_BELOW_S && items.len() > first_of_gap {
                    // Too short for anything: the item before runs on to the gap's end.
                    if let Some(last) = items.last_mut() {
                        if let Some((s, _)) = last.planned {
                            last.planned = Some((s, at(to)));
                        }
                    }
                    break;
                } else {
                    rest
                };
                counter += 1;
                items.push(Entry {
                    item_id: format!("g{h:02}{counter:02}"),
                    log_date: date,
                    kind: kind.to_owned(),
                    title: Some(title.to_owned()),
                    artist: artist.map(str::to_owned),
                    time: at(t),
                    timing: "none".into(),
                    planned: Some((at(t), at(t + len))),
                    outcome: Some("as_scheduled".into()),
                    dropped: None,
                    fill: false,
                    path: path_for(kind, Some(title), artist),
                    cut: false,
                    recorded: false,
                    fallback_ms: 0,
                    silence_ms: 0,
                    stopped_ms: 0,
                });
                t += len;
            }
        }
    }
    items.sort_by_key(|e| e.start().unwrap_or(e.time));
    DayPlan { date, version, from_block, items, fill }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::{date, offset};

    /// Every second of the day is covered by exactly one placed item or fill, in order.
    #[test]
    fn a_day_is_covered_without_gaps_or_overlaps() {
        let plan = day_plan(date!(2026 - 12 - 11), offset!(-5), 3, 0);
        let mut placed: Vec<(OffsetDateTime, OffsetDateTime)> = plan.items.iter().chain(&plan.fill).filter_map(|e| e.planned).collect();
        placed.sort();
        let day_start = date!(2026 - 12 - 11).midnight().assume_offset(offset!(-5));
        assert_eq!(placed[0].0, day_start);
        assert_eq!(placed.last().map(|p| p.1), Some(day_start + TDuration::days(1)));
        for w in placed.windows(2) {
            assert_eq!(w[0].1, w[1].0, "{w:?}");
            assert!(w[0].0 < w[0].1);
        }
        let mut ids: Vec<&str> = plan.items.iter().chain(&plan.fill).map(|e| e.item_id.as_str()).collect();
        let n = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), n, "item ids are unique in the day");
    }

    /// The example's hours keep the example's ids and times.
    #[test]
    fn the_example_hours_are_the_examples() {
        let plan = day_plan(date!(2026 - 12 - 11), offset!(-5), 3, 0);
        let s0412 = plan.items.iter().find(|e| e.item_id == "s0412").expect("s0412");
        assert_eq!(s0412.title.as_deref(), Some("Blue Sky Morning"));
        assert_eq!(s0412.start().map(|t| t.format(&Rfc3339).unwrap_or_default()).as_deref(), Some("2026-12-11T15:12:15-05:00"));
        assert!(plan.items.iter().any(|e| e.item_id == "s0412-09"));
        assert!(plan.fill.iter().any(|e| e.item_id == "w0458+fill1"));
        assert!(plan.fill.iter().any(|e| e.item_id == "w0458-09+fill1"));
        let n0500 = plan.items.iter().find(|e| e.item_id == "n0500").expect("n0500");
        assert_eq!(n0500.timing, "hard");
    }
}
