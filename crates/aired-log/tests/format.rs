use aired_log::{Kind, LogError, Segue, Timing, log_path, parse, to_json};
use std::path::Path;

fn item(id: &str, kind: &str, time: &str, extra: &str) -> String {
    let audio = if kind == "command" {
        String::new()
    } else {
        format!(r#""audio": "music/{id}.wav","#)
    };
    format!(r#"{{"id":"{id}","kind":"{kind}",{audio}"time":"{time}"{extra}}}"#)
}

fn log(items: &[String]) -> String {
    format!(
        r#"{{"aired_log":1,"station":"wxyz-fm","date":"2026-12-05","items":[{}]}}"#,
        items.join(",")
    )
}

#[test]
fn round_trips() {
    let kinds = [
        "song", "voice_track", "spot", "imaging", "liner", "id", "sweeper", "bed", "command",
    ];
    let items: Vec<String> = kinds
        .iter()
        .enumerate()
        .map(|(i, k)| {
            let t = format!("2026-12-05T10:{:02}:00.250-05:00", i);
            let extra = if *k == "command" {
                r#","command":"stop","timing":"hard","hour":10"#.to_string()
            } else {
                r#","timing":"soft","segue":"cut","droppable":true,"hour":10,"break_id":"b1","title":"T","artist":"A""#.to_string()
            };
            item(&format!("i{i}"), k, &t, &extra)
        })
        .collect();
    let l = parse(&log(&items)).unwrap();
    assert_eq!(l.items.len(), 9);
    assert_eq!(l.items[1].kind, Kind::VoiceTrack);
    assert_eq!(l.items[0].segue, Segue::Cut);
    assert_eq!(l.items[8].timing, Timing::Hard);
    assert_eq!(parse(&to_json(&l)).unwrap(), l);
    assert_eq!(l.fnv(), parse(&to_json(&l)).unwrap().fnv());
}

#[test]
fn defaults_apply() {
    let l = parse(&log(&[item("a", "song", "2026-12-05T10:00:00Z", "")])).unwrap();
    assert_eq!(l.items[0].segue, Segue::Cue);
    assert_eq!(l.items[0].timing, Timing::None);
    assert!(!l.items[0].droppable);
}

#[test]
fn time_requires_offset() {
    let r = parse(&log(&[item("a", "song", "2026-12-05T10:00:00", "")]));
    assert!(matches!(r, Err(LogError::MissingOffset(ref id)) if id == "a"), "{r:?}");
}

#[test]
fn start_block_is_utc_based() {
    let a = parse(&log(&[item("a", "song", "2026-12-05T00:00:00-05:00", "")])).unwrap();
    let b = parse(&log(&[item("a", "song", "2026-12-05T05:00:00+00:00", "")])).unwrap();
    let ts = a.items[0].time.unix_timestamp() as u64;
    assert_eq!(a.items[0].start_block(), ts * 100);
    assert_eq!(a.items[0].start_block(), b.items[0].start_block());
}

fn hourly(first: &str, offsets: &[(&str, &str)]) -> String {
    // offsets: (hour-prefix list given explicitly)
    let _ = first;
    let items: Vec<String> = offsets
        .iter()
        .enumerate()
        .map(|(i, (t, _))| item(&format!("h{i}"), "song", t, ""))
        .collect();
    log(&items)
}

#[test]
fn dst_spring_day_has_23_hours() {
    let mut times = Vec::new();
    for h in 0..2 {
        times.push((format!("2026-03-08T{h:02}:00:00-05:00"), ""));
    }
    for h in 3..24 {
        times.push((format!("2026-03-08T{h:02}:00:00-04:00"), ""));
    }
    times.push(("2026-03-09T00:00:00-04:00".to_string(), ""));
    let refs: Vec<(&str, &str)> = times.iter().map(|(a, b)| (a.as_str(), *b)).collect();
    let l = parse(&hourly("", &refs).replace("2026-12-05", "2026-03-08")).unwrap();
    let first = l.items.first().unwrap().start_block();
    let last = l.items.last().unwrap().start_block();
    assert_eq!(last - first, 23 * 360_000);
}

#[test]
fn dst_autumn_day_has_25_hours() {
    let mut times = Vec::new();
    for h in 0..2 {
        times.push((format!("2026-11-01T{h:02}:00:00-04:00"), ""));
    }
    for h in 1..24 {
        times.push((format!("2026-11-01T{h:02}:00:00-05:00"), ""));
    }
    times.push(("2026-11-02T00:00:00-05:00".to_string(), ""));
    let refs: Vec<(&str, &str)> = times.iter().map(|(a, b)| (a.as_str(), *b)).collect();
    let l = parse(&hourly("", &refs).replace("2026-12-05", "2026-11-01")).unwrap();
    let first = l.items.first().unwrap().start_block();
    let last = l.items.last().unwrap().start_block();
    assert_eq!(last - first, 25 * 360_000);
}

#[test]
fn rejects_out_of_order_times() {
    let r = parse(&log(&[
        item("a", "song", "2026-12-05T10:05:00Z", ""),
        item("b", "song", "2026-12-05T10:00:00Z", ""),
    ]));
    assert!(matches!(r, Err(LogError::OutOfOrder(ref id)) if id == "b"), "{r:?}");
    // equal times are fine
    parse(&log(&[
        item("a", "song", "2026-12-05T10:00:00Z", ""),
        item("b", "song", "2026-12-05T10:00:00Z", ""),
    ]))
    .unwrap();
}

#[test]
fn rejects_duplicate_ids() {
    let r = parse(&log(&[
        item("a", "song", "2026-12-05T10:00:00Z", ""),
        item("a", "song", "2026-12-05T10:01:00Z", ""),
    ]));
    assert!(matches!(r, Err(LogError::DuplicateId(ref id)) if id == "a"), "{r:?}");
}

#[test]
fn rejects_two_hard_items_at_one_time() {
    let h = r#","timing":"hard""#;
    let r = parse(&log(&[
        item("a", "song", "2026-12-05T10:00:00Z", h),
        item("b", "song", "2026-12-05T10:00:00Z", h),
    ]));
    assert!(matches!(r, Err(LogError::HardTimesCollide(ref id)) if id == "b"), "{r:?}");
}

#[test]
fn rejects_escaping_audio_path() {
    for bad in ["/etc/x.wav", "../x.wav", "a\\\\b.wav", "C:/x.wav"] {
        let j = format!(
            r#"{{"aired_log":1,"station":"s","date":"2026-12-05","items":[{{"id":"a","kind":"song","audio":"{bad}","time":"2026-12-05T10:00:00Z"}}]}}"#
        );
        let r = parse(&j);
        assert!(matches!(r, Err(LogError::AudioPathEscapes(ref id)) if id == "a"), "{bad}: {r:?}");
    }
}

#[test]
fn rejects_empty_log() {
    assert!(matches!(parse(&log(&[])), Err(LogError::Empty)));
}

#[test]
fn rejects_other_bad_inputs() {
    let t = "2026-12-05T10:00:00Z";
    let r = parse(&log(&[r#"{"id":"a","kind":"song","time":"2026-12-05T10:00:00Z"}"#.into()]));
    assert!(matches!(r, Err(LogError::AudioMissing(ref id)) if id == "a"), "{r:?}");
    let r = parse(&log(&[item("a", "command", t, r#","audio":"x.wav""#)]));
    assert!(matches!(r, Err(LogError::CommandHasAudio(ref id)) if id == "a"), "{r:?}");
    let r = parse(&log(&[item("a", "song", t, r#","hour":25"#)]));
    assert!(matches!(r, Err(LogError::BadHour(ref id)) if id == "a"), "{r:?}");
    let r = parse(&log(&[item("a b", "song", t, "")]));
    assert!(matches!(r, Err(LogError::BadId(_))), "{r:?}");
    let r = parse(&log(&[item("a", "song", t, "")]).replace("wxyz-fm", "BAD_STATION"));
    assert!(matches!(r, Err(LogError::BadStation(_))), "{r:?}");
    let r = parse(&log(&[item("a", "bogus", t, "")]));
    assert!(matches!(r, Err(LogError::Json(ref m)) if m.contains('a')), "{r:?}");
    assert!(matches!(parse("not json"), Err(LogError::Json(_))));
}

#[test]
fn ignores_unknown_fields() {
    let j = r#"{"aired_log":1,"future":true,"station":"s","date":"2026-12-05","items":[{"id":"a","kind":"song","audio":"x.wav","time":"2026-12-05T10:00:00Z","mood":"calm"}]}"#;
    assert_eq!(parse(j).unwrap().items.len(), 1);
}

#[test]
fn rejects_unknown_version() {
    let j = r#"{"aired_log":2,"station":"s","date":"2026-12-05","items":[]}"#;
    assert!(matches!(parse(j), Err(LogError::Version(2))));
}

#[test]
fn log_path_shape() {
    let d = time::macros::date!(2026 - 12 - 05);
    assert_eq!(
        log_path(Path::new("/st"), d),
        Path::new("/st").join("logs").join("2026-12-05.json")
    );
}

#[test]
fn item_times_must_lie_near_the_log_date() {
    // The log's date is 2026-12-05: allowed are 2026-12-04T00:00Z up to (not including)
    // 2026-12-07T00:00Z, whatever offset a time is written with.
    let allowed =
        ["2026-12-04T00:00:00Z", "2026-12-03T23:00:00-01:00", "2026-12-06T23:59:59.999999999Z", "2026-12-06T18:00:00-05:00"];
    for ok in allowed {
        parse(&log(&[item("a", "song", ok, "")])).unwrap_or_else(|e| panic!("{ok}: {e}"));
    }
    let refused = [
        "2026-12-03T23:59:59.999999999Z",
        "2026-12-07T00:00:00Z",
        "2026-12-06T19:00:00-05:00",
        "2026-12-14T10:00:00Z",
        "2025-12-05T10:00:00Z",
    ];
    for bad in refused {
        match parse(&log(&[item("a", "song", "2026-12-05T10:00:00Z", ""), item("b", "song", bad, "")])) {
            Err(LogError::TimeOutsideDate(id)) if id == "b" => {}
            other => panic!("{bad}: expected TimeOutsideDate, got {other:?}"),
        }
    }
}
