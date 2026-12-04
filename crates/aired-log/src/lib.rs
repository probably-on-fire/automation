//! The Aired log format: one station's schedule for one day.

mod format;
mod validate;

pub use format::{Item, Kind, Log, LogError, Segue, Timing, log_path, parse, to_json};
