//! The station run's timetable of faults and commands, and the steps that carry it out.

use super::*;

/// What happens when, as a fraction of the time between 20 s and the run's end less 40 s.
pub(super) const TIMETABLE: [(f64, &str); 17] = [
    (0.00, "kill-engine-a"),
    (0.03, "kill-engine-b"),
    (0.06, "freeze-engine-a"),
    (0.09, "freeze-engine-b"),
    (0.12, "kill-both-engines"),
    (0.15, "freeze-both-engines"),
    (0.18, "kill-output"),
    (0.21, "freeze-output"),
    (0.24, "kill-supervisor-and-engine-a"),
    (0.27, "skip"),
    (0.2867, "play-now"),
    (0.31, "stop"),
    (0.36, "log-change"),
    (0.39, "log-invalid"),
    (0.45, "overwrite-source"),
    (0.47, "clock-step-up"),
    (0.82, "clock-step-down"),
];

fn api_of<'a>(api: &'a mut Option<Api>, rt: &Path) -> Result<&'a Api, String> {
    if api.is_none() {
        *api = Some(Api::of(rt, Duration::from_secs(15))?);
    }
    api.as_ref().ok_or_else(|| "no API".to_owned())
}

fn command(api: &Api, station: &str, mut body: Value, request_id: &str) -> Result<Cmd, String> {
    body["who"] = json!("station-run");
    body["request_id"] = json!(request_id);
    let answer = api.command(station, &body)?;
    if answer.status != 200 {
        return Err(format!("{} answered {}: {}", body["command"], answer.status, answer.body));
    }
    Ok(Cmd { answer, request_id: request_id.to_owned() })
}

fn write_clock(file: &Path, ns: i64) -> Result<(), String> {
    let tmp = file.with_extension("tmp");
    std::fs::write(&tmp, ns.to_string()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, file).map_err(|e| e.to_string())
}

/// An item for "play now" on the station in `dir`: one of the stretch on air at `frame`,
/// scheduled more than 3 s ahead, as scheduled (the second such, else the first). Its id, log
/// date and start frame. (The soak uses it too.)
pub(crate) fn play_now_candidate(dir: &Path, frame: u64) -> Result<(String, time::Date, u64), String> {
    let mut planner = aired_render::Planner::open(dir, aired_render::Settings::default()).map_err(|e| e.to_string())?;
    let st = planner.stretch_holding(frame).map_err(|e| e.to_string())?.ok_or("no stretch on air")?;
    let ahead = frame + 300 * FRAMES_PER_BLOCK;
    let candidates: Vec<&aired_render::Placed> = st
        .timeline
        .placed
        .iter()
        .filter(|p| p.start_frame > ahead && p.start_frame < st.to_frame && p.role == aired_render::Outcome::AsScheduled)
        .collect();
    let p = candidates.get(1).or(candidates.first()).ok_or("no item of the stretch on air left to play")?;
    Ok((p.item_id.clone(), p.log_date, p.start_frame))
}

/// Every (station, kind)'s pid now.
fn all_pids(rig: &Rig) -> BTreeMap<(String, String), u32> {
    let mut m = BTreeMap::new();
    for st in [S1, S2] {
        for k in KINDS {
            if let Some(p) = rig.pid(st, k) {
                m.insert((st.to_owned(), k.to_owned()), p);
            }
        }
    }
    m
}

/// Carries out one step of the timetable; what it did, or why not.
#[allow(clippy::too_many_arguments)]
pub(super) fn step(
    name: &str,
    rig: &mut Rig,
    api: &mut Option<Api>,
    stations: &[St],
    clock_file: &Path,
    facts: &mut Facts,
    due: &mut Vec<Due>,
) -> Result<Value, String> {
    let now = Instant::now();
    let s1 = &stations[0];
    let mut later = |after: Duration, step: String| due.push(Due { at: now + after, step });
    let fault = |facts: &mut Facts| {
        facts.faults.insert(name.to_owned(), wall_ns());
    };
    match name {
        "kill-engine-a" | "kill-engine-b" => {
            fault(facts);
            let pid = rig.kill(S1, &name["kill-".len()..])?;
            Ok(json!({ "pid": pid }))
        }
        "freeze-engine-a" | "freeze-engine-b" => {
            fault(facts);
            let pid = rig.freeze(S1, &name["freeze-".len()..])?;
            later(Duration::from_secs(3), format!("thaw {pid}"));
            Ok(json!({ "pid": pid, "ms": 3000 }))
        }
        "kill-both-engines" => {
            fault(facts);
            let a = rig.kill(S1, "engine-a")?;
            let b = rig.kill(S1, "engine-b")?;
            Ok(json!({ "pids": [a, b] }))
        }
        "freeze-both-engines" => {
            fault(facts);
            let a = rig.freeze(S1, "engine-a")?;
            let b = rig.freeze(S1, "engine-b");
            later(Duration::from_secs(3), format!("thaw {a}"));
            let b = b?;
            later(Duration::from_secs(3), format!("thaw {b}"));
            Ok(json!({ "pids": [a, b], "ms": 3000 }))
        }
        "kill-output" => {
            fault(facts);
            Ok(json!({ "pid": rig.kill(S1, "output-main")? }))
        }
        "freeze-output" => {
            fault(facts);
            let pid = rig.freeze(S1, "output-main")?;
            later(Duration::from_millis(300), format!("thaw {pid}"));
            Ok(json!({ "pid": pid, "ms": 300 }))
        }
        n if n.starts_with("thaw ") => {
            let pid: u32 = n[5..].parse().map_err(|_| "bad pid".to_owned())?;
            rig.thaw(pid);
            Ok(json!({ "pid": pid }))
        }
        "kill-supervisor-and-engine-a" | "kill-supervisor-in-silence" => {
            let pids_before = all_pids(rig);
            let mut down = Vec::new();
            let mut detail = json!({});
            if name == "kill-supervisor-and-engine-a" {
                fault(facts);
                detail["engine_a_pid"] = json!(rig.kill(S1, "engine-a")?);
                down.push((S1.to_owned(), "engine-a".to_owned()));
            }
            let killed_ns = rig.kill_supervisor(rig.current())?;
            if name == "kill-supervisor-in-silence" {
                facts.silence_kill_ns = Some(killed_ns);
            }
            *api = None;
            let _ = std::fs::remove_file(rig.rt.join("api-port"));
            let wait = if down.is_empty() { 2 } else { 3 };
            facts.sup_kills.push(SupKill { why: name.into(), killed_ns, down, pids_before, next: None, count: None });
            later(Duration::from_secs(wait), "start-supervisor".into());
            later(Duration::from_secs(wait + 6), "count-processes".into());
            detail["down_s"] = json!(wait);
            Ok(detail)
        }
        "start-supervisor" => {
            let n = rig.start_supervisor()?;
            if let Some(k) = facts.sup_kills.last_mut() {
                k.next = Some((n, wall_ns()));
            }
            Ok(json!({ "supervisor": n }))
        }
        "count-processes" => {
            let p = rig.processes();
            let mut m: BTreeMap<(String, String), Vec<u32>> = BTreeMap::new();
            for (pid, _, st, kind) in p.iter().flatten() {
                if kind != "supervisor" {
                    m.entry((st.clone(), kind.clone())).or_default().push(*pid);
                }
            }
            if let Some(k) = facts.sup_kills.last_mut() {
                k.count = p.is_some().then(|| m.clone());
            }
            Ok(json!(m.iter().map(|((s, k), v)| format!("{s} {k}: {v:?}")).collect::<Vec<_>>()))
        }
        "skip" => {
            let api = api_of(api, &rig.rt)?;
            let body = json!({ "command": "skip", "reason": "proof run: skip" });
            let first = command(api, S1, body.clone(), "skip-1")?;
            let again = command(api, S1, body, "skip-1")?;
            let d = json!({ "from_block": first.from_block(), "again": again.answer.body });
            facts.skip = Some(first);
            facts.skip_again = Some(again);
            Ok(d)
        }
        "play-now" => {
            let api = api_of(api, &rig.rt)?;
            let (item_id, log_date, start_frame) = play_now_candidate(&s1.dir, frame_at(wall_ns()))?;
            let body = json!({ "command": "play_now", "item_id": item_id, "log_date": date_text(log_date), "reason": "proof run: play now" });
            let c = command(api, S1, body, "play-now-1")?;
            let d = json!({ "item_id": item_id, "scheduled_block": start_frame / FRAMES_PER_BLOCK, "from_block": c.from_block() });
            facts.play_now = Some((c, item_id));
            Ok(d)
        }
        "stop" => {
            let api = api_of(api, &rig.rt)?;
            let c = command(api, S1, json!({ "command": "stop", "reason": "proof run: stop" }), "stop-1")?;
            let d = json!({ "from_block": c.from_block() });
            facts.stop = Some(c);
            later(Duration::from_secs(10), "resume".into());
            Ok(d)
        }
        "resume" => {
            let api = api_of(api, &rig.rt)?;
            let c = command(api, S1, json!({ "command": "resume", "reason": "proof run: resume" }), "resume-1")?;
            let d = json!({ "from_block": c.from_block() });
            facts.resume = Some(c);
            Ok(d)
        }
        "log-change" => {
            let frame = frame_at(wall_ns()) + 300 * FRAMES_PER_BLOCK;
            let mut planner = s1.planner()?;
            let on_air = planner.stretch_holding(frame).map_err(|e| e.to_string())?.ok_or("no stretch on air")?;
            // (A stretch's answer is given piece by piece; its own end is its timeline's.)
            let next = planner.stretch_holding(on_air.timeline.to_frame).map_err(|e| e.to_string())?.ok_or("no next stretch")?;
            let takeover = next.timeline.to_frame;
            let t = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(takeover) * 1_000_000_000 / 48_000)
                .map_err(|e| e.to_string())?;
            let k = s1.plan.segment_at(t + time::Duration::seconds(1)).ok_or("takeover before the log")?;
            let changed = LogPlan { changed_from: Some(k), ..s1.plan.clone() };
            let date = s1.plan.anchor(k).date();
            let log = changed.logs().into_iter().find(|l| l.date == date).ok_or("no log for the date")?;
            let before = aired_log::read_published(&s1.dir.join("state")).map_err(|e| e.to_string())?.len();
            plan::drop_log(&s1.dir, &log)?;
            let end = Instant::now() + Duration::from_secs(20);
            loop {
                let list = aired_log::read_published(&s1.dir.join("state")).map_err(|e| e.to_string())?;
                if list.len() > before {
                    let p = list.last().cloned().ok_or("empty list")?;
                    facts.log_change = Some((date_text(p.date), p.version, p.from_block, takeover, k));
                    return Ok(json!({ "date": date_text(p.date), "version": p.version, "from_block": p.from_block, "changed_segment": k, "takeover_block": takeover / FRAMES_PER_BLOCK }));
                }
                if Instant::now() >= end {
                    return Err("the changed log was not published within 20 s".into());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        "log-invalid" => {
            let file = format!("{}.json", date_text(plan::plus_days(s1.plan.t0.date(), 5)));
            let before = aired_log::read_published(&s1.dir.join("state")).map_err(|e| e.to_string())?.len();
            let text = format!("{{\"station\": \"{S1}\", \"date\": \"{}\", \"items\": [{{\"id\": \"broken\"", &file[..10]);
            let tmp = s1.dir.join(".invalid.json");
            std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
            std::fs::rename(&tmp, s1.dir.join("logs").join(&file)).map_err(|e| e.to_string())?;
            facts.log_invalid = Some((file.clone(), wall_ns(), None, before, None));
            later(Duration::from_secs(15), "log-invalid-delete".into());
            Ok(json!({ "file": file }))
        }
        "log-invalid-delete" => {
            let (file, ..) = facts.log_invalid.clone().ok_or("no invalid log was dropped")?;
            let count = aired_log::read_published(&s1.dir.join("state")).map_err(|e| e.to_string())?.len();
            std::fs::remove_file(s1.dir.join("logs").join(&file)).map_err(|e| e.to_string())?;
            if let Some(l) = facts.log_invalid.as_mut() {
                l.2 = Some(wall_ns());
                l.4 = Some(count);
            }
            Ok(json!({ "file": file, "published_versions": count }))
        }
        "overwrite-source" => {
            let frame = frame_at(wall_ns());
            let mut planner = s1.planner()?;
            let st = planner.stretch_holding(frame).map_err(|e| e.to_string())?.ok_or("no stretch on air")?;
            let p = st
                .timeline
                .placed
                .iter()
                .find(|p| p.start_frame <= frame && frame < p.end_frame() && p.path.starts_with("music/song-"))
                .ok_or("no song on air")?;
            let secs = plan::songs().into_iter().find(|s| s.0 == p.path).map(|s| s.1).ok_or("not a pool song")?;
            plan::write_song(&s1.dir, &p.path, secs, 2_000.0)?;
            facts.overwrite = Some((p.path.clone(), p.store_file.clone(), wall_ns(), frame));
            Ok(json!({ "path": p.path, "item_id": p.item_id, "store_file_on_air": p.store_file }))
        }
        "clock-step-up" | "clock-step-down" => {
            let ns = if name == "clock-step-up" { STEP_UP_NS } else { STEP_DOWN_NS };
            write_clock(clock_file, ns)?;
            facts.clock_steps.push((wall_ns(), ns));
            Ok(json!({ "offset_ns": ns }))
        }
        other => Err(format!("unknown step {other}")),
    }
}
