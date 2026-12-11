//! Running a station (an output process plus stand-in or real engines) for a measurement, and
//! reading back what it played: its tap records, its events, its xruns and its stream latency.

use crate::analyze::{Counts, Expected, count, engine_blocks_matched, gap_fallback_blocks, stall_slack_ns, tail_loss, timing};
use crate::content;
use crate::faults;
use crate::procs::{read_events, spawn, wait_for};
use aired_output::{Source, TapRecord, checksum, read_taps};
use aired_ring::{ControlBlock, Geometry, ctl_path, events_path, tap_path};
use aired_testsource::{Signal, render_block};
use serde::Serialize;
use serde_json::Value;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::Duration;

/// The output and the engines run at their default rate.
pub const SAMPLE_RATE: u32 = 48_000;
/// The one output of each station.
pub const OUTPUT: &str = "main";
/// Start-up limits: the output's first playhead, then the first block from engine A.
pub const WARMUP: Duration = Duration::from_secs(15);
/// How far ahead of the output's playhead the stand-in engines render, in blocks (300 ms).
pub const LOOKAHEAD_BLOCKS: u64 = aired_ring::DEFAULT_LOOKAHEAD_BLOCKS;
/// Blocks the output may have played but not yet written to its tap when it is stopped. The
/// output drains its tap queue every 50 ms (5 blocks); 30 (300 ms) also covers a late drain
/// and the time the polite stop takes to arrive. It only ever forgives loss at the very end of
/// a run: an output that died within 300 ms of the stop goes uncounted.
pub const TAIL_ALLOWANCE_BLOCKS: u64 = 30;

/// How to start an output process.
#[derive(Clone, Debug)]
pub struct OutputSpec {
    pub backend: String,
    pub host_api: Option<String>,
    /// Device name: an exact case-insensitive match wins, else the first name containing it.
    pub device: String,
    pub period_frames: u32,
    /// 1-based channel for left; right goes to the next one.
    pub first_channel: u16,
    pub exclusive: bool,
}

impl OutputSpec {
    /// `aired-output` arguments for `station` in runtime directory `rt`.
    pub fn args(&self, rt: &Path, station: &str) -> Vec<String> {
        let mut a: Vec<String> = [
            "--runtime-dir",
            &rt.display().to_string(),
            "--station",
            station,
            "--name",
            OUTPUT,
            "--backend",
            &self.backend,
            "--device",
            &self.device,
            "--period-frames",
            &self.period_frames.to_string(),
            "--first-channel",
            &self.first_channel.to_string(),
            // The bake-off reads every played block from the tap.
            "--tap",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        if let Some(h) = &self.host_api {
            a.extend(["--host-api".to_owned(), h.clone()]);
        }
        if self.exclusive {
            a.push("--exclusive".to_owned());
        }
        a
    }
}

/// `aired-testsource` arguments: `role` is a, b, fallback or live; `signal` program, fallback, ...
pub fn engine_args(rt: &Path, station: &str, role: &str, signal: &str) -> Vec<String> {
    let ahead = LOOKAHEAD_BLOCKS.to_string();
    [
        "--runtime-dir",
        &rt.display().to_string(),
        "--station",
        station,
        "--role",
        role,
        "--signal",
        signal,
        "--lookahead-blocks",
        &ahead,
    ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect()
}

/// Which engines a station runs.
#[derive(Clone, Debug)]
pub enum Engines {
    /// `aired-testsource` for A and B (the program signal) and for the fallback (its signal).
    StandIn,
    /// `aired-engine` A and B over a station directory (see [`crate::content`]), and
    /// `aired-fallback` playing its `fallback/` folder.
    Real {
        station_dir: PathBuf,
        /// When the log starts (Unix ns): the engines write nothing before it.
        program_from_ns: u64,
        /// TEST ONLY: given to both engines as `--test-abort-on-item`.
        abort_on_item: Option<String>,
    },
}

impl Engines {
    /// `stand-in` or `real`, as results and reports name them.
    pub fn name(&self) -> &'static str {
        match self {
            Engines::StandIn => "stand-in",
            Engines::Real { .. } => "real",
        }
    }

    /// The binary and arguments for `role` (a, b or fallback) of `station` in `rt`.
    pub fn child(&self, rt: &Path, station: &str, role: &str) -> (&'static str, Vec<String>) {
        let Engines::Real { station_dir, abort_on_item, .. } = self else {
            let signal = if role == "fallback" { "fallback" } else { "program" };
            return ("aired-testsource", engine_args(rt, station, role, signal));
        };
        let mut a: Vec<String> = vec!["--runtime-dir".into(), rt.display().to_string(), "--station".into(), station.into()];
        let bin = if role == "fallback" {
            a.extend(["--audio-dir".into(), station_dir.join("fallback").display().to_string()]);
            "aired-fallback"
        } else {
            a.extend(["--role".into(), role.into(), "--station-dir".into(), station_dir.display().to_string()]);
            if let Some(item) = abort_on_item {
                a.extend(["--test-abort-on-item".into(), item.clone()]);
            }
            "aired-engine"
        };
        a.extend(["--lookahead-blocks".into(), LOOKAHEAD_BLOCKS.to_string()]);
        (bin, a)
    }

    /// How long to wait for engine A's first block: [`WARMUP`], plus the time left until the
    /// log starts.
    pub fn warmup(&self) -> Duration {
        match self {
            Engines::StandIn => WARMUP,
            Engines::Real { program_from_ns, .. } => {
                WARMUP + Duration::from_nanos(program_from_ns.saturating_sub(aired_ring::wall_ns()))
            }
        }
    }

    /// What each block of a run that played `taps` should have held: the program signal for
    /// stand-ins; for real engines, the fault-free reference render (`aired-render --checksums`,
    /// run now, so with the final skip list) of the blocks from the first engine A record to the
    /// last record.
    pub fn expected(&self, taps: &[TapRecord], stop: &dyn Fn() -> bool) -> Result<Box<dyn Expected>, String> {
        let Engines::Real { station_dir, .. } = self else { return Ok(Box::new(StandInProgram::new())) };
        let first = taps.iter().position(|r| r.source == Source::EngineA).unwrap_or(taps.len());
        let from = &taps[first..];
        let lo = from.iter().map(|r| r.block_index).min().unwrap_or(0);
        let hi = from.iter().map(|r| r.block_index + 1).max().unwrap_or(0);
        Ok(Box::new(content::render_reference(station_dir, lo..hi, stop)?))
    }
}

/// The stand-in engines' program: [`render_block`] of [`Signal::Program`], checksummed.
pub struct StandInProgram {
    buf: RefCell<Vec<f32>>,
}

impl StandInProgram {
    pub fn new() -> StandInProgram {
        StandInProgram { buf: RefCell::new(vec![0.0f32; Geometry::program(SAMPLE_RATE).block_samples()]) }
    }
}

impl Default for StandInProgram {
    fn default() -> Self {
        StandInProgram::new()
    }
}

impl Expected for StandInProgram {
    fn checksum(&self, block: u64) -> Option<u64> {
        let mut b = self.buf.borrow_mut();
        render_block(Signal::Program, block, Geometry::program(SAMPLE_RATE), &mut b);
        Some(checksum(&b))
    }
}

/// How long a child asked to stop gets to exit before it is killed. An output drains its tap one
/// last time and logs `stopped`; an engine clears its in-flight record, so a teardown never reads
/// as a crash to the next engine of that role (a hard kill inside a decoder call would).
pub const STOP_GRACE: Duration = Duration::from_secs(2);

/// Asks every child in `kids` that is still running to stop (SIGTERM; on Windows CTRL_BREAK to
/// its own process group), waits up to `grace` for all of them to exit, then kills and reaps
/// whatever is left. Fault injection does not use this: its kills are hard on purpose.
pub fn stop_politely(kids: &mut [&mut Child], grace: Duration) {
    let mut asked = Vec::new();
    for (i, c) in kids.iter_mut().enumerate() {
        if matches!(c.try_wait(), Ok(None)) && ask_to_stop(c.id()) {
            asked.push(i);
        }
    }
    if !asked.is_empty() {
        wait_for(|| asked.iter().all(|&i| !matches!(kids[i].try_wait(), Ok(None))), grace);
    }
    for c in kids.iter_mut() {
        faults::kill(c);
    }
}

/// Child processes. [`Procs::stop_all`] (also run on drop, so on error or panic) first stops
/// every `aired-output` child politely (see [`stop_politely`]), so no played block is missing
/// from the tap, then the other children (engines, fallback) the same way. The outputs go first,
/// so an output never plays an engine-less tail.
///
/// The output logs its xrun count every 50 ms and a final count before `stopped`; only an
/// output that is killed (not stopped politely) can leave its last 50 ms of xruns unreported.
#[derive(Default)]
pub struct Procs {
    kids: Vec<Kid>,
}

struct Kid {
    name: String,
    bin: String,
    child: Child,
}

impl Procs {
    pub fn new() -> Procs {
        Procs::default()
    }

    /// Starts `bin` from the binaries directory under the label `name`.
    pub fn start(&mut self, name: &str, bin: &str, args: &[String]) -> Result<(), String> {
        let child = spawn(bin, args).map_err(|e| format!("starting {bin} ({name}): {e}"))?;
        self.kids.push(Kid { name: name.to_owned(), bin: bin.to_owned(), child });
        Ok(())
    }

    /// Whether the child labelled `name` is still running.
    pub fn running(&mut self, name: &str) -> bool {
        self.kids
            .iter_mut()
            .find(|k| k.name == name)
            .is_some_and(|k| matches!(k.child.try_wait(), Ok(None)))
    }

    /// Stops every output politely (all at once), then every other child the same way.
    pub fn stop_all(&mut self) {
        let (mut outputs, mut others): (Vec<&mut Kid>, Vec<&mut Kid>) =
            self.kids.iter_mut().partition(|k| k.bin == "aired-output");
        stop_politely(&mut outputs.iter_mut().map(|k| &mut k.child).collect::<Vec<_>>(), STOP_GRACE);
        stop_politely(&mut others.iter_mut().map(|k| &mut k.child).collect::<Vec<_>>(), STOP_GRACE);
        self.kids.clear();
    }
}

/// Asks process `pid` to stop the way Ctrl-C would. False if that could not be sent.
#[cfg(unix)]
pub fn ask_to_stop(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else { return false };
    if pid <= 0 {
        return false;
    }
    // SAFETY: kill takes plain integers; the pid is our own unreaped child (checked running
    // just before), so it cannot belong to another process.
    unsafe { libc::kill(pid, libc::SIGTERM) == 0 }
}

/// Asks process `pid` to stop the way Ctrl-C would: CTRL_BREAK to its process group (children
/// are started in their own group, see `procs::spawn`). Fails when the harness has no console.
#[cfg(windows)]
pub fn ask_to_stop(pid: u32) -> bool {
    use windows::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent};
    // SAFETY: takes plain integers; the group id is our own running child's pid, which is the
    // id of the process group it was created with.
    unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid).is_ok() }
}

#[cfg(not(any(unix, windows)))]
pub fn ask_to_stop(_pid: u32) -> bool {
    false
}

impl Drop for Procs {
    fn drop(&mut self) {
        self.stop_all();
    }
}

/// A runtime directory, removed (with everything in it) on drop. Drop it after the [`Procs`]
/// using it, so the children are gone and their files closed first.
pub struct RunDir(PathBuf);

impl RunDir {
    /// Creates `<results>/run-<stamp>-<pid>`.
    pub fn create(results: &Path, stamp: &str) -> Result<RunDir, String> {
        let p = results.join(format!("run-{stamp}-{}", std::process::id()));
        std::fs::create_dir_all(&p).map_err(|e| format!("cannot create {}: {e}", p.display()))?;
        Ok(RunDir(p))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// A fresh subdirectory (for one run of several).
    pub fn sub(&self, name: &str) -> Result<PathBuf, String> {
        let p = self.0.join(name);
        std::fs::create_dir_all(&p).map_err(|e| format!("cannot create {}: {e}", p.display()))?;
        Ok(p)
    }
}

impl Drop for RunDir {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.0) {
            if e.kind() != std::io::ErrorKind::NotFound {
                eprintln!("aired-bakeoff: cannot remove {}: {e}", self.0.display());
            }
        }
    }
}

/// One station's output files.
pub struct Station {
    pub name: String,
    pub rt: PathBuf,
    pub ctl: PathBuf,
    pub tap: PathBuf,
    pub events: PathBuf,
}

impl Station {
    pub fn new(rt: &Path, name: &str) -> Result<Station, String> {
        let e = |e: aired_ring::RingError| e.to_string();
        Ok(Station {
            name: name.to_owned(),
            rt: rt.to_path_buf(),
            ctl: ctl_path(rt, name, OUTPUT).map_err(e)?,
            tap: tap_path(rt, name, OUTPUT).map_err(e)?,
            events: events_path(rt, name, OUTPUT).map_err(e)?,
        })
    }

    /// Whether the output has published a playhead (its stream is running).
    pub fn published(&self) -> bool {
        ControlBlock::open(&self.ctl).ok().and_then(|c| c.snapshot()).is_some()
    }

    pub fn taps(&self) -> Vec<TapRecord> {
        read_taps(&std::fs::read(&self.tap).unwrap_or_default())
    }

    pub fn events(&self) -> Vec<Value> {
        read_events(&self.events)
    }

    /// The output's events in a few words: each kind with its count, in first-seen order, and
    /// the last `open_failed` detail (why it could not open), e.g.
    /// `open_failed ×16 (last: null: no such device: "x")`.
    pub fn event_summary(&self) -> String {
        summarise_events(&self.events())
    }

    pub fn event_kinds(&self) -> Vec<String> {
        self.events().iter().map(|e| e["kind"].as_str().unwrap_or("?").to_owned()).collect()
    }

    /// Starts the output (labelled `<station>-output`) and waits up to [`WARMUP`] for its
    /// playhead; then starts `engines` in `roles` (a, b, fallback; labelled `<station>-<role>`)
    /// and waits up to [`Engines::warmup`] for the first block from engine A. `stop` ends the
    /// waits early (an Err).
    pub fn start(
        &self,
        procs: &mut Procs,
        spec: &OutputSpec,
        engines: &Engines,
        roles: &[&str],
        stop: &dyn Fn() -> bool,
    ) -> Result<(), String> {
        procs.start(&format!("{}-output", self.name), "aired-output", &spec.args(&self.rt, &self.name))?;
        if !wait_for(|| stop() || self.published(), WARMUP) || stop() {
            return Err(format!("the output never started playing; its events: {}", self.event_summary()));
        }
        for role in roles {
            let (bin, args) = engines.child(&self.rt, &self.name, role);
            procs.start(&format!("{}-{role}", self.name), bin, &args)?;
        }
        let playing = wait_for(|| stop() || self.taps().iter().any(|r| r.source == Source::EngineA), engines.warmup());
        if !playing || stop() {
            return Err(format!("the output never played engine A; its events: {}", self.event_summary()));
        }
        Ok(())
    }

    /// The first `opened` event's detail, parsed.
    pub fn opened(&self) -> Option<Value> {
        opened_detail(&self.events())
    }

    /// Xruns the output reported.
    pub fn xruns(&self) -> u64 {
        xruns_total(&self.events())
    }
}

/// See [`Station::event_summary`].
pub fn summarise_events(events: &[Value]) -> String {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for e in events {
        let k = e["kind"].as_str().unwrap_or("?");
        match counts.iter_mut().find(|(n, _)| n == k) {
            Some((_, c)) => *c += 1,
            None => counts.push((k.to_owned(), 1)),
        }
    }
    if counts.is_empty() {
        return "none".to_owned();
    }
    let mut s = counts
        .iter()
        .map(|(k, c)| if *c == 1 { k.clone() } else { format!("{k} ×{c}") })
        .collect::<Vec<_>>()
        .join(", ");
    if let Some(why) = events.iter().rev().find(|e| e["kind"] == "open_failed").and_then(|e| e["detail"].as_str()) {
        s += &format!(" (last open_failed: {why})");
    }
    s
}

/// The detail of the first `opened` event, parsed (it is a JSON object written as a string).
pub fn opened_detail(events: &[Value]) -> Option<Value> {
    events
        .iter()
        .find(|e| e["kind"] == "opened")
        .and_then(|e| e["detail"].as_str())
        .and_then(|d| serde_json::from_str::<Value>(d).ok())
        .filter(Value::is_object)
}

/// `latency_ms` from an `opened` detail (None if the backend did not know it).
pub fn latency_ms(detail: &Value) -> Option<f64> {
    detail.get("latency_ms").and_then(Value::as_f64)
}

/// The sum of the `delta`s in the output's `xruns` events (0 if there are none). Each output
/// process counts from 0 (its count spans device reopens, not process restarts), so in a run
/// whose output is restarted the highest `total` would hold only one process's share; the
/// deltas add up across all of them. Xruns a killed output had not logged yet are not seen.
pub fn xruns_total(events: &[Value]) -> u64 {
    events
        .iter()
        .filter(|e| e["kind"] == "xruns")
        .filter_map(|e| e["detail"].as_str())
        .filter_map(|d| serde_json::from_str::<Value>(d).ok())
        .filter_map(|d| d["delta"].as_u64())
        .sum()
}

impl Station {
    /// Everything measured about this station once it has been stopped at `stop_ns`: whether
    /// it opened (and on what, with what latency), its xruns after start-up (`xruns_at_start`
    /// are those reported before the measuring began), the [`Played`] fields (stalls judged
    /// against `period_frames`, the period asked for, blocks against `expected`), any
    /// device-choice warning, and whether its output was still running at the end.
    pub fn figures(
        &self,
        stop_ns: u64,
        xruns_at_start: u64,
        running_at_end: bool,
        period_frames: u32,
        expected: &dyn Expected,
    ) -> serde_json::Map<String, Value> {
        let events = self.events();
        let opened = opened_detail(&events);
        let p = played_with(&self.taps(), stop_ns, stall_slack_ns(period_frames, SAMPLE_RATE), expected);
        let mut m = serde_json::Map::new();
        m.insert("opened".into(), Value::Bool(opened.is_some()));
        m.insert("latency_ms".into(), serde_json::json!(opened.as_ref().and_then(latency_ms)));
        m.insert("device_opened".into(), opened.unwrap_or(Value::Null));
        m.insert("xruns".into(), serde_json::json!(xruns_total(&events).saturating_sub(xruns_at_start)));
        m.insert("xruns_at_start".into(), serde_json::json!(xruns_at_start));
        if let Value::Object(p) = serde_json::json!(p) {
            m.extend(p);
        }
        let warning = device_warning(&events);
        if let Some(w) = &warning {
            println!("aired-bakeoff: WARNING: {w}");
        }
        m.insert("device_warning".into(), serde_json::json!(warning));
        m.insert("output_running_at_end".into(), Value::Bool(running_at_end));
        m
    }
}

/// The detail of the output's first `device_ambiguous` event: `--device` matched more than
/// one device and the output chose one (see `aired_sound::choose_device`).
pub fn device_warning(events: &[Value]) -> Option<String> {
    events
        .iter()
        .find(|e| e["kind"] == "device_ambiguous")
        .map(|e| e["detail"].as_str().unwrap_or("?").to_owned())
}

/// What the numbers in a result mean; written into its `settings.notes`.
pub const NOTES: [&str; 10] = [
    "lost_blocks are counted from the first block played from engine A to when the harness stopped the output; they include tail_lost_blocks (after the last tap record, less 30 blocks)",
    "stalled_blocks are how far the output fell behind real time, counted cumulatively (a pause leaves no index gap, as the output resumes at the next index; a steadily slow output counts too): the harness follows how much audio the output fetched ahead of the wall clock, forgiving up to two periods plus 20 ms. off_air_ms is wall-clock time with nothing on air: the stalled time plus the air time lost blocks took, each moment once. It is not lost + stalled, which counts a freeze and the catch-up burst after it twice; blocks the output skipped or fetched to catch up are lost program but take no air time. max_callback_gap_ms is the longest wall-clock gap between consecutive records; played_blocks_per_second is 100 at real time",
    "xruns exclude the start-up window; xruns_at_start are those reported before the measuring began. xruns are whatever the backend reports: cpal reports none on WASAPI output and PortAudio's WASAPI host never flags an output underflow, so 0 xruns on WASAPI means nothing; stalled_blocks still see a device that stops calling back",
    "latency_ms is as each backend defines it and is not comparable between backends: cpal reports one callback's frames, PortAudio the output latency the host API claims, null one period",
    "audio thread priority differs by build, not by library: cpal is built without its `realtime` feature, so its callback threads run at normal priority on every host; PortAudio's WASAPI host raises its own thread through MMCSS, and its ALSA host does not (rtSched off). Loaded rows on Windows are therefore tilted against cpal",
    "engines render 30 blocks (300 ms, 14 400 frames at 48 kHz) ahead; a device callback asking for more than the engines have ready gets silence for the rest, booked as lost blocks, so a period must stay well under 300 ms (the bake-off measures 64 to 1024 frames). Distrust lost counts when the events show cpal fell back to the host's default buffer size, which can be far larger than the period asked for",
    "rings are memory-mapped files in the runtime directory under the results directory (a real disk), not locked in memory; the disk load writes to the same disk, so disk-load rows measure this IPC placement as well as the sound layer",
    "tap wall times are taken in the audio callback when the block is fetched, i.e. before it reaches the speaker by up to latency_ms",
    "the disk load's read-back mostly hits the page cache; its writes and flushes reach the disk. load_disk_mb is the size of its file, not the traffic: it rewrites and rereads that file as fast as it can (load_disk_mb_moved says how much moved)",
    "unplug: seconds_to_audio runs to the first engine A/B record after the reopening `opened` event, which the output logs just after starting the stream, so it can be a few ms late",
];

/// What a run played, from its first program block (start-up silence before the engines have
/// seen the output's playhead is not a loss) to when the harness stopped the output.
#[derive(Serialize, Debug, Clone, Copy, Default, PartialEq)]
pub struct Played {
    /// Tap records in the file.
    pub records: u64,
    /// Records from the first engine A record on.
    pub records_analysed: u64,
    /// Whether engine A was ever played (if not, nothing is analysed and nothing counts).
    pub program_played: bool,
    /// Lost blocks, including `tail_lost_blocks`.
    pub lost_blocks: u64,
    pub fallback_blocks: u64,
    /// Fallback blocks where the reference has no audio either (a hole in the program; not a
    /// loss, not in `fallback_blocks`). Always 0 with stand-in engines.
    pub gap_fallback_blocks: u64,
    /// Engine A and B records whose checksum was the expected one.
    pub engine_blocks_matched: u64,
    pub mismatched_blocks: u64,
    pub out_of_order_blocks: u64,
    /// Loss after the last record, less [`TAIL_ALLOWANCE_BLOCKS`].
    pub tail_lost_blocks: u64,
    /// How far the output fell behind real time, in blocks (not part of `lost_blocks`).
    pub stalled_blocks: u64,
    /// Time with nothing on air, in ms, tail included (see [`crate::analyze::analyze`]).
    pub off_air_ms: f64,
    pub max_callback_gap_ms: Option<f64>,
    pub played_blocks_per_second: Option<f64>,
}

/// Counts what `taps` lost and stalled (see [`crate::analyze::analyze`] for the definitions,
/// `slack_ns` for stalls), against the stand-in program signal, given when the output was
/// stopped.
pub fn played(taps: &[TapRecord], stop_wall_ns: u64, slack_ns: u64) -> Played {
    played_with(taps, stop_wall_ns, slack_ns, &StandInProgram::new())
}

/// [`played`], against `expected`.
pub fn played_with(taps: &[TapRecord], stop_wall_ns: u64, slack_ns: u64, expected: &dyn Expected) -> Played {
    let first = taps.iter().position(|r| r.source == Source::EngineA).unwrap_or(taps.len());
    let from = &taps[first..];
    let c: Counts = count(from, expected, slack_ns);
    let (tail, _) = tail_loss(from, &[], stop_wall_ns, TAIL_ALLOWANCE_BLOCKS);
    let t = timing(from);
    Played {
        records: taps.len() as u64,
        records_analysed: from.len() as u64,
        program_played: !from.is_empty(),
        lost_blocks: c.lost_blocks + tail,
        fallback_blocks: c.fallback_blocks,
        gap_fallback_blocks: gap_fallback_blocks(from, expected),
        engine_blocks_matched: engine_blocks_matched(from, expected),
        mismatched_blocks: c.mismatched_blocks,
        out_of_order_blocks: c.out_of_order_blocks,
        tail_lost_blocks: tail,
        stalled_blocks: c.stalled_blocks(),
        off_air_ms: (c.off_air_ns + tail * 10_000_000) as f64 / 1e6,
        max_callback_gap_ms: t.max_callback_gap_ms,
        played_blocks_per_second: t.played_blocks_per_second,
    }
}

/// Waits `d`, in slices of at most 50 ms, returning early (false) when `stop` says so.
pub fn sleep_unless(d: Duration, stop: &dyn Fn() -> bool) -> bool {
    let end = std::time::Instant::now() + d;
    loop {
        if stop() {
            return false;
        }
        let left = end.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return true;
        }
        std::thread::sleep(left.min(Duration::from_millis(50)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ev(kind: &str, detail: &str) -> Value {
        json!({ "wall_ns": 1, "kind": kind, "detail": detail })
    }

    #[test]
    fn latency_comes_from_the_first_opened_detail() {
        let events = [
            ev("open_failed", "no such device"),
            ev("opened", r#"{"backend":"null","latency_ms":5.333,"period_frames":256}"#),
            ev("opened", r#"{"backend":"null","latency_ms":9.0}"#),
        ];
        let d = opened_detail(&events).unwrap();
        assert_eq!(latency_ms(&d), Some(5.333));
        // Unknown latency is null in the detail.
        let d = opened_detail(&[ev("opened", r#"{"latency_ms":null}"#)]).unwrap();
        assert_eq!(latency_ms(&d), None);
        // Not opened, or a detail that is not a JSON object: nothing.
        assert!(opened_detail(&[ev("open_failed", "x")]).is_none());
        assert!(opened_detail(&[ev("opened", "plain text")]).is_none());
        assert!(opened_detail(&[json!({ "kind": "opened" })]).is_none());
    }

    #[test]
    fn events_summarised() {
        let events = [ev("open_failed", "a"), ev("open_failed", "no such device"), ev("opened", "{}"), ev("xruns", "{}")];
        assert_eq!(summarise_events(&events), "open_failed ×2, opened, xruns (last open_failed: no such device)");
        assert_eq!(summarise_events(&[]), "none");
    }

    #[test]
    fn xruns_add_up_across_output_restarts() {
        let events = [
            ev("xruns", r#"{"delta":2,"total":2}"#),
            ev("opened", "{}"),
            ev("xruns", r#"{"delta":3,"total":5}"#),
            ev("xruns", "garbage"),
            // A restarted output process counts from 0 again.
            ev("xruns", r#"{"delta":1,"total":1}"#),
        ];
        assert_eq!(xruns_total(&events), 6);
        assert_eq!(xruns_total(&[]), 0);
    }

    #[test]
    fn output_args_carry_channel_and_host_api() {
        let spec = OutputSpec {
            backend: "cpal".into(),
            host_api: Some("ASIO".into()),
            device: "focusrite".into(),
            period_frames: 128,
            first_channel: 3,
            exclusive: true,
        };
        let a = spec.args(Path::new("/rt"), "s2");
        let pos = |f: &str| a.iter().position(|x| x == f).unwrap();
        assert_eq!(a[pos("--first-channel") + 1], "3");
        assert_eq!(a[pos("--period-frames") + 1], "128");
        assert_eq!(a[pos("--host-api") + 1], "ASIO");
        assert_eq!(a[pos("--station") + 1], "s2");
        assert!(a.contains(&"--exclusive".to_owned()));
    }

    #[test]
    fn played_counts_from_the_first_program_block() {
        let g = Geometry::program(SAMPLE_RATE);
        let mut b = vec![0.0f32; g.block_samples()];
        let rec = |i: u64, source: Source, b: &mut Vec<f32>| {
            render_block(Signal::Program, i, g, b);
            TapRecord { block_index: i, source, checksum: checksum(b), wall_ns: 1_000_000_000 + i * 10_000_000 }
        };
        let mut taps = vec![rec(0, Source::Silence, &mut b), rec(1, Source::Silence, &mut b)];
        taps.extend((2..10).map(|i| rec(i, Source::EngineA, &mut b)));
        taps.extend((12..20).map(|i| rec(i, Source::EngineA, &mut b)));
        let stop = taps.last().unwrap().wall_ns + 5 * 10_000_000;
        let slack = stall_slack_ns(256, SAMPLE_RATE);
        let p = played(&taps, stop, slack);
        assert_eq!(p.records, 18);
        assert_eq!(p.engine_blocks_matched, 16);
        assert_eq!(p.records_analysed, 16);
        assert!(p.program_played);
        assert_eq!((p.lost_blocks, p.tail_lost_blocks, p.stalled_blocks), (2, 0, 0));
        assert_eq!(p.max_callback_gap_ms, Some(30.0));
        // Stopped 1 s after the last record: 100 blocks less the allowance are lost too.
        let p = played(&taps, taps.last().unwrap().wall_ns + 100 * 10_000_000, slack);
        let tail = 100 - TAIL_ALLOWANCE_BLOCKS;
        assert_eq!(tail, 70);
        assert_eq!((p.lost_blocks, p.tail_lost_blocks), (2 + tail, tail));
        // No program at all: nothing analysed, flagged.
        let p = played(&taps[..2], stop, slack);
        assert!(!p.program_played);
        assert_eq!(p.lost_blocks, 0);
        // The output paused 500 ms between blocks 15 and 16: no index gap; the pause less the
        // slack and one block (40.7 ms) is stalled.
        let mut paused = taps.clone();
        for r in paused.iter_mut().filter(|r| r.block_index >= 16) {
            r.wall_ns += 500_000_000;
        }
        let p = played(&paused, paused.last().unwrap().wall_ns, slack);
        assert_eq!((p.lost_blocks, p.stalled_blocks), (2, 47));
        // Off air: the stall, plus the 2 lost blocks' 20 ms (taken in real time).
        assert!((p.off_air_ms - (510.0 - 40.666_666 + 20.0)).abs() < 1e-3, "{p:?}");
    }

    #[test]
    fn real_engines_are_the_engine_and_fallback_binaries() {
        let real = Engines::Real {
            station_dir: PathBuf::from("/st"),
            program_from_ns: 0,
            abort_on_item: Some("mp3".into()),
        };
        let (bin, a) = real.child(Path::new("/rt"), "s", "b");
        assert_eq!(bin, "aired-engine");
        let pos = |a: &[String], f: &str| a.iter().position(|x| x == f).unwrap();
        assert_eq!(a[pos(&a, "--role") + 1], "b");
        assert_eq!(a[pos(&a, "--test-abort-on-item") + 1], "mp3");
        assert_eq!(PathBuf::from(&a[pos(&a, "--station-dir") + 1]), PathBuf::from("/st"));
        let (bin, a) = real.child(Path::new("/rt"), "s", "fallback");
        assert_eq!(bin, "aired-fallback");
        assert_eq!(PathBuf::from(&a[pos(&a, "--audio-dir") + 1]), Path::new("/st").join("fallback"));
        assert!(!a.contains(&"--test-abort-on-item".to_owned()));
        let (bin, a) = Engines::StandIn.child(Path::new("/rt"), "s", "fallback");
        assert_eq!(bin, "aired-testsource");
        assert_eq!(a[pos(&a, "--signal") + 1], "fallback");
        assert_eq!((Engines::StandIn.name(), real.name()), ("stand-in", "real"));
        assert_eq!(Engines::StandIn.warmup(), WARMUP);
    }

    #[test]
    fn ambiguous_device_is_warned() {
        assert_eq!(device_warning(&[ev("opened", "{}")]), None);
        let events = [ev("device_ambiguous", "\"x\" matches 2 devices"), ev("opened", "{}")];
        assert_eq!(device_warning(&events).as_deref(), Some("\"x\" matches 2 devices"));
    }
}
