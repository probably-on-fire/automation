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
}

pub fn backend(kind: BackendKind, null: NullOptions) -> Result<Box<dyn Backend>, SoundError> {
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

/// First device whose host API equals `host_api` (case-insensitive, if given) and whose name
/// contains `name` (case-insensitive).
pub fn find_device(devs: &[DeviceInfo], host_api: Option<&str>, name: &str) -> Option<DeviceInfo> {
    let name = name.to_lowercase();
    devs.iter()
        .find(|d| {
            host_api.is_none_or(|h| d.host_api.eq_ignore_ascii_case(h))
                && d.name.to_lowercase().contains(&name)
        })
        .cloned()
}
