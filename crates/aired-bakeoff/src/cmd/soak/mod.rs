//! `soak`: the long run. The real supervisor (`aired-station`) plays generated stations (four
//! by default) for `--hours` (72 by default) while a timetable of faults and commands drawn
//! from `--seed` ([`schedule::schedule`]) is carried out on them ([`faults`]).
//!
//! The stations: each has its own tones (songs, spots, voice tracks, an id and sweepers) and
//! one log per local day, enough days for the whole run, every hour the same shape: a hard
//! station id on the hour, soft-timed voice tracks at :15 and :45, a soft-timed spot break at
//! :30, songs between, each part running past the next so the hard item cuts. Their time
//! zones are UTC-5 (with a daylight-saving change on the second day: a 23-hour day for an even
//! seed, a 25-hour day for an odd one), UTC, UTC+5:30 and UTC-8 (then +1, +9, -3:30, +10).
//! Logs are handed in the way a scheduler would: today's and those already due at the start
//! are published at once; each later one is dropped in the station's log folder at noon (local)
//! the day before, and the supervisor publishes it.
//!
//! With `--real-card-stations N` the first N stations play on `--backend`/`--device` (the
//! first on channels 1-2, the second on 3-4, ...), the others on the pretend card (the null
//! backend); without it every station plays on `--backend`. Each output gets a test clock file that the clock steps
//! write, unless `--allow-clock-steps` steps the real system clock instead (test PCs only: it
//! needs administrator rights, with time-sync off; refused on rvc-125). One computer has one
//! clock: every station's clock file moves together, and the clock is put back at the end
//! (also after an error or Ctrl-C). `--allow-disk-fill` lets a disk-full fault write a ballast
//! file in the run folder (at most `--disk-fill-max-gib`, 2 by default, and never leaving
//! less than 20 GiB free; refused on rvc-125); one left by a killed run is removed at the next
//! start. The load faults use at most 4 threads at the lowest priority and 64 MB unless the
//! `AIRED_LOAD_*` variables say otherwise, and never more on rvc-125. See `docs/soak/`.
//!
//! This task (H1) carries the timetable out and records every step; the hour-by-hour checks,
//! the results file that survives a killed harness and `--resume` come with H2. The three
//! assistant faults are in the timetable but skipped (and listed as skipped) until the control
//! API's assistant routes are merged in (H3).

mod faults;
pub mod schedule;

use super::station::plan;
use super::station::rig::{Rig, wall_ns};
use super::stopping;
use aired_bakeoff::procs::{BINARIES, stale_binaries};
use aired_bakeoff::results::{self, timestamp};
use aired_bakeoff::station::RunDir;
use aired_log::{Item, Kind, Log, Segue, Timing};
use aired_media::tone;
use faults::{Delivery, Outcome, Soak, SoakStation};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use time::{Date, OffsetDateTime, UtcOffset};

#[derive(clap::Args)]
pub struct SoakArgs {
    /// Length of the run, from the moment every station plays.
    #[arg(long, default_value_t = 72, value_parser = clap::value_parser!(u32).range(1..))]
    pub hours: u32,
    /// How many generated stations (1 to 8).
    #[arg(long, default_value_t = 4, value_parser = clap::value_parser!(u8).range(1..=8))]
    pub stations: u8,
    /// The timetable's seed: the same seed gives the same faults at the same times.
    #[arg(long)]
    pub seed: u64,
    /// The stations' sound: null on rvc-125; cpal or portaudio on a PC with a card.
    #[arg(long, value_parser = ["cpal", "portaudio", "null"])]
    pub backend: String,
    #[arg(long)]
    pub host_api: Option<String>,
    #[arg(long, default_value = "Null Output")]
    pub device: String,
    #[arg(long, default_value_t = 256)]
    pub period_frames: u32,
    /// Only the first N stations play on the card (a two-channel card: 1); the others on the
    /// pretend card.
    #[arg(long)]
    pub real_card_stations: Option<u8>,
    /// Step the real system clock (administrator rights, time-sync off; test PCs only).
    #[arg(long)]
    pub allow_clock_steps: bool,
    /// Let disk-full faults write a ballast file (aired-soak-ballast.bin) in the run folder.
    /// FOLDER must be on the same disk as the results folder. Never on the build server.
    #[arg(long, value_name = "FOLDER")]
    pub allow_disk_fill: Option<PathBuf>,
    /// The most a disk-full fault writes, in GiB; it always leaves 20 GiB free.
    #[arg(long, default_value_t = faults::DISK_FILL_DEFAULT_GIB, value_parser = clap::value_parser!(u64).range(1..))]
    pub disk_fill_max_gib: u64,
    /// Carry on an interrupted run (from its hourly results file; comes with H2).
    #[arg(long)]
    pub resume: bool,
    /// Default: bakeoff-results/<hostname>.
    #[arg(long)]
    pub results_dir: Option<PathBuf>,
    /// Test only: the run and its timetable go this many times faster, for a short rehearsal
    /// of the harness. The faults' own lengths do not, so they can overlap (they never do at
    /// full speed).
    #[arg(long, hide = true, default_value_t = 1.0)]
    pub test_time_scale: f64,
}

/// Every station plays an engine block within this of the supervisor's start.
const START_WAIT: Duration = Duration::from_secs(60);
/// Items in a chain run past the next timed item by at least this (so a hard item cuts).
const OVERRUN_S: f64 = 15.0;
/// The parts of each hour: minute, timing, and the items that open it (songs follow).
const HOUR: [(i64, Timing, &[Kind]); 4] = [
    (0, Timing::Hard, &[Kind::Id]),
    (15, Timing::Soft, &[Kind::VoiceTrack]),
    (30, Timing::Soft, &[Kind::Spot, Kind::Spot, Kind::Sweeper]),
    (45, Timing::Soft, &[Kind::VoiceTrack]),
];

/// A station's tones: (kind, path under `audio/`, seconds).
fn pool() -> Vec<(Kind, String, f64)> {
    let mut v = Vec::new();
    let mut add = |kind: Kind, folder: &str, stem: &str, secs: &[f64]| {
        for (i, s) in secs.iter().enumerate() {
            v.push((kind, format!("{folder}/{stem}-{}.wav", i + 1), *s));
        }
    };
    add(Kind::Song, "music", "song", &[41.0, 47.0, 36.0, 53.0, 44.0, 50.0, 38.0, 55.0]);
    add(Kind::Spot, "spots", "spot", &[30.0, 30.0, 60.0]);
    add(Kind::VoiceTrack, "voice", "vt", &[9.0, 12.0, 15.0]);
    add(Kind::Id, "imaging", "id", &[4.0, 5.0]);
    add(Kind::Sweeper, "imaging", "sweeper", &[6.0, 7.0]);
    v
}

/// A station's time zone: its UTC offset in minutes, and perhaps a daylight-saving change at
/// 02:00 local on one day of its logs (day index, offset after).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Zone {
    pub before_min: i32,
    pub change: Option<(usize, i32)>,
}

/// Station `i`'s zone. The first has the daylight-saving day (its logs' second day): clocks
/// go forward (a 23-hour day) for an even seed, back (25 hours) for an odd one.
pub fn zone(i: usize, seed: u64) -> Zone {
    if i == 0 {
        return if seed % 2 == 0 { Zone { before_min: -300, change: Some((1, -240)) } } else { Zone { before_min: -240, change: Some((1, -300)) } };
    }
    const OTHERS: [i32; 7] = [0, 330, -480, 60, 540, -210, 600];
    Zone { before_min: OTHERS[(i - 1) % OTHERS.len()], change: None }
}

fn offset(min: i32) -> UtcOffset {
    UtcOffset::from_whole_seconds(min * 60).unwrap_or(UtcOffset::UTC)
}

/// What one station's logs hold: its id, zone, first local date and how many days.
#[derive(Clone, Debug)]
pub struct SoakPlan {
    pub station: String,
    pub zone: Zone,
    pub first_date: Date,
    pub days: usize,
}

impl SoakPlan {
    /// The plan for a station whose logs start on the local day holding `now` and cover
    /// `hours` from it (and a day more).
    pub fn new(station: &str, zone: Zone, now: OffsetDateTime, hours: u32) -> SoakPlan {
        let first_date = now.to_offset(offset(zone.before_min)).date();
        let days = (u64::from(hours) / 24 + 3) as usize;
        SoakPlan { station: station.to_owned(), zone, first_date, days }
    }

    fn date(&self, day: usize) -> Date {
        self.first_date + time::Duration::days(day as i64)
    }

    /// When the clocks change, if they do.
    fn change_at(&self) -> Option<(OffsetDateTime, UtcOffset)> {
        let (day, after) = self.zone.change?;
        let at = self.date(day).with_hms(2, 0, 0).ok()?.assume_offset(offset(self.zone.before_min));
        Some((at, offset(after)))
    }

    /// The offset in force at `t`.
    pub fn offset_at(&self, t: OffsetDateTime) -> UtcOffset {
        match self.change_at() {
            Some((at, after)) if t >= at => after,
            _ => offset(self.zone.before_min),
        }
    }

    /// Local midnight that starts day `day`.
    pub fn day_start(&self, day: usize) -> OffsetDateTime {
        let after = self.zone.change.filter(|(d, _)| day > *d).map(|(_, a)| a);
        self.date(day).midnight().assume_offset(offset(after.unwrap_or(self.zone.before_min)))
    }

    /// Day `day`'s log: every hour from local midnight to the next.
    pub fn log(&self, day: usize) -> Log {
        let pool = pool();
        let of = |k: Kind| pool.iter().filter(|p| p.0 == k).collect::<Vec<_>>();
        let (songs, spots, voice, ids, sweepers) = (of(Kind::Song), of(Kind::Spot), of(Kind::VoiceTrack), of(Kind::Id), of(Kind::Sweeper));
        let mut n = [day * 3; 5];
        let (start, end) = (self.day_start(day), self.day_start(day + 1));
        let mut items = Vec::new();
        let mut hour_start = start;
        let mut h = 0usize;
        while hour_start < end {
            let local_hour = hour_start.to_offset(self.offset_at(hour_start)).hour();
            for (part, (minute, timing, opening)) in HOUR.iter().enumerate() {
                let mark = hour_start + time::Duration::minutes(*minute);
                let next = HOUR.get(part + 1).map_or(hour_start + time::Duration::hours(1), |p| hour_start + time::Duration::minutes(p.0));
                let latest = next - time::Duration::seconds(1);
                let mut t = mark;
                let mut i = 0usize;
                let mut push = |kind: Kind, t: &mut OffsetDateTime, i: &mut usize| {
                    let (list, slot) = match kind {
                        Kind::Spot => (&spots, 1),
                        Kind::VoiceTrack => (&voice, 2),
                        Kind::Id => (&ids, 3),
                        Kind::Sweeper => (&sweepers, 4),
                        _ => (&songs, 0),
                    };
                    let p = list[n[slot] % list.len()];
                    n[slot] += 1;
                    let at = if *i == 0 { mark } else { (*t).min(latest) };
                    items.push(Item {
                        id: format!("d{day}h{h:02}m{minute:02}i{i:02}"),
                        kind,
                        audio: Some(p.1.clone()),
                        time: at.to_offset(self.offset_at(at)),
                        timing: if *i == 0 { *timing } else { Timing::None },
                        segue: Segue::Cue,
                        droppable: false,
                        hour: Some(local_hour),
                        break_id: (kind == Kind::Spot).then(|| format!("d{day}h{h:02}")),
                        title: Some(p.1.clone()),
                        artist: None,
                        command: None,
                    });
                    *t += time::Duration::seconds_f64(p.2);
                    *i += 1;
                };
                for kind in opening.iter() {
                    push(*kind, &mut t, &mut i);
                }
                while t < next + time::Duration::seconds_f64(OVERRUN_S) {
                    push(Kind::Song, &mut t, &mut i);
                }
            }
            hour_start += time::Duration::hours(1);
            h += 1;
        }
        Log { station: self.station.clone(), date: self.date(day), items }
    }
}

/// Writes a station's tones (each kind its own pitches around `base_freq`), its fallback file
/// and empty `logs/` and `state/`; its bytes.
fn write_station_audio(dir: &Path, base_freq: f32) -> Result<u64, String> {
    let mut bytes = 0;
    for (i, (_, rel, secs)) in pool().iter().enumerate() {
        bytes += plan::write_song(dir, rel, *secs, base_freq + 23.0 * i as f32)?;
    }
    bytes += plan::write(&dir.join("fallback").join("0001.wav"), &tone(48_000, 2, plan::shape(3_000, 1_000.0)))?;
    for sub in ["logs", "state"] {
        std::fs::create_dir_all(dir.join(sub)).map_err(|e| e.to_string())?;
    }
    Ok(bytes)
}

/// The supervisor's settings for the soak's stations. With `pretend`, each station's library
/// is given [`faults::PRETEND_DISK_FULL_FLAG`] through [`faults::LIBRARY_TEST_ARGS_FIELD`].
fn settings(args: &SoakArgs, stations: &[SoakStation], root: &Path, pretend: bool) -> Value {
    let on_card = usize::from(args.real_card_stations.unwrap_or(args.stations));
    let list: Vec<Value> = stations
        .iter()
        .enumerate()
        .map(|(i, st)| {
            let mut test_args = vec![json!("--tap")];
            if let Some(f) = &st.clock_file {
                test_args.extend([json!("--test-clock-file"), json!(f.display().to_string())]);
            }
            let mut out = if i < on_card {
                json!({ "name": "main", "backend": args.backend, "device": args.device, "first_channel": 2 * i + 1, "period_frames": args.period_frames })
            } else {
                json!({ "name": "main", "backend": "null", "device": "Null Output", "period_frames": args.period_frames })
            };
            if i < on_card {
                if let Some(h) = &args.host_api {
                    out["host_api"] = json!(h);
                }
            }
            out["test_args"] = json!(test_args);
            let mut station = json!({ "id": st.id, "dir": st.id, "outputs": [out] });
            if pretend {
                let f = faults::pretend_file(root, &st.id);
                station[faults::LIBRARY_TEST_ARGS_FIELD] = json!([faults::PRETEND_DISK_FULL_FLAG, f.display().to_string()]);
            }
            station
        })
        .collect();
    json!({ "runtime_dir": "run", "api": { "listen": "127.0.0.1", "port": 0 }, "stations": list })
}

/// The program's file name on this system.
fn exe(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// Whether `aired-station --check` accepts the settings file.
fn settings_check(programs: &Path, settings: &Path) -> bool {
    std::process::Command::new(programs.join(exe("aired-station")))
        .arg("--settings")
        .arg(settings)
        .arg("--check")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Checks the arguments against each other and this computer; the load faults' size.
fn check_args(args: &SoakArgs, results_dir: &Path) -> Result<(usize, u64), String> {
    let build_server = faults::is_build_server(&results::host());
    if args.resume {
        return Err("--resume is not available yet: it carries on from the hourly results file, which comes with the soak's checks (task H2)".into());
    }
    if !(args.test_time_scale.is_finite() && args.test_time_scale >= 1.0) {
        return Err("--test-time-scale must be 1 or more".into());
    }
    if args.real_card_stations.is_some_and(|n| n > args.stations) {
        return Err(format!("--real-card-stations is more than --stations ({})", args.stations));
    }
    if args.allow_clock_steps && build_server {
        return Err("--allow-clock-steps steps this computer's clock: never on the build server, which runs live services".into());
    }
    if let Some(f) = &args.allow_disk_fill {
        faults::check_disk_fill(f, results_dir, build_server)?;
    }
    let env = |name: &str| std::env::var(name).ok();
    faults::load_caps(env(aired_bakeoff::load::CPU_THREADS_ENV).as_deref(), env(aired_bakeoff::load::DISK_MB_ENV).as_deref(), build_server)
}

pub fn soak(args: &SoakArgs) -> Result<bool, String> {
    let results_dir = results::results_dir(args.results_dir.as_deref());
    std::fs::create_dir_all(&results_dir).map_err(|e| format!("cannot create {}: {e}", results_dir.display()))?;
    let loads = check_args(args, &results_dir)?;
    if let Some(note) = faults::leftover_clock_note(&results_dir) {
        eprintln!("aired-bakeoff soak: WARNING: {note}");
        if args.allow_clock_steps {
            return Err(format!("refusing to step the clock again: {note}"));
        }
    }
    // Only once no Aired program runs: another soak's ballast is never removed under it.
    for b in faults::clear_leftovers(&results_dir, &super::station::rig::aired_running()?)? {
        println!("aired-bakeoff soak: removed a ballast file an earlier run left: {}", b.display());
    }
    let mut bins: Vec<&str> = BINARIES.to_vec();
    bins.push("aired-station");
    let stale = stale_binaries(&bins);
    if !stale.is_empty() {
        return Err(format!("the programs are not up to date; run `cargo build --workspace` first:\n  {}", stale.join("\n  ")));
    }
    let started_ns = wall_ns();
    let stamp = timestamp(started_ns);
    let run_dir = RunDir::create(&results_dir, &stamp)?;
    let root = run_dir.path().to_path_buf();
    let n = usize::from(args.stations);

    // --- the stations and their logs ---------------------------------------------------------
    let now = OffsetDateTime::from_unix_timestamp_nanos(i128::from(started_ns)).map_err(|e| e.to_string())?;
    let mut stations = Vec::new();
    let mut deliveries = Vec::new();
    let mut audio_bytes = 0;
    for i in 0..n {
        let id = format!("soak-{}", i + 1);
        let dir = root.join(&id);
        audio_bytes += write_station_audio(&dir, 220.0 + 70.0 * i as f32)?;
        let sp = SoakPlan::new(&id, zone(i, args.seed), now, args.hours);
        // The files are in the library from before the first log's first item (the station
        // joins today's log part-way, and plans the hour on air from its start).
        let first_ns = u64::try_from(sp.day_start(0).unix_timestamp_nanos()).unwrap_or(0);
        plan::scan_from(&dir, first_ns.saturating_sub(3_600_000_000_000), &stopping)?;
        for day in 0..sp.days {
            let log = sp.log(day);
            let due_ns = u64::try_from((sp.day_start(day) - time::Duration::hours(12)).unix_timestamp_nanos()).unwrap_or(0);
            let mut d = Delivery { station: i, log, due_ns, held: None, delivered_ns: None };
            if due_ns <= started_ns {
                plan::write_and_publish(&dir, std::slice::from_ref(&d.log))?;
                d.delivered_ns = Some(started_ns);
            }
            deliveries.push(d);
        }
        let clock_file = (!args.allow_clock_steps).then(|| root.join(format!("{id}.clock")));
        if let Some(f) = &clock_file {
            std::fs::write(f, "0").map_err(|e| e.to_string())?;
        }
        stations.push(SoakStation { id, dir, plan: sp, clock_file });
    }
    let programs = super::station::rig::programs_dir();
    let settings_path = root.join("aired.json");
    let write_settings = |pretend: bool| -> Result<Value, String> {
        let v = settings(args, &stations, &root, pretend);
        std::fs::write(&settings_path, serde_json::to_string_pretty(&v).unwrap_or_default()).map_err(|e| e.to_string())?;
        Ok(v)
    };
    // A disk-full fault: the library's test flag if it has one and the supervisor passes it on
    // (`--check` accepts the settings); else a ballast with --allow-disk-fill; else skipped.
    let mut disk_full_by = faults::DiskFullBy::Nothing;
    let mut settings = write_settings(false)?;
    if faults::library_has_pretend_flag(&programs.join(exe("aired-library"))) {
        let with = write_settings(true)?;
        if settings_check(&programs, &settings_path) {
            settings = with;
            disk_full_by = faults::DiskFullBy::Pretend;
        } else {
            println!("aired-bakeoff soak: the library has {} but the supervisor's settings have no {}: not used", faults::PRETEND_DISK_FULL_FLAG, faults::LIBRARY_TEST_ARGS_FIELD);
            settings = write_settings(false)?;
        }
    }
    if disk_full_by == faults::DiskFullBy::Nothing && args.allow_disk_fill.is_some() {
        disk_full_by = faults::DiskFullBy::Ballast;
    }
    println!("aired-bakeoff soak: disk-full faults by: {disk_full_by:?}");
    let rig = Rig::new(&root, settings_path.clone(), root.join("run"), programs)?;
    let mut rig = rig;
    if args.allow_clock_steps {
        // The real clock may be stepped back: a process started near the run's start can then
        // look older than the run.
        rig.clock_slack = Duration::from_millis(schedule::JUMP_STEP_MS.unsigned_abs() + 2_000);
    }
    let mut soak = Soak::new(rig, stations, deliveries, args, &root, &results_dir, loads, disk_full_by);

    // --- start ---------------------------------------------------------------------------------
    soak.rig.start_supervisor()?;
    let t_start = Instant::now();
    while !soak.all_playing() {
        if stopping() || t_start.elapsed() > START_WAIT {
            let events: Vec<String> = soak.rig.all_events().iter().map(Value::to_string).collect();
            let err = std::fs::read_to_string(root.join("supervisor-events").join("supervisor-0.err")).unwrap_or_default();
            return Err(format!("the stations did not all play an engine block within 60 s; supervisor events:\n{}\nsupervisor errors:\n{err}", events.join("\n")));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let play = Instant::now();
    let play_ns = wall_ns();
    let scale = args.test_time_scale;
    let length = Duration::from_secs_f64(f64::from(args.hours) * 3600.0 / scale);
    let timetable = schedule::schedule(args.seed, args.hours, n);
    println!("aired-bakeoff soak: playing; {} h, {n} stations, seed {}, {} faults planned; runtime folder {}", args.hours, args.seed, timetable.len(), root.display());

    // --- the run -------------------------------------------------------------------------------
    let mut next = 0;
    let mut next_learn = Instant::now();
    soak.rig.learn();
    while !stopping() && play.elapsed() < length {
        while next < timetable.len() && play + timetable[next].at.div_f64(scale) <= Instant::now() {
            let p = &timetable[next];
            next += 1;
            let at_ns = wall_ns();
            let res = soak.carry_out(p);
            let (result, detail) = match &res {
                Ok(Outcome::Done(v)) => ("done", v.clone()),
                Ok(Outcome::Pending(v)) => ("pending", v.clone()),
                Ok(Outcome::Skipped(why)) => ("skipped", json!(why)),
                Err(e) => ("failed", json!(e)),
            };
            println!("aired-bakeoff soak: +{:.0} s {} on {}: {result} {detail}", play.elapsed().as_secs_f64(), p.fault.name(), soak.stations[p.station].id);
            soak.steps.push(json!({
                "planned_s": p.at.as_secs_f64() / scale, "at_s": at_ns.saturating_sub(play_ns) as f64 / 1e9, "wall_ns": at_ns,
                "station": soak.stations[p.station].id, "step": p.fault.name(), "planned": true, "settings": p.fault.detail(),
                "whole_machine": p.fault.whole_machine(), "result": result, "detail": detail,
            }));
        }
        soak.follow_ups(false, play_ns);
        soak.deliver_due(play_ns);
        if Instant::now() >= next_learn {
            next_learn += Duration::from_secs(1);
            soak.rig.learn();
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let interrupted = stopping();
    // The clock first: nothing after this may wait while it is off (closing the window on
    // Windows ends the process about 5 s later).
    soak.put_clock_back(play_ns);
    // Whatever is still pending (a thaw, a start, a load) is done now.
    soak.follow_ups(true, play_ns);
    let end_ns = wall_ns();
    let current = soak.rig.current();
    let stopped_politely = soak.rig.stop_supervisor(current, Duration::from_secs(30));
    soak.rig.kill_everything();
    let left = soak.rig.processes().map(|p| p.len());
    println!("aired-bakeoff soak: stopped (politely: {stopped_politely})");

    // --- the result ----------------------------------------------------------------------------
    let failed: Vec<&Value> = soak.steps.iter().filter(|s| s["result"] == "failed").collect();
    let (n_failed, n_skipped) = (failed.len(), soak.steps.iter().filter(|s| s["result"] == "skipped").count());
    let mut failures: Vec<String> = failed.iter().map(|s| format!("{} {}: {}", s["step"], s["station"], s["detail"])).collect();
    if !stopped_politely {
        failures.push("the supervisor did not stop when asked".into());
    }
    if left.is_some_and(|l| l > 0) {
        failures.push(format!("{left:?} Aired processes of the run were left after the clean-up"));
    }
    if interrupted {
        failures.push("interrupted".into());
    }
    let result = json!({
        "test": "soak",
        "host": results::host(),
        "started_wall_ns": started_ns,
        "playing_wall_ns": play_ns,
        "ended_wall_ns": end_ns,
        "interrupted": interrupted,
        "settings": {
            "hours": args.hours, "stations": n, "seed": args.seed, "backend": args.backend, "host_api": args.host_api,
            "device": args.device, "period_frames": args.period_frames, "real_card_stations": args.real_card_stations,
            "allow_clock_steps": args.allow_clock_steps, "allow_disk_fill": args.allow_disk_fill,
            "disk_fill_max_gib": args.disk_fill_max_gib, "disk_full_by": format!("{:?}", soak.disk_full_by), "load_cpu_threads": loads.0, "load_disk_mb": loads.1, "test_time_scale": scale,
            "zones": soak.stations.iter().map(|s| json!({ "station": s.id, "utc_offset_min": s.plan.zone.before_min, "change": s.plan.zone.change })).collect::<Vec<_>>(),
            "aired_settings": settings,
        },
        "timetable": timetable.iter().map(|p| json!({ "at_s": p.at.as_secs_f64() / scale, "station": soak.stations[p.station].id, "fault": p.fault.name(), "settings": p.fault.detail(), "lasts_s": p.fault.lasts().as_secs_f64() })).collect::<Vec<_>>(),
        "steps": soak.steps,
        "deliveries": soak.deliveries.iter().map(|d| json!({
            "station": soak.stations[d.station].id, "date": d.log.date.to_string(), "due_wall_ns": d.due_ns,
            "delivered_wall_ns": d.delivered_ns, "held_back": d.held.map(|h| json!({ "missing_hour": h })),
        })).collect::<Vec<_>>(),
        "skipped": n_skipped,
        "failures": failures,
        "error": if failures.is_empty() { Value::Null } else { json!(failures.join("; ")) },
        "generated_audio_bytes": audio_bytes,
    });
    let name = results::file_name("soak", &args.backend, args.host_api.as_deref(), &stamp);
    let out = results::write(&results_dir, &name, &result)?;
    drop(soak);
    drop(run_dir);
    println!("aired-bakeoff soak: {} steps, {} skipped, {} failed; results in {}", result["steps"].as_array().map_or(0, Vec::len), n_skipped, n_failed, out.display());
    for f in &failures {
        eprintln!("aired-bakeoff soak: FAILED: {f}");
    }
    Ok(failures.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    fn hard_hours(log: &Log) -> usize {
        log.items.iter().filter(|i| i.timing == Timing::Hard).count()
    }

    #[test]
    fn dst_day_log_has_23_hours_of_items_and_validates() {
        // An even seed: clocks go forward on the second day (UTC-5 to UTC-4).
        let p = SoakPlan::new("soak-1", zone(0, 2), datetime!(2027-03-13 15:00 UTC), 72);
        let log = p.log(1);
        assert!(aired_log::parse(&aired_log::to_json(&log)).is_ok(), "the log is valid");
        assert_eq!(p.day_start(2) - p.day_start(1), time::Duration::hours(23));
        assert_eq!(hard_hours(&log), 23, "one hard item an hour");
        let hours: Vec<u8> = log.items.iter().filter(|i| i.timing == Timing::Hard).filter_map(|i| i.hour).collect();
        assert!(!hours.contains(&2), "02:00 does not happen: {hours:?}");
        let first = &log.items[0];
        let last = log.items.last().unwrap();
        assert_eq!((first.time.offset().whole_minutes(), last.time.offset().whole_minutes()), (-300, -240));
        assert!(log.items.iter().all(|i| i.time >= p.day_start(1) && i.time < p.day_start(2)));
        // Each item's offset is the one in force at its time.
        assert!(log.items.iter().all(|i| i.time.offset() == p.offset_at(i.time)));
        // The days either side have 24 hours.
        assert_eq!(hard_hours(&p.log(0)), 24);
        assert_eq!(hard_hours(&p.log(2)), 24);
    }

    #[test]
    fn dst_day_log_has_25_hours_on_the_other_run() {
        // An odd seed: clocks go back (UTC-4 to UTC-5); 01:00 happens twice.
        let p = SoakPlan::new("soak-1", zone(0, 3), datetime!(2027-11-06 15:00 UTC), 72);
        let log = p.log(1);
        assert!(aired_log::parse(&aired_log::to_json(&log)).is_ok());
        assert_eq!(hard_hours(&log), 25);
        assert_eq!(log.items.iter().filter(|i| i.timing == Timing::Hard && i.hour == Some(1)).count(), 2);
    }

    #[test]
    fn every_hour_has_hard_and_soft_items_of_every_kind_and_a_half_hour_zone() {
        let p = SoakPlan::new("soak-3", zone(2, 1), datetime!(2026-12-11 20:00 UTC), 2);
        assert_eq!(p.days, 3);
        // UTC+5:30: 20:00 UTC is already the 12th there.
        assert_eq!(p.first_date, time::macros::date!(2026 - 12 - 12));
        for day in 0..p.days {
            let log = p.log(day);
            assert!(aired_log::parse(&aired_log::to_json(&log)).is_ok());
            assert_eq!(log.items[0].time, p.day_start(day));
            assert_eq!(log.items[0].time.offset().whole_minutes(), 330);
            for hour in 0..24u8 {
                let of_hour: Vec<&Item> = log.items.iter().filter(|i| i.hour == Some(hour)).collect();
                assert_eq!(of_hour.iter().filter(|i| i.timing == Timing::Hard).count(), 1, "hour {hour}");
                assert_eq!(of_hour.iter().filter(|i| i.timing == Timing::Soft).count(), 3, "hour {hour}");
                for k in [Kind::Song, Kind::Spot, Kind::VoiceTrack, Kind::Id, Kind::Sweeper] {
                    assert!(of_hour.iter().any(|i| i.kind == k), "hour {hour}: no {k:?}");
                }
            }
        }
        // Different stations, different zones; one of the first four is half an hour off.
        let zones: Vec<i32> = (0..4).map(|i| zone(i, 1).before_min).collect();
        assert!(zones.iter().any(|z| z % 60 != 0));
        assert_eq!(zone(0, 1).change.map(|c| c.0), Some(1));
    }
}
