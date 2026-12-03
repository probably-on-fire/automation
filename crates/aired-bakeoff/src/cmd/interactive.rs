//! The interactive tests: `channels` and `unplug` ask a person at the keyboard.
//!
//! Choices made here:
//! - `channels` plays the program tone (engine A) for 3 s on each stereo pair (1–2, 3–4, ...;
//!   a last odd channel is skipped), stops it, then asks. With `--no-prompt`, or when stdin is
//!   not a terminal, it plays every pair and records the open result with `"heard": "not
//!   asked"`. Answers are `yes`, `no`, or `no answer` (end of input or Ctrl-C).
//! - `unplug` needs a terminal; without one it says so and exits (code 1) before starting
//!   anything. It waits up to 2 minutes for the output's `device_lost` event, then up to 2
//!   minutes for the first tap record written after it, and keeps playing 5 s more so the
//!   recovery's losses are counted.

use super::{Ctx, Prompter, ResultsArg, Target, stopping};
use aired_bakeoff::procs::wait_for;
use aired_bakeoff::station::{Procs, Station, latency_ms, played, sleep_unless};
use aired_ring::wall_ns;
use serde_json::{Value, json};
use std::io::IsTerminal;
use std::time::Duration;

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

pub fn channels(args: &ChannelsArgs) -> Result<bool, String> {
    let prompt = !args.no_prompt && std::io::stdin().is_terminal();
    if !args.no_prompt && !prompt {
        println!("aired-bakeoff channels: stdin is not a terminal; asking nothing (as with --no-prompt)");
    }
    let ctx = Ctx::new("channels", args.results.results_dir.as_deref())?;
    let mut m = ctx.header(&args.target, json!({ "period_frames": args.period_frames, "prompted": prompt }));
    let info = match args.target.device_info() {
        Ok(i) => i,
        Err(e) => {
            m.insert("error".into(), json!(e));
            ctx.write_for(&args.target, m)?;
            return Err(e);
        }
    };
    let prompter = prompt.then(Prompter::new);
    let run = ctx.run_dir()?;
    let mut out: Vec<Value> = Vec::new();
    let mut first_opened = Value::Null;
    for first in pairs(info.max_output_channels) {
        if stopping() {
            break;
        }
        let outputs = format!("{}–{}", first, first + 1);
        let st = Station::new(&run.sub(&format!("ch{first}"))?, "channels")?;
        let mut procs = Procs::new();
        println!("aired-bakeoff channels: playing the program tone on outputs {outputs} for {} s", TONE.as_secs());
        let started = st.start(&mut procs, &args.target.spec(args.period_frames, first), &[("a", "program")], &stopping);
        if started.is_ok() {
            sleep_unless(TONE, &stopping);
        }
        let stop_ns = wall_ns();
        procs.stop_all();
        let opened = st.opened();
        if first_opened.is_null() {
            if let Some(o) = &opened {
                first_opened = o.clone();
            }
        }
        let p = played(&st.taps(), stop_ns);
        let heard = match (&prompter, &started) {
            (Some(pr), Ok(())) => match pr.yes_no(&format!("Did you hear the tone on outputs {outputs}?")) {
                Some(true) => "yes",
                Some(false) => "no",
                None => "no answer",
            },
            _ => "not asked",
        };
        if let Err(e) = &started {
            eprintln!("aired-bakeoff channels: outputs {outputs}: {e}");
        }
        out.push(json!({
            "outputs": outputs,
            "first_channel": first,
            "opened": opened.is_some(),
            "program_played": p.program_played,
            "heard": heard,
            "xruns": st.xruns(),
            "lost_blocks": p.lost_blocks,
            "latency_ms": opened.as_ref().and_then(latency_ms),
            "error": started.err(),
        }));
    }
    m.insert("channels".into(), json!(info.max_output_channels));
    m.insert("device_opened".into(), first_opened);
    m.insert("pairs".into(), json!(out));
    drop(run);
    ctx.write_for(&args.target, m)?;
    Ok(!stopping())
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

/// Wall time of the first `device_lost` event.
fn device_lost(events: &[Value]) -> Option<(u64, String)> {
    events
        .iter()
        .find(|e| e["kind"] == "device_lost")
        .and_then(|e| Some((e["wall_ns"].as_u64()?, e["detail"].as_str().unwrap_or("").to_owned())))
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
    let mut m = ctx.header(&args.target, json!({ "period_frames": args.period_frames }));
    let started = st.start(
        &mut procs,
        &args.target.spec(args.period_frames, 1),
        &[("a", "program"), ("b", "program"), ("fallback", "fallback")],
        &stopping,
    );
    let mut error: Option<String> = started.err();
    let mut lost: Option<(u64, String)> = None;
    let mut back_ns: Option<u64> = None;
    if error.is_none() {
        println!("aired-bakeoff unplug: playing. Unplug the card now (waiting up to {} s).", UNPLUG_WAIT.as_secs());
        wait_for(
            || {
                lost = device_lost(&st.events());
                lost.is_some() || stopping()
            },
            UNPLUG_WAIT,
        );
        match &lost {
            None => error = Some("the output never reported the device lost".to_owned()),
            Some((at, why)) => {
                println!("aired-bakeoff unplug: device lost ({why}). Plug it back in now (waiting up to {} s).", UNPLUG_WAIT.as_secs());
                wait_for(
                    || {
                        back_ns = st.taps().iter().find(|r| r.wall_ns > *at).map(|r| r.wall_ns);
                        back_ns.is_some() || stopping()
                    },
                    UNPLUG_WAIT,
                );
                match back_ns {
                    Some(b) => {
                        println!("aired-bakeoff unplug: audio again after {:.2} s", (b - at) as f64 / 1e9);
                        sleep_unless(AFTER_RECOVERY, &stopping);
                    }
                    None => error = Some("no audio after the device was lost".to_owned()),
                }
            }
        }
    }
    let stop_ns = wall_ns();
    procs.stop_all();
    let p = played(&st.taps(), stop_ns);
    let events = st.events();
    let reopened = lost.as_ref().is_some_and(|(at, _)| {
        events.iter().any(|e| e["kind"] == "opened" && e["wall_ns"].as_u64().is_some_and(|w| w > *at))
    });
    m.insert("device_opened".into(), st.opened().unwrap_or(Value::Null));
    m.insert("device_lost_seen".into(), json!(lost.is_some()));
    m.insert("device_lost_wall_ns".into(), json!(lost.as_ref().map(|l| l.0)));
    m.insert("device_lost_detail".into(), json!(lost.as_ref().map(|l| l.1.clone())));
    m.insert("reopened".into(), json!(reopened));
    m.insert(
        "seconds_to_audio".into(),
        json!(lost.as_ref().zip(back_ns).map(|((at, _), b)| (b - at) as f64 / 1e9)),
    );
    m.insert("xruns".into(), json!(st.xruns()));
    if let Value::Object(p) = json!(p) {
        m.extend(p);
    }
    m.insert("error".into(), json!(error));
    drop(procs);
    drop(run);
    ctx.write_for(&args.target, m)?;
    Ok(!stopping())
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

    #[test]
    fn device_lost_is_the_first_one() {
        let ev = [
            json!({"wall_ns": 5, "kind": "opened", "detail": "{}"}),
            json!({"wall_ns": 9, "kind": "device_lost", "detail": "stalled"}),
            json!({"wall_ns": 12, "kind": "device_lost", "detail": "again"}),
        ];
        assert_eq!(device_lost(&ev), Some((9, "stalled".to_owned())));
        assert_eq!(device_lost(&ev[..1]), None);
    }
}
