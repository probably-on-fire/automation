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
//! - [`commands`]: on-air commands (skip, stop, resume, play now, reload a log) and the audit.
//! - [`emit`]: the supervisor's event lines, written without ever holding it up.
//! - [`restart`]: the deliberate restart of both engines (a pure state machine).
//! - [`status`]: the status snapshot and each station's status producer.
//! - [`api`]: the control API (HTTP on this PC), its keys and its routes.
//! - [`access`]: who is asking (the person's key or the assistant's) and each command's level.
//! - [`alarm_text`]: an alarm's words in three parts (what happened, what Aired does, what to do).
//! - [`setup`]: first-run setup (stub).
//! - [`service`]: running in the background, `aired-station service …` (stub).
//! - [`watch`]: each station's watchers (alarms, the silence watch, the log folder).
//! - [`ws`]: live status over WebSocket.
//! - [`tail`]: following an events file.
//! - [`os`]: pids, signals, detached children and the single-instance lock, per system.
//!
//! The reference for users is `docs/engine/station.md`.

pub mod access;
pub mod aired;
pub mod alarm_text;
pub mod alarms;
pub mod api;
pub mod commands;
pub mod emit;
pub mod logs;
pub mod os;
pub mod procs;
pub mod restart;
pub mod service;
pub mod settings;
pub mod setup;
pub mod station;
pub mod status;
pub mod tail;
pub mod watch;
pub mod ws;

pub use settings::{ApiSettings, OutputSettings, Settings, SettingsError, StationSettings};
pub use station::{Station, StationEvent};

/// The lock file in the runtime folder that keeps a second supervisor from starting.
pub const LOCK_FILE: &str = "aired-station.lock";
