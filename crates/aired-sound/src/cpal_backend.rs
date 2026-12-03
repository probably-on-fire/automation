//! cpal backend: every cpal host compiled in for this OS.
//!
//! Device ids are `"<host>:<device name>"`, where `<host>` is cpal's host name (`"WASAPI"`,
//! `"ALSA"`, `"JACK"`, `"PipeWire"`, `"CoreAudio"`, ...). Only devices that can play `f32`
//! are listed, because that is the only format this backend opens; raw ALSA `hw:` devices
//! usually offer no f32, so use their `plughw:` twins. ALSA's `null` PCM is never listed: it
//! has no clock and would let an output render as fast as the CPU allows.
//!
//! Linux hosts: ALSA always, JACK always (skipped when no server runs). PipeWire only when
//! aired-sound is built with `--features aired-sound/pipewire`, which needs libpipewire-0.3-dev
//! headers compatible with 0.3.53 (Ubuntu 24.04 or newer). Without it, PipeWire systems are
//! reached through their ALSA or JACK compatibility layers.

use crate::{
    Backend, BackendKind, DeviceInfo, EventFn, OutputStream, RenderFn, SoundError, StreamConfig,
    StreamEvent,
};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, ErrorKind, HostId, SampleFormat, SupportedBufferSize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

/// Longest one host's device listing may take before it is skipped (a host whose server
/// never answers must not hang `devices()`).
const LIST_TIMEOUT: Duration = Duration::from_secs(5);
/// Passed to cpal when building a stream; not every host honours it.
const BUILD_TIMEOUT: Duration = Duration::from_secs(5);
/// How long to wait for cpal to hand back the callbacks of a stream it refused to build.
const RECOVER_TIMEOUT: Duration = Duration::from_secs(1);

/// Hosts whose listing timed out and whose listing thread has not returned yet. Such a host
/// is skipped until its thread returns, so a hung host leaks at most one thread.
static HUNG: Mutex<Vec<HostId>> = Mutex::new(Vec::new());

pub(crate) struct CpalBackend;

impl CpalBackend {
    pub(crate) fn new() -> Self {
        Self
    }
}

pub(crate) fn device_id(host: &str, name: &str) -> String {
    format!("{host}:{name}")
}

/// Splits `"<host>:<device name>"`; the name may itself contain ':'.
pub(crate) fn split_device_id(id: &str) -> Option<(&str, &str)> {
    id.split_once(':').filter(|(h, n)| !h.is_empty() && !n.is_empty())
}

/// What an error from cpal's stream error callback means for us.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StreamFault {
    Xrun,
    Lost,
    Other,
}

pub(crate) fn classify(kind: ErrorKind) -> StreamFault {
    match kind {
        ErrorKind::Xrun => StreamFault::Xrun,
        // The stream cannot play on: the device or its server went away, or the stream was
        // invalidated (e.g. the device's sample rate changed) and must be rebuilt.
        ErrorKind::DeviceNotAvailable
        | ErrorKind::HostUnavailable
        | ErrorKind::StreamInvalidated => StreamFault::Lost,
        _ => StreamFault::Other,
    }
}

/// The event for a stream error; `None` for an underrun (counted, not reported).
pub(crate) fn stream_event(err: &cpal::Error) -> Option<StreamEvent> {
    match classify(err.kind()) {
        StreamFault::Xrun => None,
        StreamFault::Lost => Some(StreamEvent::DeviceLost(err.to_string())),
        StreamFault::Other => Some(StreamEvent::Error(err.to_string())),
    }
}

pub(crate) fn sound_error(what: &str, err: &cpal::Error) -> SoundError {
    match err.kind() {
        ErrorKind::UnsupportedConfig => {
            SoundError::UnsupportedConfig(format!("{what}: unsupported configuration: {err}"))
        }
        _ => SoundError::Backend(format!("{what}: {err}")),
    }
}

fn host_by_name(name: &str) -> Option<HostId> {
    cpal::available_hosts().into_iter().find(|h| h.name().eq_ignore_ascii_case(name))
}

type ConfigRange = cpal::SupportedStreamConfigRange;

fn f32_output_ranges(dev: &cpal::Device) -> Vec<ConfigRange> {
    match dev.supported_output_configs() {
        Ok(it) => it.filter(|r| r.sample_format() == SampleFormat::F32).collect(),
        Err(_) => Vec::new(),
    }
}

/// Devices never offered, matched on cpal's per-host device id (for ALSA: the PCM name, not
/// its localized description).
pub(crate) fn hidden_device(host_name: &str, cpal_device_id: &str) -> bool {
    host_name == "ALSA" && cpal_device_id == "null"
}

/// The device's name and f32 output ranges, if this backend can use it.
fn usable(host: HostId, dev: &cpal::Device) -> Option<(String, Vec<ConfigRange>)> {
    let cpal_id = dev.id().ok()?;
    if hidden_device(host.name(), cpal_id.id()) {
        return None;
    }
    let name = dev.description().ok()?.name().to_string();
    let ranges = f32_output_ranges(dev);
    if ranges.iter().all(|r| r.channels() == 0) {
        return None;
    }
    Some((name, ranges))
}

fn describe(host: HostId, dev: &cpal::Device) -> Option<DeviceInfo> {
    let (name, ranges) = usable(host, dev)?;
    let max_output_channels = ranges.iter().map(|r| r.channels()).max().unwrap_or(0);
    let supports = |rate: u32| {
        ranges.iter().any(|r| r.min_sample_rate() <= rate && rate <= r.max_sample_rate())
    };
    let default_sample_rate = match dev.default_output_config() {
        Ok(c) => c.sample_rate(),
        Err(_) if supports(48_000) => 48_000,
        Err(_) => ranges[0].max_sample_rate(),
    };
    Some(DeviceInfo {
        backend: BackendKind::Cpal,
        host_api: host.name().to_string(),
        id: device_id(host.name(), &name),
        name,
        max_output_channels,
        default_sample_rate,
        supports_44k1: supports(44_100),
        supports_48k: supports(48_000),
    })
}

fn list_host(host: HostId) -> Vec<DeviceInfo> {
    let Ok(h) = cpal::host_from_id(host) else { return Vec::new() };
    let Ok(devs) = h.output_devices() else { return Vec::new() };
    let mut out: Vec<DeviceInfo> = Vec::new();
    for dev in devs {
        if let Some(info) = describe(host, &dev) {
            // Two devices with the same name share an id; only the first can be opened.
            if !out.iter().any(|d| d.id == info.id) {
                out.push(info);
            }
        }
    }
    out
}

/// Lists one host on a helper thread; gives up (and skips the host) after `LIST_TIMEOUT`.
fn list_host_guarded(host: HostId) -> Vec<DeviceInfo> {
    let hung = || HUNG.lock().unwrap_or_else(|e| e.into_inner());
    if hung().contains(&host) {
        return Vec::new();
    }
    let done = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let thread_done = done.clone();
    let spawned = std::thread::Builder::new().name("aired-cpal-list".into()).spawn(move || {
        let _ = tx.send(list_host(host));
        let mut h = hung();
        thread_done.store(true, Ordering::SeqCst);
        h.retain(|x| *x != host);
    });
    if spawned.is_err() {
        return Vec::new();
    }
    match rx.recv_timeout(LIST_TIMEOUT) {
        Ok(devs) => devs,
        Err(_) => {
            // Same lock as the thread's: either it has finished, or it is marked hung and
            // will unmark itself when it returns.
            let mut h = hung();
            if !done.load(Ordering::SeqCst) && !h.contains(&host) {
                h.push(host);
            }
            Vec::new()
        }
    }
}

/// Owns a callback inside a cpal closure; if cpal drops the closure without using it (a
/// refused build), the callback is sent back so the next attempt can use it.
struct Carry<T: Send + 'static> {
    item: Option<T>,
    back: mpsc::Sender<T>,
}

impl<T: Send + 'static> Drop for Carry<T> {
    fn drop(&mut self) {
        if let Some(item) = self.item.take() {
            let _ = self.back.send(item);
        }
    }
}

fn carry<T: Send + 'static>(item: T) -> (Carry<T>, mpsc::Receiver<T>) {
    let (back, rx) = mpsc::channel();
    (Carry { item: Some(item), back }, rx)
}

fn build(
    dev: &cpal::Device,
    config: cpal::StreamConfig,
    render: RenderFn,
    events: EventFn,
    xruns: Arc<AtomicU64>,
) -> Result<cpal::Stream, (cpal::Error, Option<(RenderFn, EventFn)>)> {
    let (mut r, r_back) = carry(render);
    let (mut e, e_back) = carry(events);
    let data = move |data: &mut cpal::Data, _: &cpal::OutputCallbackInfo| {
        // Audio thread: no allocation, locks or I/O here.
        match (data.as_slice_mut::<f32>(), r.item.as_mut()) {
            (Some(buf), Some(render)) => {
                buf.fill(0.0);
                render(buf);
            }
            // Not f32 (cannot happen: we ask for f32) or no renderer: play silence.
            _ => data.bytes_mut().fill(0),
        }
    };
    let error = move |err: cpal::Error| {
        if classify(err.kind()) == StreamFault::Xrun {
            xruns.fetch_add(1, Ordering::Relaxed);
            return;
        }
        if let (Some(ev), Some(events)) = (stream_event(&err), e.item.as_mut()) {
            events(ev);
        }
    };
    let built =
        dev.build_output_stream_raw(config, SampleFormat::F32, data, error, Some(BUILD_TIMEOUT));
    match built {
        Ok(s) => Ok(s),
        Err(err) => {
            let back = r_back
                .recv_timeout(RECOVER_TIMEOUT)
                .ok()
                .zip(e_back.recv_timeout(RECOVER_TIMEOUT).ok());
            Err((err, back))
        }
    }
}

/// Builds with the host's default buffer size and, only if that succeeds, sends `note` (the
/// buffer-size fallback notice). `events` sits behind a Mutex here so the note can be sent after
/// the stream owns it; the lock is taken only on rare stream errors (never for xruns, never in
/// the data callback).
fn build_default_with_note(
    dev: &cpal::Device,
    config: cpal::StreamConfig,
    render: RenderFn,
    events: EventFn,
    xruns: Arc<AtomicU64>,
    note: StreamEvent,
) -> Result<cpal::Stream, cpal::Error> {
    let shared = Arc::new(Mutex::new(events));
    let fwd = shared.clone();
    let ev: EventFn = Box::new(move |e| (fwd.lock().unwrap_or_else(|p| p.into_inner()))(e));
    let stream = build(dev, config, render, ev, xruns).map_err(|(e, _)| e)?;
    (shared.lock().unwrap_or_else(|p| p.into_inner()))(note);
    Ok(stream)
}

impl Backend for CpalBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Cpal
    }

    fn devices(&self) -> Result<Vec<DeviceInfo>, SoundError> {
        Ok(cpal::available_hosts().into_iter().flat_map(list_host_guarded).collect())
    }

    fn open_output(
        &self,
        device_id: &str,
        cfg: &StreamConfig,
        render: RenderFn,
        events: EventFn,
        xruns: Arc<AtomicU64>,
    ) -> Result<Box<dyn OutputStream>, SoundError> {
        if cfg.exclusive {
            return Err(SoundError::UnsupportedConfig(
                "exclusive mode is unsupported by the cpal backend".into(),
            ));
        }
        if cfg.channels == 0 || cfg.period_frames == 0 || cfg.sample_rate == 0 {
            return Err(SoundError::UnsupportedConfig(
                "zero sample rate, channels or period is unsupported".into(),
            ));
        }
        let no_such = || SoundError::NoSuchDevice(device_id.to_string());
        let (host_name, name) = split_device_id(device_id).ok_or_else(no_such)?;
        let host_id = host_by_name(host_name).ok_or_else(no_such)?;
        let host = cpal::host_from_id(host_id).map_err(|e| sound_error(host_id.name(), &e))?;
        // The same device `devices()` listed under this id: the first usable one with the name.
        let (dev, ranges) = host
            .output_devices()
            .map_err(|e| sound_error(host_id.name(), &e))?
            .find_map(|d| match usable(host_id, &d) {
                Some((n, ranges)) if n == name => Some((d, ranges)),
                _ => None,
            })
            .ok_or_else(no_such)?;

        let rate_ok = |r: &ConfigRange| {
            r.min_sample_rate() <= cfg.sample_rate && cfg.sample_rate <= r.max_sample_rate()
        };
        let wanted = ranges.iter().find(|r| r.channels() == cfg.channels && rate_ok(r));
        let Some(range) = wanted else {
            let msg = if ranges.is_empty() {
                format!("{device_id}: f32 output is unsupported")
            } else if !ranges.iter().any(rate_ok) {
                format!("{device_id}: sample rate {} Hz is unsupported", cfg.sample_rate)
            } else {
                format!(
                    "{device_id}: {} channels at {} Hz is unsupported",
                    cfg.channels, cfg.sample_rate
                )
            };
            return Err(SoundError::UnsupportedConfig(msg));
        };
        let fixed_ok = match *range.buffer_size() {
            SupportedBufferSize::Range { min, max } => {
                min <= cfg.period_frames && cfg.period_frames <= max
            }
            SupportedBufferSize::Unknown => true,
        };
        let config = |buffer_size| cpal::StreamConfig {
            channels: cfg.channels,
            sample_rate: cfg.sample_rate,
            buffer_size,
        };
        let fallback_note = |why: &str| {
            StreamEvent::Error(format!(
                "info: fixed buffer size refused ({} frames: {why}); \
                 using the host's default buffer size",
                cfg.period_frames
            ))
        };

        let stream = if fixed_ok {
            let fixed = config(BufferSize::Fixed(cfg.period_frames));
            match build(&dev, fixed, render, events, xruns.clone()) {
                Ok(s) => s,
                // The host refused the fixed size after all: retry with its default size; if
                // that fails too, the buffer size was not the reason, so report the first error.
                Err((err, Some((render, events))))
                    if err.kind() == ErrorKind::UnsupportedConfig =>
                {
                    let note = fallback_note(&err.to_string());
                    let default = config(BufferSize::Default);
                    build_default_with_note(&dev, default, render, events, xruns, note)
                        .map_err(|_| sound_error(device_id, &err))?
                }
                Err((err, None)) if err.kind() == ErrorKind::UnsupportedConfig => {
                    return Err(SoundError::Backend(format!(
                        "{device_id}: fixed buffer size refused ({err}) and cpal did not hand \
                         back the callbacks within {RECOVER_TIMEOUT:?}; not retried"
                    )));
                }
                Err((err, _)) => return Err(sound_error(device_id, &err)),
            }
        } else {
            let why = format!("outside the device's range {:?}", range.buffer_size());
            let default = config(BufferSize::Default);
            build_default_with_note(&dev, default, render, events, xruns, fallback_note(&why))
                .map_err(|e| sound_error(device_id, &e))?
        };
        Ok(Box::new(CpalStream { stream: Some(stream), sample_rate: cfg.sample_rate }))
    }
}

struct CpalStream {
    /// `None` once stopped. Dropping a cpal stream stops its callbacks.
    stream: Option<cpal::Stream>,
    sample_rate: u32,
}

impl OutputStream for CpalStream {
    fn start(&mut self) -> Result<(), SoundError> {
        let s = self
            .stream
            .as_ref()
            .ok_or_else(|| SoundError::Backend("stream already stopped".into()))?;
        s.play().map_err(|e| sound_error("starting stream", &e))
    }

    fn stop(&mut self) {
        if let Some(s) = self.stream.take() {
            let _ = s.pause();
            drop(s);
        }
    }

    /// One period, as cpal reports it (frames per callback). The real output latency is higher:
    /// ALSA buffers two periods, and the hardware and driver add their own.
    fn latency_ms(&self) -> Option<f64> {
        let frames = self.stream.as_ref()?.buffer_size().ok()?;
        Some(f64::from(frames) * 1000.0 / f64::from(self.sample_rate))
    }
}

impl Drop for CpalStream {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::{carry, device_id, hidden_device, sound_error, split_device_id, stream_event};
    use crate::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    #[test]
    fn device_id_round_trips() {
        let id = device_id("ALSA", "Default ALSA Output (currently PulseAudio Sound Server)");
        assert_eq!(id, "ALSA:Default ALSA Output (currently PulseAudio Sound Server)");
        assert_eq!(
            split_device_id(&id),
            Some(("ALSA", "Default ALSA Output (currently PulseAudio Sound Server)"))
        );
        // Names may contain ':'; only the first one separates the host.
        assert_eq!(split_device_id("ALSA:hw:CARD=0,DEV=0"), Some(("ALSA", "hw:CARD=0,DEV=0")));
        assert_eq!(split_device_id("WASAPI"), None);
        assert_eq!(split_device_id(":x"), None);
        assert_eq!(split_device_id("JACK:"), None);
    }

    #[test]
    fn alsa_null_pcm_is_hidden() {
        assert!(hidden_device("ALSA", "null"));
        assert!(!hidden_device("ALSA", "default"));
        assert!(!hidden_device("ALSA", "pulse"));
        assert!(!hidden_device("ALSA", "nullx"));
        assert!(!hidden_device("JACK", "null"));
        assert!(!hidden_device("WASAPI", "null"));
    }

    #[test]
    fn carry_hands_back_an_unused_callback() {
        let (c, back) = carry(7u32);
        drop(c);
        assert_eq!(back.try_recv(), Ok(7));
        // Once the receiver is gone, dropping is silent.
        let (c, back) = carry(8u32);
        drop(back);
        drop(c);
    }

    #[test]
    fn stream_errors_map_to_events() {
        use cpal::{Error, ErrorKind};
        assert_eq!(stream_event(&Error::new(ErrorKind::Xrun)), None);
        let lost = [ErrorKind::DeviceNotAvailable, ErrorKind::HostUnavailable];
        for k in lost.into_iter().chain([ErrorKind::StreamInvalidated]) {
            let ev = stream_event(&Error::new(k));
            assert!(matches!(ev, Some(StreamEvent::DeviceLost(_))), "{k:?}");
        }
        let other = [ErrorKind::BackendError, ErrorKind::DeviceChanged, ErrorKind::RealtimeDenied];
        for k in other.into_iter().chain([ErrorKind::DeviceBusy, ErrorKind::Other]) {
            assert!(matches!(stream_event(&Error::new(k)), Some(StreamEvent::Error(_))), "{k:?}");
        }
        assert_eq!(
            stream_event(&Error::with_message(ErrorKind::DeviceNotAvailable, "unplugged")),
            Some(StreamEvent::DeviceLost("unplugged".into()))
        );
    }

    #[test]
    fn build_errors_map_to_sound_errors() {
        use cpal::{Error, ErrorKind};
        let e = sound_error("ALSA:x", &Error::new(ErrorKind::UnsupportedConfig));
        let ok = matches!(&e, SoundError::UnsupportedConfig(m) if m.contains("unsupported"));
        assert!(ok, "{e:?}");
        let e = sound_error("ALSA:x", &Error::new(ErrorKind::DeviceBusy));
        assert!(matches!(e, SoundError::Backend(_)));
    }

    fn try_open(id: &str, exclusive: bool) -> Result<Box<dyn OutputStream>, SoundError> {
        let b = backend(BackendKind::Cpal, NullOptions::default()).unwrap();
        let cfg = StreamConfig { sample_rate: 48_000, channels: 2, period_frames: 480, exclusive };
        b.open_output(id, &cfg, Box::new(|_| {}), Box::new(|_| {}), Arc::new(AtomicU64::new(0)))
    }

    #[test]
    fn exclusive_is_unsupported() {
        let r = try_open("ALSA:x", true);
        let ok =
            matches!(r, Err(SoundError::UnsupportedConfig(ref m)) if m.contains("unsupported"));
        assert!(ok);
    }

    #[test]
    fn unknown_host_is_no_such_device() {
        for id in ["NoSuchHost:dev", "no-colon"] {
            assert!(matches!(try_open(id, false), Err(SoundError::NoSuchDevice(_))), "{id}");
        }
    }

    /// The default host's default output device, as listed by `devices()`.
    fn default_output(devs: &[DeviceInfo]) -> Option<DeviceInfo> {
        use cpal::traits::{DeviceTrait, HostTrait};
        let host = cpal::default_host();
        let default = host.default_output_device()?.id().ok()?;
        // The default device can describe itself differently from its entry in the listing
        // (ALSA: "Default Audio Device"), so find that entry by cpal's own id.
        let listed =
            host.output_devices().ok()?.find(|d| d.id().ok().as_ref() == Some(&default))?;
        let id = device_id(host.id().name(), listed.description().ok()?.name());
        devs.iter().find(|d| d.id == id).cloned()
    }

    #[test]
    #[ignore = "needs a real sound device"]
    fn cpal_lists_at_least_one_output() {
        let b = backend(BackendKind::Cpal, NullOptions::default()).unwrap();
        let t0 = Instant::now();
        let devs = b.devices().unwrap();
        eprintln!("hosts {:?}; listed in {:?}", cpal::available_hosts(), t0.elapsed());
        for d in &devs {
            eprintln!(
                "{} | {} | {} ch | default {} Hz | 44.1k {} | 48k {}",
                d.host_api, d.id, d.max_output_channels, d.default_sample_rate, d.supports_44k1,
                d.supports_48k
            );
        }
        assert!(!devs.is_empty(), "no output devices");
        for d in &devs {
            assert_eq!(d.backend, BackendKind::Cpal);
            assert!(d.max_output_channels >= 1, "{} has no output channels", d.id);
        }
    }

    #[test]
    #[ignore = "needs a real sound device"]
    fn cpal_plays_one_second_of_silence() {
        let b = backend(BackendKind::Cpal, NullOptions::default()).unwrap();
        let devs = b.devices().unwrap();
        let dev = default_output(&devs).expect("a default output device");
        let rate = dev.default_sample_rate;
        let cfg = StreamConfig {
            sample_rate: rate,
            channels: 2.min(dev.max_output_channels),
            period_frames: rate / 100,
            exclusive: false,
        };
        let channels = u64::from(cfg.channels);
        let frames = Arc::new(AtomicU64::new(0));
        let f = frames.clone();
        let render: RenderFn = Box::new(move |buf: &mut [f32]| {
            buf.fill(0.0);
            f.fetch_add(buf.len() as u64 / channels, Ordering::Relaxed);
        });
        let events: EventFn = Box::new(|e| eprintln!("event: {e:?}"));
        let mut s =
            b.open_output(&dev.id, &cfg, render, events, Arc::new(AtomicU64::new(0))).unwrap();
        s.start().unwrap();
        // Count from the first callback so stream start-up time does not count against it.
        let wait = Instant::now() + Duration::from_secs(5);
        while frames.load(Ordering::Relaxed) == 0 {
            assert!(Instant::now() < wait, "render never called");
            std::thread::sleep(Duration::from_millis(1));
        }
        let n0 = frames.load(Ordering::Relaxed);
        let t0 = Instant::now();
        std::thread::sleep(Duration::from_secs(1));
        let n = frames.load(Ordering::Relaxed) - n0;
        let secs = t0.elapsed().as_secs_f64();
        let latency = s.latency_ms();
        s.stop();
        eprintln!("{}: {n} frames in {secs:.3} s at {rate} Hz, latency {latency:?} ms", dev.id);
        let want = 0.9 * f64::from(rate) * secs;
        assert!(n as f64 >= want, "only {n} frames in {secs:.3} s at {rate} Hz");
    }
}
