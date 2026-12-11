//! Test-only null backend: renders in real time on a thread, no sound card.

use crate::{
    Backend, BackendKind, DeviceInfo, EventFn, NullOptions, OutputStream, RenderFn, SoundError,
    StreamConfig, StreamEvent,
};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub(crate) const NULL_ID: &str = "null:0";
const DEFAULT_RATES: [u32; 2] = [44_100, 48_000];
const MAX_CHANNELS: u16 = 8;
const DEFAULT_LOSS_MS: u64 = 1000;
/// The largest clock error the pretend card takes (10 %); more is clamped.
const MAX_RATE_PPM: f64 = 100_000.0;

#[derive(Default)]
struct Shared {
    /// Set by the first stream's `start()`; the loss clock for every stream of this backend.
    started: Mutex<Option<Instant>>,
}

pub(crate) struct NullBackend {
    opts: NullOptions,
    shared: Arc<Shared>,
}

impl NullBackend {
    pub(crate) fn new(opts: NullOptions) -> Self {
        Self { opts, shared: Arc::new(Shared::default()) }
    }

    fn loss_for(&self) -> Duration {
        Duration::from_millis(if self.opts.lose_device_for_ms == 0 {
            DEFAULT_LOSS_MS
        } else {
            self.opts.lose_device_for_ms
        })
    }

    fn rates(&self) -> Vec<u32> {
        if self.opts.rates.is_empty() { DEFAULT_RATES.to_vec() } else { self.opts.rates.clone() }
    }
}

impl Backend for NullBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Null
    }

    fn devices(&self) -> Result<Vec<DeviceInfo>, SoundError> {
        let rates = self.rates();
        Ok(vec![DeviceInfo {
            backend: BackendKind::Null,
            host_api: "null".into(),
            name: "Null Output".into(),
            id: NULL_ID.into(),
            max_output_channels: MAX_CHANNELS,
            default_sample_rate: if rates.contains(&48_000) { 48_000 } else { rates[0] },
            supports_44k1: rates.contains(&44_100),
            supports_48k: rates.contains(&48_000),
        }])
    }

    fn open_output(
        &self,
        device_id: &str,
        cfg: &StreamConfig,
        render: RenderFn,
        events: EventFn,
        _xruns: Arc<AtomicU64>,
    ) -> Result<Box<dyn OutputStream>, SoundError> {
        if device_id != NULL_ID {
            return Err(SoundError::NoSuchDevice(device_id.to_string()));
        }
        if let (Some(started), Some(after)) =
            (*self.shared.started.lock().unwrap(), self.opts.lose_device_after_ms)
        {
            let lost_at = started + Duration::from_millis(after);
            let now = Instant::now();
            if now >= lost_at && now < lost_at + self.loss_for() {
                return Err(SoundError::Backend("device gone".into()));
            }
        }
        if !self.rates().contains(&cfg.sample_rate) {
            return Err(SoundError::UnsupportedConfig(format!(
                "null device does not support {} Hz",
                cfg.sample_rate
            )));
        }
        if cfg.channels == 0 || cfg.period_frames == 0 {
            return Err(SoundError::UnsupportedConfig("zero channels or period".into()));
        }
        if cfg.channels > MAX_CHANNELS {
            return Err(SoundError::UnsupportedConfig(format!(
                "null device has {MAX_CHANNELS} channels, {} requested",
                cfg.channels
            )));
        }
        if let Some(only) = self.opts.only_channels.filter(|&c| c != cfg.channels) {
            return Err(SoundError::UnsupportedConfig(format!(
                "null device only plays {only} channels, {} requested",
                cfg.channels
            )));
        }
        let chunks: Vec<usize> = if self.opts.chunks.is_empty() {
            vec![cfg.period_frames as usize]
        } else {
            self.opts.chunks.iter().map(|&c| (c as usize).max(1)).collect()
        };
        Ok(Box::new(NullStream {
            cfg: cfg.clone(),
            chunks,
            lose_after: self.opts.lose_device_after_ms.map(Duration::from_millis),
            lose_for: self.loss_for(),
            rate_ppm: if self.opts.rate_ppm.is_finite() { self.opts.rate_ppm.clamp(-MAX_RATE_PPM, MAX_RATE_PPM) } else { 0.0 },
            underrun: self.opts.underrun_after_ms.map(|a| (Duration::from_millis(a), Duration::from_millis(self.opts.underrun_ms))),
            shared: self.shared.clone(),
            parts: Some((render, events)),
            stop: Arc::new((Mutex::new(false), Condvar::new())),
            thread: None,
        }))
    }
}

struct NullStream {
    cfg: StreamConfig,
    chunks: Vec<usize>,
    lose_after: Option<Duration>,
    lose_for: Duration,
    rate_ppm: f64,
    underrun: Option<(Duration, Duration)>,
    shared: Arc<Shared>,
    parts: Option<(RenderFn, EventFn)>,
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<JoinHandle<()>>,
}

impl OutputStream for NullStream {
    fn start(&mut self) -> Result<(), SoundError> {
        if self.thread.is_some() {
            return Ok(());
        }
        let Some((render, events)) = self.parts.take() else {
            return Err(SoundError::Backend("stream already stopped".into()));
        };
        // The first stream to start sets the loss clock for the whole backend.
        let started = *self.shared.started.lock().unwrap().get_or_insert_with(Instant::now);
        let job = Job {
            started,
            rate: u64::from(self.cfg.sample_rate),
            channels: usize::from(self.cfg.channels),
            chunks: self.chunks.clone(),
            lose_after: self.lose_after,
            lose_for: self.lose_for,
            rate_ppm: self.rate_ppm,
            underrun: self.underrun,
            stop: self.stop.clone(),
        };
        let t = std::thread::Builder::new()
            .name("aired-null-render".into())
            .spawn(move || job.run(render, events))
            .map_err(|e| SoundError::Backend(e.to_string()))?;
        self.thread = Some(t);
        Ok(())
    }

    fn stop(&mut self) {
        {
            let (m, cv) = &*self.stop;
            *m.lock().unwrap() = true;
            cv.notify_all();
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        self.parts = None;
    }

    fn latency_ms(&self) -> Option<f64> {
        Some(f64::from(self.cfg.period_frames) * 1000.0 / f64::from(self.cfg.sample_rate))
    }
}

impl Drop for NullStream {
    fn drop(&mut self) {
        self.stop();
    }
}

struct Job {
    started: Instant,
    rate: u64,
    channels: usize,
    chunks: Vec<usize>,
    lose_after: Option<Duration>,
    lose_for: Duration,
    /// The pretend card's clock error (0: real time exactly).
    rate_ppm: f64,
    /// (after, for): one underrun, see [`NullOptions::underrun_after_ms`].
    underrun: Option<(Duration, Duration)>,
    stop: Arc<(Mutex<bool>, Condvar)>,
}

impl Job {
    /// Frames the card has consumed after `elapsed` of real time.
    fn frames_after(&self, elapsed: Duration) -> u64 {
        if self.rate_ppm == 0.0 {
            return (elapsed.as_nanos() * u128::from(self.rate) / 1_000_000_000) as u64;
        }
        (elapsed.as_secs_f64() * self.rate as f64 * (1.0 + self.rate_ppm * 1e-6)) as u64
    }

    /// Real time after which the card has consumed `frames`.
    fn time_of(&self, frames: u64) -> Duration {
        if self.rate_ppm == 0.0 {
            let ns = u128::from(frames) * 1_000_000_000 / u128::from(self.rate);
            return Duration::from_nanos(ns as u64);
        }
        Duration::from_secs_f64((frames as f64 / (self.rate as f64 * (1.0 + self.rate_ppm * 1e-6))).clamp(0.0, 1e9))
    }

    /// Sleeps until `deadline` or until stop is requested; true means stop.
    fn wait_until(&self, deadline: Option<Instant>) -> bool {
        let (m, cv) = &*self.stop;
        let mut stopped = m.lock().unwrap();
        loop {
            if *stopped {
                return true;
            }
            let timeout = match deadline {
                None => {
                    stopped = cv.wait(stopped).unwrap();
                    continue;
                }
                Some(d) => match d.checked_duration_since(Instant::now()) {
                    None => return false,
                    Some(t) => t,
                },
            };
            stopped = cv.wait_timeout(stopped, timeout).unwrap().0;
        }
    }

    fn run(self, mut render: RenderFn, mut events: EventFn) {
        let max = self.chunks.iter().copied().max().unwrap_or(1);
        let mut buf = vec![0.0f32; max * self.channels];
        let start = Instant::now();
        let lose_at = self.lose_after.map(|a| self.started + a);
        let mut rendered: u64 = 0;
        let mut next = 0usize;
        let mut underrun = self.underrun;
        loop {
            if let Some((after, length)) = underrun {
                if start.elapsed() >= after {
                    // The card played this much without being fed: counted as consumed, never
                    // asked for.
                    rendered += self.frames_after(length);
                    underrun = None;
                }
            }
            if let Some(at) = lose_at {
                let now = Instant::now();
                // A stream started after the device came back is not lost again.
                if now >= at && now < at + self.lose_for {
                    events(StreamEvent::DeviceLost("null device removed".into()));
                    // Device is gone: never call render again, just wait to be stopped.
                    self.wait_until(None);
                    return;
                }
            }
            // Render while we are not ahead of real time.
            let target = self.frames_after(start.elapsed());
            if rendered <= target {
                let n = self.chunks[next % self.chunks.len()];
                next += 1;
                buf[..n * self.channels].fill(0.0);
                render(&mut buf[..n * self.channels]);
                rendered += n as u64;
                continue;
            }
            // Ahead: sleep until the clock catches up (or until the loss time).
            let mut deadline = start + self.time_of(rendered);
            if let Some(at) = lose_at {
                if Instant::now() < at {
                    deadline = deadline.min(at);
                }
            }
            if self.wait_until(Some(deadline)) {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::*;
    use std::sync::atomic::AtomicU64;
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, Instant};

    const ID: &str = "null:0";

    fn cfg(rate: u32) -> StreamConfig {
        StreamConfig { sample_rate: rate, channels: 2, period_frames: 480, exclusive: false }
    }

    fn open(
        b: &dyn Backend,
        rate: u32,
        render: RenderFn,
        events: EventFn,
    ) -> Result<Box<dyn OutputStream>, SoundError> {
        b.open_output(ID, &cfg(rate), render, events, Arc::new(AtomicU64::new(0)))
    }

    fn no_events() -> EventFn {
        Box::new(|_| {})
    }

    #[test]
    fn null_renders_in_real_time() {
        let b = backend(BackendKind::Null, NullOptions::default()).unwrap();
        let frames = Arc::new(AtomicU64::new(0));
        let f = frames.clone();
        let render: RenderFn = Box::new(move |buf| {
            f.fetch_add((buf.len() / 2) as u64, std::sync::atomic::Ordering::SeqCst);
        });
        let mut s = open(&*b, 48_000, render, no_events()).unwrap();
        let t0 = Instant::now();
        s.start().unwrap();
        std::thread::sleep(Duration::from_secs(1));
        s.stop();
        let secs = t0.elapsed().as_secs_f64();
        let n = frames.load(std::sync::atomic::Ordering::SeqCst) as f64;
        let want = 48_000.0 * secs;
        assert!((n - want).abs() <= 2_400.0 * secs, "rendered {n}, expected {want} over {secs} s");
    }

    /// Frames rendered in about `secs` seconds by a stream with `rate_ppm`, against real time.
    fn frames_in(rate_ppm: f64, secs: f64) -> (f64, f64) {
        let b = backend(BackendKind::Null, NullOptions { rate_ppm, ..Default::default() }).unwrap();
        let frames = Arc::new(AtomicU64::new(0));
        let f = frames.clone();
        let render: RenderFn = Box::new(move |buf| {
            f.fetch_add((buf.len() / 2) as u64, std::sync::atomic::Ordering::SeqCst);
        });
        let mut s = open(&*b, 48_000, render, no_events()).unwrap();
        let t0 = Instant::now();
        s.start().unwrap();
        std::thread::sleep(Duration::from_secs_f64(secs));
        let n = frames.load(std::sync::atomic::Ordering::SeqCst) as f64;
        let elapsed = t0.elapsed().as_secs_f64();
        s.stop();
        (n, 48_000.0 * elapsed)
    }

    #[test]
    fn null_rate_ppm_runs_fast_or_slow() {
        // 5 % either way: far beyond the timing noise of one period (480 frames).
        let (fast, real) = frames_in(50_000.0, 1.0);
        let want = real * 1.05;
        assert!((fast - want).abs() <= 1_500.0, "+50000 ppm: rendered {fast}, expected {want}");
        let (slow, real) = frames_in(-50_000.0, 1.0);
        let want = real * 0.95;
        assert!((slow - want).abs() <= 1_500.0, "-50000 ppm: rendered {slow}, expected {want}");
    }

    #[test]
    fn null_cycles_chunk_sizes() {
        let opts = NullOptions { chunks: vec![1, 479, 481, 1000], ..Default::default() };
        let b = backend(BackendKind::Null, opts).unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s2 = seen.clone();
        let render: RenderFn = Box::new(move |buf| s2.lock().unwrap().push(buf.len() / 2));
        let mut s = open(&*b, 48_000, render, no_events()).unwrap();
        s.start().unwrap();
        std::thread::sleep(Duration::from_millis(300));
        s.stop();
        let v = seen.lock().unwrap();
        assert!(v.len() >= 4, "only {} calls", v.len());
        assert_eq!(&v[..4], &[1, 479, 481, 1000]);
    }

    #[test]
    fn null_rejects_unsupported_rate() {
        let opts = NullOptions { rates: vec![44_100], ..Default::default() };
        let b = backend(BackendKind::Null, opts).unwrap();
        let r = open(&*b, 48_000, Box::new(|_| {}), no_events());
        assert!(matches!(r, Err(SoundError::UnsupportedConfig(_))));
    }

    #[test]
    fn null_device_loss_then_return() {
        let opts = NullOptions {
            lose_device_after_ms: Some(200),
            lose_device_for_ms: 300,
            ..Default::default()
        };
        let b = backend(BackendKind::Null, opts).unwrap();
        let (tx, rx) = mpsc::channel();
        let events: EventFn = Box::new(move |e| {
            let _ = tx.send(e);
        });
        let mut s = open(&*b, 48_000, Box::new(|_| {}), events).unwrap();
        let t0 = Instant::now();
        s.start().unwrap();
        let ev = rx.recv_timeout(Duration::from_secs(2)).expect("DeviceLost");
        assert!(matches!(ev, StreamEvent::DeviceLost(_)));
        std::thread::sleep((t0 + Duration::from_millis(250)).saturating_duration_since(Instant::now()));
        // If the machine was too busy to get here before the device came back (t0 + 500 ms),
        // the "gone" check would prove nothing; skip it rather than fail spuriously.
        if t0.elapsed() < Duration::from_millis(480) {
            let r = open(&*b, 48_000, Box::new(|_| {}), no_events());
            assert!(matches!(r, Err(SoundError::Backend(ref m)) if m == "device gone"));
        }
        std::thread::sleep((t0 + Duration::from_millis(600)).saturating_duration_since(Instant::now()));
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut s2 = loop {
            match open(&*b, 48_000, Box::new(|_| {}), no_events()) {
                Ok(s) => break s,
                Err(e) => {
                    assert!(Instant::now() < deadline, "device never came back: {e}");
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        };
        assert!(t0.elapsed() >= Duration::from_millis(500), "returned before loss window ended");
        s2.start().unwrap();
        s2.stop();
        s.stop();
    }

    #[test]
    fn find_device_matches_case_insensitively() {
        let dev = |host: &str| DeviceInfo {
            backend: BackendKind::Null,
            host_api: host.into(),
            name: "Speakers (Realtek(R) Audio)".into(),
            id: format!("{host}:0"),
            max_output_channels: 2,
            default_sample_rate: 48_000,
            supports_44k1: true,
            supports_48k: true,
        };
        let devs = vec![dev("MME"), dev("WASAPI")];
        assert_eq!(find_device(&devs, Some("wasapi"), "realtek").unwrap().host_api, "WASAPI");
        assert_eq!(find_device(&devs, None, "REALTEK").unwrap().host_api, "MME");
        assert!(find_device(&devs, Some("ASIO"), "realtek").is_none());
    }

    #[test]
    fn null_rejects_too_many_channels() {
        let b = backend(BackendKind::Null, NullOptions::default()).unwrap();
        let mut c = cfg(48_000);
        c.channels = 9;
        let r = b.open_output(ID, &c, Box::new(|_| {}), no_events(), Arc::new(AtomicU64::new(0)));
        assert!(matches!(r, Err(SoundError::UnsupportedConfig(_))));
    }

    #[test]
    fn null_only_channels_refuses_other_counts() {
        let b = backend(BackendKind::Null, NullOptions { only_channels: Some(8), ..Default::default() }).unwrap();
        let open = |channels: u16| {
            let mut c = cfg(48_000);
            c.channels = channels;
            b.open_output(ID, &c, Box::new(|_| {}), no_events(), Arc::new(AtomicU64::new(0)))
        };
        assert!(matches!(open(2), Err(SoundError::UnsupportedConfig(_))));
        assert!(open(8).is_ok());
    }
}
