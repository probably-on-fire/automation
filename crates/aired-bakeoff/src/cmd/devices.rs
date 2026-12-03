//! `devices`: every device of every compiled backend. A backend that is not compiled in is
//! listed as such and skipped; one that fails to list its devices is recorded with the error.

use super::{Ctx, ResultsArg};
use aired_sound::{BackendKind, DeviceInfo, NullOptions, SoundError};
use serde_json::{Value, json};

#[derive(clap::Args)]
pub struct DevicesArgs {
    #[command(flatten)]
    pub results: ResultsArg,
}

pub fn devices(args: &DevicesArgs) -> Result<bool, String> {
    let ctx = Ctx::new("devices", args.results.results_dir.as_deref())?;
    let mut backends: Vec<Value> = Vec::new();
    let mut all: Vec<DeviceInfo> = Vec::new();
    for (kind, name) in [(BackendKind::Cpal, "cpal"), (BackendKind::PortAudio, "portaudio"), (BackendKind::Null, "null")] {
        let listed = match aired_sound::backend(kind, NullOptions::default()) {
            Err(SoundError::NotCompiled(_)) => {
                println!("{name}: not compiled in; skipped");
                backends.push(json!({ "backend": name, "compiled": false }));
                continue;
            }
            Err(e) => Err(e),
            Ok(b) => b.devices(),
        };
        match listed {
            Ok(devs) => {
                backends.push(json!({ "backend": name, "compiled": true, "devices": devs.len() }));
                all.extend(devs);
            }
            Err(e) => {
                eprintln!("aired-bakeoff devices: {name}: {e}");
                backends.push(json!({ "backend": name, "compiled": true, "error": e.to_string() }));
            }
        }
    }
    println!("{:<10} {:<16} {:>8} {:>8}  name", "backend", "host API", "channels", "rate");
    for d in &all {
        let backend = format!("{:?}", d.backend).to_lowercase();
        println!("{backend:<10} {:<16} {:>8} {:>8}  {}", d.host_api, d.max_output_channels, d.default_sample_rate, d.name);
    }
    let mut m = serde_json::Map::new();
    m.insert("test".into(), json!("devices"));
    m.insert("host".into(), json!(ctx.host));
    m.insert("started_wall_ns".into(), json!(ctx.started_ns));
    m.insert("backends".into(), json!(backends));
    m.insert("devices".into(), json!(all));
    ctx.write("all", Some("all"), m)?;
    Ok(true)
}
