//! Sound-card layer: one small `Backend` trait for cpal, PortAudio and a test-only null backend.

#[cfg(feature = "cpal")]
mod cpal_backend;
mod null;
#[cfg(feature = "portaudio")]
mod pa;

use serde::{Deserialize, Serialize};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackendKind {
    Cpal,
    PortAudio,
    Null,
}

impl FromStr for BackendKind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "cpal" => Ok(Self::Cpal),
            "portaudio" => Ok(Self::PortAudio),
            "null" => Ok(Self::Null),
            other => Err(format!("unknown backend '{other}' (expected cpal, portaudio or null)")),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct DeviceInfo {
    pub backend: BackendKind,
    pub host_api: String,
    pub name: String,
    pub id: String,
    pub max_output_channels: u16,
    pub default_sample_rate: u32,
    pub supports_44k1: bool,
    pub supports_48k: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamConfig {
    pub sample_rate: u32,
    pub channels: u16,
    pub period_frames: u32,
    pub exclusive: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SoundError {
    NotCompiled(BackendKind),
    NoSuchDevice(String),
    UnsupportedConfig(String),
    Backend(String),
}

impl std::fmt::Display for SoundError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotCompiled(k) => write!(f, "backend {k:?} is not compiled in"),
            Self::NoSuchDevice(d) => write!(f, "no such device: {d}"),
            Self::UnsupportedConfig(m) => write!(f, "unsupported configuration: {m}"),
            Self::Backend(m) => write!(f, "backend error: {m}"),
        }
    }
}

impl std::error::Error for SoundError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamEvent {
    DeviceLost(String),
    Error(String),
}

/// Fills an interleaved buffer, `channels` wide. Runs on the audio thread.
pub type RenderFn = Box<dyn FnMut(&mut [f32]) + Send + 'static>;
pub type EventFn = Box<dyn FnMut(StreamEvent) + Send + 'static>;

pub trait Backend {
    fn kind(&self) -> BackendKind;
    fn devices(&self) -> Result<Vec<DeviceInfo>, SoundError>;
    /// `xruns` is incremented from the audio thread whenever the backend reports an underrun.
    fn open_output(
        &self,
        device_id: &str,
        cfg: &StreamConfig,
        render: RenderFn,
        events: EventFn,
        xruns: Arc<AtomicU64>,
    ) -> Result<Box<dyn OutputStream>, SoundError>;
}

/// No `Send` bound on purpose: cpal streams must stay on the thread that opened them.
pub trait OutputStream {
    fn start(&mut self) -> Result<(), SoundError>;
    fn stop(&mut self);
    fn latency_ms(&self) -> Option<f64>;
}

/// Behaviour switches for the null backend (used by tests and the harness).
#[derive(Clone, Default)]
pub struct NullOptions {
    /// Supported sample rates; empty means `[44100, 48000]`.
    pub rates: Vec<u32>,
    /// Callback sizes in frames, cycled; empty means `[period_frames]`.
    pub chunks: Vec<u32>,
    /// Simulate the card vanishing this long after the first stream starts.
    pub lose_device_after_ms: Option<u64>,
    /// How long the device stays gone. Because this type derives `Default`, 0 means the
    /// documented default of 1000 ms.
    pub lose_device_for_ms: u64,
    /// Refuse every channel count but this one (`UnsupportedConfig`), like a shared-mode device
    /// that only offers its mix format's channel count.
    pub only_channels: Option<u16>,
    /// The pretend card's clock error in parts per million: positive consumes frames that much
    /// faster than real time, negative slower; clamped to ±100 000. 0 (the default) keeps real
    /// time exactly, with the same arithmetic as before this option existed.
    pub rate_ppm: f64,
    /// Simulate the process being held up: this long after a stream starts, the pretend card
    /// plays on for `underrun_ms` without asking for audio (once per stream). Afterwards the
    /// callbacks come at the usual pace, so the programme position is that far behind the
    /// clock, as on a real card after an underrun.
    pub underrun_after_ms: Option<u64>,
    /// How long that underrun is.
    pub underrun_ms: u64,
}

/// Linux: alsa-lib prints its own error lines to stderr while cpal and PortAudio probe ALSA
/// configurations (about 90 per PortAudio initialization on a machine without a card). This
/// installs a variadic no-op C handler (`src/alsa_quiet.c`) through `snd_lib_error_set_handler`,
/// once per process, before the first cpal or PortAudio backend touches ALSA. Errors still reach
/// the libraries as return codes. Set `AIRED_ALSA_ERRORS=1` to keep alsa-lib's messages.
/// JACK's own messages ("jack server is not running") come from libjack and are not affected.
#[cfg(all(target_os = "linux", any(feature = "cpal", feature = "portaudio")))]
fn quiet_alsa() {
    ONCE_ALSA.call_once(|| {
        if std::env::var_os("AIRED_ALSA_ERRORS").is_some_and(|v| !v.is_empty() && v != "0") {
            return;
        }
        // SAFETY: aired_alsa_quiet only passes a static, variadic, do-nothing C function to
        // snd_lib_error_set_handler, which stores it in alsa-lib's global handler pointer. It
        // runs once, when the first cpal or PortAudio backend is created, before this crate has
        // made any ALSA call (so no ALSA thread of ours can be reading the pointer meanwhile).
        let rc = unsafe { aired_alsa_quiet() };
        ALSA_QUIET_RESULT.store(rc, std::sync::atomic::Ordering::Relaxed);
    });
}

#[cfg(all(target_os = "linux", any(feature = "cpal", feature = "portaudio")))]
unsafe extern "C" {
    fn aired_alsa_quiet() -> std::ffi::c_int;
}

#[cfg(all(target_os = "linux", any(feature = "cpal", feature = "portaudio")))]
static ONCE_ALSA: std::sync::Once = std::sync::Once::new();

/// What `snd_lib_error_set_handler` returned (-1 until it was called, or when skipped).
#[cfg(all(target_os = "linux", any(feature = "cpal", feature = "portaudio")))]
static ALSA_QUIET_RESULT: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

pub fn backend(kind: BackendKind, null: NullOptions) -> Result<Box<dyn Backend>, SoundError> {
    #[cfg(all(target_os = "linux", any(feature = "cpal", feature = "portaudio")))]
    if kind != BackendKind::Null {
        quiet_alsa();
    }
    match kind {
        BackendKind::Null => Ok(Box::new(null::NullBackend::new(null))),
        #[cfg(feature = "cpal")]
        BackendKind::Cpal => Ok(Box::new(cpal_backend::CpalBackend::new())),
        #[cfg(not(feature = "cpal"))]
        BackendKind::Cpal => Err(SoundError::NotCompiled(kind)),
        #[cfg(feature = "portaudio")]
        BackendKind::PortAudio => Ok(Box::new(pa::PortAudioBackend::new()?)),
        #[cfg(not(feature = "portaudio"))]
        BackendKind::PortAudio => Err(SoundError::NotCompiled(kind)),
    }
}

/// The device a `--device` name picks, and the other devices it also matched.
#[derive(Clone, Debug)]
pub struct DeviceChoice {
    pub device: DeviceInfo,
    /// True if the name equals the device's name (case-insensitive), false if it is only part
    /// of it.
    pub exact: bool,
    /// Names of the other devices (on the same host API filter) the name matched the same way.
    /// Not empty means the choice was ambiguous: the caller should say so.
    pub also_matched: Vec<String>,
}

/// Picks a device by name among those on `host_api` (case-insensitive, if given): a device whose
/// whole name equals `name` (case-insensitive) wins; otherwise the first whose name contains
/// `name`. So a name that is also part of another device's name can always be chosen exactly.
pub fn choose_device(devs: &[DeviceInfo], host_api: Option<&str>, name: &str) -> Option<DeviceChoice> {
    let want = name.to_lowercase();
    let on_api: Vec<&DeviceInfo> =
        devs.iter().filter(|d| host_api.is_none_or(|h| d.host_api.eq_ignore_ascii_case(h))).collect();
    let exact: Vec<&DeviceInfo> = on_api.iter().copied().filter(|d| d.name.to_lowercase() == want).collect();
    let (matches, is_exact) = if exact.is_empty() {
        (on_api.iter().copied().filter(|d| d.name.to_lowercase().contains(&want)).collect::<Vec<_>>(), false)
    } else {
        (exact, true)
    };
    let (first, rest) = matches.split_first()?;
    Some(DeviceChoice {
        device: (*first).clone(),
        exact: is_exact,
        also_matched: rest.iter().map(|d| d.name.clone()).collect(),
    })
}

/// The device [`choose_device`] picks.
pub fn find_device(devs: &[DeviceInfo], host_api: Option<&str>, name: &str) -> Option<DeviceInfo> {
    choose_device(devs, host_api, name).map(|c| c.device)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(host_api: &str, name: &str) -> DeviceInfo {
        DeviceInfo {
            backend: BackendKind::Cpal,
            host_api: host_api.into(),
            name: name.into(),
            id: format!("{host_api}:{name}"),
            max_output_channels: 2,
            default_sample_rate: 48_000,
            supports_44k1: true,
            supports_48k: true,
        }
    }

    /// The two cpal ALSA outputs seen on rvc-125: the second name is part of the first.
    fn rvc125() -> Vec<DeviceInfo> {
        vec![
            dev("ALSA", "Playback/recording through the PulseAudio sound server"),
            dev("ALSA", "PulseAudio Sound Server"),
            dev("JACK", "PulseAudio Sound Server"),
        ]
    }

    #[cfg(all(target_os = "linux", feature = "cpal"))]
    #[test]
    fn alsa_error_handler_is_installed_with_the_first_backend() {
        let _b = backend(BackendKind::Cpal, NullOptions::default()).unwrap();
        let rc = ALSA_QUIET_RESULT.load(std::sync::atomic::Ordering::Relaxed);
        let skipped = std::env::var_os("AIRED_ALSA_ERRORS").is_some_and(|v| !v.is_empty() && v != "0");
        assert_eq!(rc, if skipped { -1 } else { 0 });
    }

    #[test]
    fn exact_name_wins_over_an_earlier_substring_match() {
        let c = choose_device(&rvc125(), Some("ALSA"), "pulseaudio sound server").unwrap();
        assert_eq!(c.device.name, "PulseAudio Sound Server");
        assert!(c.exact);
        assert!(c.also_matched.is_empty(), "{c:?}");
    }

    #[test]
    fn ambiguous_substring_picks_the_first_and_names_the_rest() {
        let c = choose_device(&rvc125(), Some("alsa"), "PulseAudio").unwrap();
        assert_eq!(c.device.name, "Playback/recording through the PulseAudio sound server");
        assert!(!c.exact);
        assert_eq!(c.also_matched, vec!["PulseAudio Sound Server".to_owned()]);
        // Unique substring: no warning.
        let c = choose_device(&rvc125(), Some("ALSA"), "playback").unwrap();
        assert!(c.also_matched.is_empty());
    }

    #[test]
    fn host_api_filters_before_matching() {
        let c = choose_device(&rvc125(), Some("JACK"), "pulseaudio").unwrap();
        assert_eq!(c.device.host_api, "JACK");
        assert!(c.also_matched.is_empty());
        // Without a host API, an exact name on two host APIs is ambiguous too.
        let c = choose_device(&rvc125(), None, "PulseAudio Sound Server").unwrap();
        assert_eq!(c.device.host_api, "ALSA");
        assert_eq!(c.also_matched.len(), 1);
        assert!(choose_device(&rvc125(), Some("WASAPI"), "pulse").is_none());
        assert!(find_device(&rvc125(), None, "nothing like it").is_none());
    }
}
