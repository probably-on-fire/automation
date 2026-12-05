//! The interactive tests: `channels` and `unplug` ask a person at the keyboard.
//!
//! Choices made here:
//! - `channels` plays the program tone (engine A) for 3 s on each stereo pair (1–2, 3–4, ...;
//!   a last odd channel is skipped), stops it, then asks. With `--no-prompt`, or when stdin is
//!   not a terminal, it plays every pair and records the open result with `"heard": "not
//!   asked"`. Answers are `yes`, `no`, or `no answer` (end of input or Ctrl-C). It exits 1 when
//!   no pair opened (the result file is written anyway). A harness failure part-way ends the
//!   run with the pairs so far written and the error in the failing pair.
//! - `unplug` needs a terminal; without one it says so and exits (code 1) before starting
//!   anything. It waits up to 2 minutes for the output's `device_lost` event, then up to 2
//!   minutes for an `opened` event after it on the same device (same host API and device name
//!   as the first `opened`; not the device id, which for PortAudio is an index that can move
//!   when devices are re-enumerated), then for the first engine A/B tap record after that
//!   `opened`.
//!   `seconds_to_reopen` is device_lost → that `opened` (mostly the person's replug delay);
//!   `seconds_to_audio` is device_lost → that first record. If the output reopened on a
//!   different device, that is recorded and neither figure is given. It keeps playing 5 s more
//!   so the recovery's losses are counted.

use super::measure::{exit_ok, notes};
use super::{Ctx, Prompter, ResultsArg, Target, stopping};
use aired_bakeoff::procs::wait_for;
use aired_bakeoff::station::{Engines, Procs, StandInProgram, Station, opened_detail, sleep_unless};
use aired_output::{Source, TapRecord};
use aired_ring::wall_ns;
use serde_json::{Map, Value, json};
use std::io::IsTerminal;
use std::path::Path;
use std::time::{Duration, Instant};

const TONE: Duration = Duration::from_secs(3);
const UNPLUG_WAIT: Duration = Duration::from_secs(120);
const AFTER_RECOVERY: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------------------------
// channels

#[derive(clap::Args)]
pub struct ChannelsArgs {
    #[command(flatten)]
    pub target: Target,
    #[arg(long, default_value_t = 256, value_parser = clap::value_parser!(u32).range(1..))]
    pub period_frames: u32,
    /// Play every pair but ask nothing.
    #[arg(long)]
    pub no_prompt: bool,
    #[command(flatten)]
    pub results: ResultsArg,
}

/// First channels of the stereo pairs of a card with `channels` outputs.
fn pairs(channels: u16) -> Vec<u16> {
    (1..channels).step_by(2).collect()
}

/// One pair in runtime directory `rt`: play, stop, ask.
fn channel_pair(args: &ChannelsArgs, first: u16, rt: &Path, prompter: Option<&Prompter>) -> Result<Map<String, Value>, String> {
    let outputs = format!("{}–{}", first, first + 1);
    let st = Station::new(rt, "channels")?;
    let mut procs = Procs::new();
    println!("aired-bakeoff channels: playing the program tone on outputs {outputs} for {} s", TONE.as_secs());
    let started = st.start(&mut procs, &args.target.spec(args.period_frames, first), &Engines::StandIn, &["a"], &stopping);
    let x0 = st.xruns();
    let mut measured = 0.0;
    let mut interrupted = stopping();
    if started.is_ok() && !interrupted {
        let t = Instant::now();
        interrupted = !sleep_unless(TONE, &stopping);
        measured = t.elapsed().as_secs_f64();
    }
    let running = procs.running("channels-output");
    let stop_ns = wall_ns();
    procs.stop_all();
    let heard = match (prompter, &started) {
        (Some(pr), Ok(())) if !interrupted => match pr.yes_no(&format!("Did you hear the tone on outputs {outputs}?")) {
            Some(true) => "yes",
            Some(false) => "no",
            None => "no answer",
        },
        _ => "not asked",
    };
    if let Err(e) = &started {
        eprintln!("aired-bakeoff channels: outputs {outputs}: {e}");
    }
    let mut m = Map::new();
    m.insert("outputs".into(), json!(outputs));
    m.insert("first_channel".into(), json!(first));
    m.extend(st.figures(stop_ns, x0, running, args.period_frames, &StandInProgram::new()));
    m.insert("heard".into(), json!(heard));
    m.insert("measured_seconds".into(), json!(measured));
    m.insert("interrupted".into(), json!(interrupted));
    m.insert("error".into(), json!(started.err()));
    Ok(m)
}

pub fn channels(args: &ChannelsArgs) -> Result<bool, String> {
    let prompt = !args.no_prompt && std::io::stdin().is_terminal();
    if !args.no_prompt && !prompt {
        println!("aired-bakeoff channels: stdin is not a terminal; asking nothing (as with --no-prompt)");
    }
    let ctx = Ctx::new("channels", args.results.results_dir.as_deref())?;
    let mut m = ctx.header(&args.target, json!({ "period_frames": args.period_frames, "prompted": prompt, "notes": notes() }));
    let info = match args.target.device_info() {
        Ok(i) => i,
        Err(e) => {
            m.insert("error".into(), json!(e));
            m.insert("pairs".into(), json!([]));
            ctx.write_for(&args.target, m)?;
            return Err(e);
        }
    };
    let prompter = prompt.then(Prompter::new);
    let run = ctx.run_dir()?;
    let mut out: Vec<Value> = Vec::new();
    for first in pairs(info.max_output_channels) {
        if stopping() {
            break;
        }
        match run.sub(&format!("ch{first}")).and_then(|rt| channel_pair(args, first, &rt, prompter.as_ref())) {
            Ok(p) => out.push(Value::Object(p)),
            Err(e) => {
                out.push(json!({
                    "outputs": format!("{}–{}", first, first + 1),
                    "first_channel": first,
                    "opened": false,
                    "interrupted": false,
                    "measured_seconds": 0.0,
                    "error": e,
                }));
                break;
            }
        }
    }
    let any_opened = out.iter().any(|p| p["opened"] == true);
    m.insert("channels".into(), json!(info.max_output_channels));
    m.insert(
        "device_opened".into(),
        out.iter().find_map(|p| p.get("device_opened").filter(|o| o.is_object()).cloned()).unwrap_or(Value::Null),
    );
    m.insert("interrupted".into(), json!(stopping() || out.iter().any(|p| p["interrupted"] == true)));
    m.insert("pairs".into(), json!(out));
    drop(run);
    ctx.write_for(&args.target, m)?;
    Ok(exit_ok("channels", any_opened))
}

// ---------------------------------------------------------------------------------------------
// unplug

#[derive(clap::Args)]
pub struct UnplugArgs {
    #[command(flatten)]
    pub target: Target,
    #[arg(long, default_value_t = 256, value_parser = clap::value_parser!(u32).range(1..))]
    pub period_frames: u32,
    #[command(flatten)]
    pub results: ResultsArg,
}

/// What the events and taps say about a device loss and recovery so far.
#[derive(Debug, Default, Clone, PartialEq)]
struct Recovery {
    /// The first `device_lost` after the first `opened`: wall time and detail.
    lost: Option<(u64, String)>,
    /// The first `opened` after it: wall time and detail.
    reopened: Option<(u64, Value)>,
    /// Whether that reopen is on the original device (None until it happened).
    same_device: Option<bool>,
    /// The first engine A/B record after a reopen on the same device.
    audio_at: Option<u64>,
}

impl Recovery {
    fn seconds_to_reopen(&self) -> Option<f64> {
        let (lost, _) = self.lost.as_ref()?;
        let (at, _) = self.reopened.as_ref()?;
        (self.same_device == Some(true)).then(|| (at - lost) as f64 / 1e9)
    }

    fn seconds_to_audio(&self) -> Option<f64> {
        let (lost, _) = self.lost.as_ref()?;
        Some((self.audio_at? - lost) as f64 / 1e9)
    }

    /// Nothing more to wait for: audio is back, or it reopened elsewhere.
    fn settled(&self) -> bool {
        self.audio_at.is_some() || self.same_device == Some(false)
    }
}

/// Whether two `opened` details name the same device: the same host API and device name. Not
/// the device id: PortAudio's is its index in the current listing, which can change when a
/// device is unplugged and the list is re-enumerated.
fn same_device(a: &Value, b: &Value) -> bool {
    let name = |v: &Value| v["device"].as_str().map(str::to_owned);
    let api = |v: &Value| v["host_api"].as_str().map(str::to_owned);
    name(a).is_some() && name(a) == name(b) && api(a) == api(b)
}

fn wall(e: &Value) -> Option<u64> {
    e["wall_ns"].as_u64()
}

fn detail(e: &Value) -> Option<Value> {
    e["detail"].as_str().and_then(|d| serde_json::from_str::<Value>(d).ok()).filter(Value::is_object)
}

fn recovery(events: &[Value], taps: &[TapRecord]) -> Recovery {
    let mut r = Recovery::default();
    let Some(first) = events.iter().position(|e| e["kind"] == "opened") else { return r };
    let Some(original) = detail(&events[first]) else { return r };
    let Some(lost_i) = events[first..].iter().position(|e| e["kind"] == "device_lost").map(|i| i + first) else {
        return r;
    };
    let Some(lost_at) = wall(&events[lost_i]) else { return r };
    r.lost = Some((lost_at, events[lost_i]["detail"].as_str().unwrap_or("").to_owned()));
    let reopen = events[lost_i..].iter().find(|e| e["kind"] == "opened" && wall(e).is_some_and(|w| w > lost_at));
    let Some(reopen) = reopen else { return r };
    let (Some(at), Some(d)) = (wall(reopen), detail(reopen)) else { return r };
    let same = same_device(&original, &d);
    r.reopened = Some((at, d));
    r.same_device = Some(same);
    if same {
        r.audio_at = taps
            .iter()
            .find(|t| t.wall_ns > at && matches!(t.source, Source::EngineA | Source::EngineB))
            .map(|t| t.wall_ns);
    }
    r
}

pub fn unplug(args: &UnplugArgs) -> Result<bool, String> {
    if !std::io::stdin().is_terminal() {
        return Err("unplug asks a person to unplug and replug the card: run it from a terminal \
                    (stdin is not a terminal); nothing was started"
            .to_owned());
    }
    let ctx = Ctx::new("unplug", args.results.results_dir.as_deref())?;
    let run = ctx.run_dir()?;
    let st = Station::new(run.path(), "unplug")?;
    let mut procs = Procs::new();
    let mut m = ctx.header(&args.target, json!({ "period_frames": args.period_frames, "notes": notes() }));
    let t0 = Instant::now();
    let started = st.start(
        &mut procs,
        &args.target.spec(args.period_frames, 1),
        &Engines::StandIn,
        &["a", "b", "fallback"],
        &stopping,
    );
    let x0 = st.xruns();
    let mut error: Option<String> = started.err();
    let mut rec = Recovery::default();
    if error.is_none() {
        println!("aired-bakeoff unplug: playing. Unplug the card now (waiting up to {} s).", UNPLUG_WAIT.as_secs());
        wait_for(
            || {
                rec = recovery(&st.events(), &[]);
                rec.lost.is_some() || stopping()
            },
            UNPLUG_WAIT,
        );
        match &rec.lost {
            None => error = Some("the output never reported the device lost".to_owned()),
            Some((_, why)) => {
                println!("aired-bakeoff unplug: device lost ({why}). Plug it back in now (waiting up to {} s).", UNPLUG_WAIT.as_secs());
                wait_for(
                    || {
                        rec = recovery(&st.events(), &st.taps());
                        rec.settled() || stopping()
                    },
                    UNPLUG_WAIT,
                );
                if rec.same_device == Some(false) {
                    let other = rec.reopened.as_ref().and_then(|(_, d)| d["device"].as_str()).unwrap_or("?");
                    error = Some(format!("the output reopened on a different device: {other}"));
                } else if let Some(s) = rec.seconds_to_audio() {
                    println!("aired-bakeoff unplug: audio again after {s:.2} s");
                    sleep_unless(AFTER_RECOVERY, &stopping);
                } else {
                    error = Some("no audio from the same device after it was lost".to_owned());
                }
            }
        }
    }
    let interrupted = stopping();
    let running = procs.running("unplug-output");
    let stop_ns = wall_ns();
    procs.stop_all();
    rec = recovery(&st.events(), &st.taps());
    m.extend(st.figures(stop_ns, x0, running, args.period_frames, &StandInProgram::new()));
    // The original device, not a later reopen.
    m.insert("device_opened".into(), opened_detail(&st.events()).unwrap_or(Value::Null));
    m.insert("device_lost_seen".into(), json!(rec.lost.is_some()));
    m.insert("device_lost_wall_ns".into(), json!(rec.lost.as_ref().map(|l| l.0)));
    m.insert("device_lost_detail".into(), json!(rec.lost.as_ref().map(|l| l.1.clone())));
    m.insert("reopened".into(), json!(rec.reopened.is_some()));
    m.insert("reopened_same_device".into(), json!(rec.same_device));
    m.insert("reopened_device".into(), rec.reopened.as_ref().map_or(Value::Null, |(_, d)| d.clone()));
    m.insert("seconds_to_reopen".into(), json!(rec.seconds_to_reopen()));
    m.insert("seconds_to_audio".into(), json!(rec.seconds_to_audio()));
    m.insert("measured_seconds".into(), json!(t0.elapsed().as_secs_f64()));
    m.insert("interrupted".into(), json!(interrupted));
    m.insert("error".into(), json!(error));
    drop(procs);
    drop(run);
    ctx.write_for(&args.target, m)?;
    Ok(!interrupted && error.is_none())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_pairs() {
        assert_eq!(pairs(2), vec![1]);
        assert_eq!(pairs(3), vec![1]);
        assert_eq!(pairs(8), vec![1, 3, 5, 7]);
        assert!(pairs(1).is_empty());
        assert!(pairs(0).is_empty());
    }

    const S: u64 = 1_000_000_000;

    fn opened(at: u64, id: &str, name: &str) -> Value {
        let d = json!({ "device_id": id, "device": name, "host_api": "ALSA", "latency_ms": 5.0 }).to_string();
        json!({ "wall_ns": at, "kind": "opened", "detail": d })
    }

    fn lost(at: u64) -> Value {
        json!({ "wall_ns": at, "kind": "device_lost", "detail": "stalled: no audio callbacks for 3 s" })
    }

    fn tap(at: u64, source: Source) -> TapRecord {
        TapRecord { block_index: at / 10_000_000, source, checksum: 0, wall_ns: at }
    }

    #[test]
    fn recovery_on_the_same_device() {
        let events = [
            opened(S, "usb:1", "Focusrite"),
            json!({ "wall_ns": 5 * S, "kind": "open_failed", "detail": "gone" }),
            lost(4 * S),
            opened(10 * S, "usb:1", "Focusrite"),
        ];
        let taps = [
            tap(3 * S, Source::EngineA),
            // Silence right after the reopen, then program.
            tap(10 * S + 5_000_000, Source::Silence),
            tap(10 * S + 20_000_000, Source::EngineB),
        ];
        let r = recovery(&events, &taps);
        assert_eq!(r.lost.as_ref().map(|l| l.0), Some(4 * S));
        assert_eq!(r.same_device, Some(true));
        assert_eq!(r.audio_at, Some(10 * S + 20_000_000));
        assert_eq!(r.seconds_to_reopen(), Some(6.0));
        assert_eq!(r.seconds_to_audio(), Some(6.02));
        assert!(r.settled());
    }

    #[test]
    fn reopened_elsewhere_gives_no_figure() {
        let events = [opened(S, "usb:1", "Focusrite"), lost(4 * S), opened(6 * S, "hda:0", "Speakers")];
        let taps = [tap(7 * S, Source::EngineA)];
        let r = recovery(&events, &taps);
        assert_eq!(r.same_device, Some(false));
        assert_eq!(r.audio_at, None);
        assert_eq!(r.seconds_to_reopen(), None);
        assert_eq!(r.seconds_to_audio(), None);
        assert!(r.settled());
    }

    #[test]
    fn nothing_yet() {
        // Not lost yet.
        let r = recovery(&[opened(S, "usb:1", "F")], &[tap(2 * S, Source::EngineA)]);
        assert_eq!(r, Recovery::default());
        // Lost, not reopened: a program record after the loss but before any reopen does not
        // count as audio again.
        let r = recovery(&[opened(S, "usb:1", "F"), lost(4 * S)], &[tap(5 * S, Source::EngineA)]);
        assert!(r.lost.is_some() && r.reopened.is_none() && r.audio_at.is_none());
        assert!(!r.settled());
        // Reopened but only silence so far.
        let r = recovery(&[opened(S, "u", "F"), lost(4 * S), opened(6 * S, "u", "F")], &[tap(7 * S, Source::Silence)]);
        assert_eq!((r.same_device, r.audio_at), (Some(true), None));
        assert!(!r.settled());
    }

    #[test]
    fn same_device_is_host_api_and_name() {
        // PortAudio: the index moved after re-enumeration, same device.
        let a = json!({"device":"USB Audio","host_api":"ALSA","device_id":"3"});
        assert!(same_device(&a, &json!({"device":"USB Audio","host_api":"ALSA","device_id":"5"})));
        // Same index, another device: not the same.
        assert!(!same_device(&a, &json!({"device":"HDA Intel","host_api":"ALSA","device_id":"3"})));
        // Same name on another host API: not the same.
        assert!(!same_device(&a, &json!({"device":"USB Audio","host_api":"JACK","device_id":"3"})));
        assert!(!same_device(&json!({}), &json!({})));
    }

    #[test]
    fn recovery_on_a_moved_index_counts() {
        let events = [opened(S, "3", "USB Audio"), lost(4 * S), opened(6 * S, "5", "USB Audio")];
        let r = recovery(&events, &[tap(7 * S, Source::EngineA)]);
        assert_eq!(r.same_device, Some(true));
        assert_eq!(r.seconds_to_audio(), Some(3.0));
    }
}
