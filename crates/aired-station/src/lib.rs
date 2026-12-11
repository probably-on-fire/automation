//! `aired-station`, the supervisor: starts and watches every process of each station, and is
//! never in the audio path. Killing it changes nothing on air; a supervisor started again
//! adopts the processes still running instead of starting second copies.
//!
//! - [`settings`]: `aired.json`.
//! - [`procs`]: one process's life: start, back-off, hang, crash loop.
//! - [`station`]: one station's processes, adoption, polite stops.
//! - [`aired`]: the record of what aired.
//! - [`alarms`]: the alarm set and its history; the silence rule.
//! - [`logs`]: the log folder.
//! - [`watch`]: each station's watchers (alarms, the silence watch, the log folder).
//! - [`tail`]: following an events file.
//! - [`os`]: pids, signals, detached children and the single-instance lock, per system.
//!
//! The reference for users is `docs/engine/station.md`.

pub mod aired;
pub mod alarms;
pub mod logs;
pub mod os;
pub mod procs;
pub mod settings;
pub mod station;
pub mod tail;
pub mod watch;

pub use settings::{ApiSettings, OutputSettings, Settings, SettingsError, StationSettings};
pub use station::{Station, StationEvent};

/// The lock file in the runtime folder that keeps a second supervisor from starting.
pub const LOCK_FILE: &str = "aired-station.lock";
