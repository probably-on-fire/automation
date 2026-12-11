//! The station run's content: a few short tone "songs" repeated, two fill files, a fallback
//! file, and logs with a hard item every segment (the rest untimed, chained, running a little
//! past the next hard item so each segment ends with a cut). Generated, small, deleted after.
//!
//! Each station's tones have their own pitches. Station two also has `music/quiet.wav` (300 ms
//! of tone, [`QUIET_MS`] of digital silence, 300 ms of tone: the library refuses a file that
//! is all silence) as the hard item of segment [`QUIET_SEGMENT`]. `music/new.wav` is scanned
//! but only a changed log names it.

use aired_bakeoff::procs;
use aired_log::{Item, Kind, Log, Segue, Timing, log_path, publish, to_json};
use aired_media::{Shape, tone, write_wav_i16};
use std::path::Path;
use time::{Date, OffsetDateTime};

/// Silence in the middle of `music/quiet.wav`.
pub const QUIET_MS: u32 = 12_000;
/// The segment whose hard item is `music/quiet.wav` (station two).
pub const QUIET_SEGMENT: u64 = 2;
/// The beep before and after the silence.
pub const BEEP_MS: u32 = 300;
/// Index rows are dated this far back, so every segment finds its files.
const BACKDATE_NS: u64 = 120_000_000_000;
/// Untimed items run past the next hard item by at least this much (so each segment is cut).
const OVERRUN_S: f64 = 15.0;

/// The song pool: path under `audio/`, seconds.
pub fn songs() -> Vec<(String, f64)> {
    [9.0, 11.0, 13.0, 10.0, 12.0, 14.0].iter().enumerate().map(|(i, s)| (format!("music/song-{}.wav", i + 1), *s)).collect()
}

pub const NEW_SONG: (&str, f64) = ("music/new.wav", 10.0);
pub const QUIET_SONG: &str = "music/quiet.wav";

/// Writes `samples` (48 kHz stereo) to `path` as a 16-bit WAV dated a minute back; its bytes.
pub fn write(path: &Path, samples: &[f32]) -> Result<u64, String> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    write_wav_i16(path, 48_000, 2, samples).map_err(|e| format!("{}: {e}", path.display()))?;
    // Older than the library's "still for 5 s" rule.
    let t = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    std::fs::File::options().write(true).open(path).and_then(|f| f.set_modified(t)).map_err(|e| e.to_string())?;
    Ok(std::fs::metadata(path).map(|m| m.len()).unwrap_or(0))
}

/// A tone of `ms` in all at `freq`, its last 300 ms a fade.
pub fn shape(ms: u32, freq: f32) -> Shape {
    Shape { lead_silence_ms: 0, body_ms: ms.saturating_sub(300), fade_out_ms: 300, tail_silence_ms: 0, freq_hz: freq, level_dbfs: -12.0 }
}

/// A tone of `seconds` at `freq` written to `<dir>/audio/<rel>` (for the overwrite test too).
pub fn write_song(dir: &Path, rel: &str, seconds: f64, freq: f32) -> Result<u64, String> {
    write(&dir.join("audio").join(rel), &tone(48_000, 2, shape((seconds * 1000.0) as u32, freq)))
}

/// Writes a station's audio, fallback file and empty `logs/`; its bytes.
pub fn write_audio(dir: &Path, base_freq: f32, quiet: bool) -> Result<u64, String> {
    let mut bytes = 0;
    for (i, (rel, s)) in songs().iter().enumerate() {
        bytes += write_song(dir, rel, *s, base_freq + 37.0 * i as f32)?;
    }
    bytes += write_song(dir, NEW_SONG.0, NEW_SONG.1, base_freq * 1.5)?;
    bytes += write_song(dir, "fill/fill-1.wav", 6.0, base_freq * 0.75)?;
    bytes += write_song(dir, "fill/fill-2.wav", 7.0, base_freq * 0.8)?;
    if quiet {
        let beep = |tail| Shape { lead_silence_ms: 0, body_ms: BEEP_MS, fade_out_ms: 0, tail_silence_ms: tail, freq_hz: 440.0, level_dbfs: -12.0 };
        let mut s = tone(48_000, 2, beep(QUIET_MS));
        s.extend(tone(48_000, 2, beep(0)));
        bytes += write(&dir.join("audio").join(QUIET_SONG), &s)?;
    }
    bytes += write(&dir.join("fallback").join("0001.wav"), &tone(48_000, 2, shape(3_000, 1_000.0)))?;
    std::fs::create_dir_all(dir.join("logs")).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(dir.join("state")).map_err(|e| e.to_string())?;
    Ok(bytes)
}

/// `aired-library scan` of the station, rows dated two minutes back. Fails if a file was not
/// taken in.
pub fn scan(dir: &Path, stop: &dyn Fn() -> bool) -> Result<(), String> {
    scan_from(dir, aired_ring::wall_ns().saturating_sub(BACKDATE_NS), stop)
}

/// `aired-library scan` of the station, rows in force from `effective` (Unix ns): items
/// scheduled before it would find no file. Fails if a file was not taken in.
pub fn scan_from(dir: &Path, effective: u64, stop: &dyn Fn() -> bool) -> Result<(), String> {
    let args = ["--station-dir".to_owned(), dir.display().to_string(), "scan".into(), "--effective-ns".into(), effective.to_string()];
    let out = procs::run("aired-library", &args, stop)?;
    if !out.success {
        return Err(format!("aired-library scan failed ({}): {}", out.status, out.stderr_tail(5)));
    }
    if let Some(bad) = out.stdout.lines().find(|l| l.starts_with("rejected\t") || l.starts_with("error\t")) {
        return Err(format!("the library did not take a generated file: {bad}"));
    }
    Ok(())
}

/// What a station's logs hold.
#[derive(Clone, Debug)]
pub struct LogPlan {
    pub station: String,
    pub t0: OffsetDateTime,
    pub segment_s: u64,
    pub segments: u64,
    /// Station two: the quiet file opens segment [`QUIET_SEGMENT`].
    pub quiet: bool,
    /// This item id (in segment 0, the fourth item) is named `crash-item`.
    pub crash_item: bool,
    /// From this segment on the items are the changed log's: ids start with `x`, and the hard
    /// item plays `music/new.wav`.
    pub changed_from: Option<u64>,
}

pub const CRASH_ITEM: &str = "crash-item";

impl LogPlan {
    pub fn anchor(&self, k: u64) -> OffsetDateTime {
        self.t0 + time::Duration::seconds((k * self.segment_s) as i64)
    }

    /// Every item, in order.
    pub fn items(&self) -> Vec<Item> {
        let pool = songs();
        let mut out = Vec::new();
        let mut n = 0usize;
        for k in 0..self.segments {
            let changed = self.changed_from.is_some_and(|c| k >= c);
            let prefix = if changed { "x" } else { "k" };
            let mut t = self.anchor(k);
            let end = t + time::Duration::seconds_f64(self.segment_s as f64 + OVERRUN_S);
            let mut i = 0usize;
            while t < end {
                let (path, secs) = if i == 0 && self.quiet && k == QUIET_SEGMENT {
                    (QUIET_SONG.to_owned(), f64::from(2 * BEEP_MS + QUIET_MS) / 1000.0)
                } else if i == 0 && changed {
                    (NEW_SONG.0.to_owned(), NEW_SONG.1)
                } else {
                    let p = &pool[(n + if changed { 3 } else { 0 }) % pool.len()];
                    n += 1;
                    (p.0.clone(), p.1)
                };
                let id = if self.crash_item && k == 0 && i == 3 { CRASH_ITEM.to_owned() } else { format!("{prefix}{k:03}i{i:02}") };
                // A log's times may not go backwards, so an untimed item that would start after
                // the next hard item is written 1 s before it (an untimed item's time only
                // orders it; it plays when the one before ends, so the chain still overruns).
                let latest = self.anchor(k + 1) - time::Duration::seconds(1);
                out.push(Item {
                    id,
                    kind: Kind::Song,
                    title: Some(path.clone()),
                    audio: Some(path),
                    time: if i == 0 { t } else { t.min(latest) },
                    timing: if i == 0 { Timing::Hard } else { Timing::None },
                    segue: Segue::Cue,
                    droppable: false,
                    hour: None,
                    break_id: None,
                    artist: None,
                    command: None,
                });
                t += time::Duration::seconds_f64(secs);
                i += 1;
            }
        }
        out
    }

    /// The items grouped into one log per UTC date.
    pub fn logs(&self) -> Vec<Log> {
        let mut logs: Vec<Log> = Vec::new();
        for item in self.items() {
            let date = item.time.date();
            match logs.iter_mut().find(|l| l.date == date) {
                Some(l) => l.items.push(item),
                None => logs.push(Log { station: self.station.clone(), date, items: vec![item] }),
            }
        }
        logs
    }

    /// The segment holding `t` (None before the first).
    pub fn segment_at(&self, t: OffsetDateTime) -> Option<u64> {
        let s = (t - self.t0).whole_seconds();
        u64::try_from(s).ok().map(|s| s / self.segment_s)
    }
}

/// Writes each log to `logs/<date>.json` and publishes it, in force from the beginning.
pub fn write_and_publish(dir: &Path, logs: &[Log]) -> Result<(), String> {
    let state = dir.join("state");
    for log in logs {
        let p = log_path(dir, log.date);
        std::fs::write(&p, to_json(log)).map_err(|e| format!("{}: {e}", p.display()))?;
        publish(&state, log, 0).map_err(|e| format!("publishing {}: {e}", log.date))?;
    }
    Ok(())
}

/// Puts `log` in `logs/<date>.json` as a person would drop it: written beside the folder, then
/// renamed in (a log watcher never sees half a file).
pub fn drop_log(dir: &Path, log: &Log) -> Result<(), String> {
    let p = log_path(dir, log.date);
    let tmp = dir.join(format!(".drop-{}.json", log.date));
    std::fs::write(&tmp, to_json(log)).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &p).map_err(|e| format!("{}: {e}", p.display()))
}

/// The date `days` after `d`.
pub fn plus_days(d: Date, days: i64) -> Date {
    d + time::Duration::days(days)
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    #[test]
    fn segments_open_with_a_hard_item_and_run_past_the_next() {
        let p = LogPlan {
            station: "s".into(),
            t0: datetime!(2026-12-11 23:58:00 UTC),
            segment_s: 60,
            segments: 4,
            quiet: true,
            crash_item: true,
            changed_from: Some(3),
        };
        let items = p.items();
        let hard: Vec<&Item> = items.iter().filter(|i| i.timing == Timing::Hard).collect();
        assert_eq!(hard.len(), 4);
        for (k, h) in hard.iter().enumerate() {
            assert_eq!(h.time, p.anchor(k as u64));
        }
        assert_eq!(hard[2].audio.as_deref(), Some(QUIET_SONG));
        assert_eq!(hard[3].audio.as_deref(), Some(NEW_SONG.0));
        assert!(items.iter().filter(|i| i.id.starts_with('x')).all(|i| i.time >= p.anchor(3)));
        assert_eq!(items.iter().filter(|i| i.id == CRASH_ITEM).count(), 1);
        // Each segment's chain runs at least 15 s past the next hard item.
        let last0 = items.iter().filter(|i| i.time < p.anchor(1)).last().unwrap();
        assert!(last0.time + time::Duration::seconds(9) >= p.anchor(1));
        // Crossing midnight: two logs, each item in its own date's log.
        let logs = p.logs();
        assert_eq!(logs.len(), 2);
        assert!(logs.iter().all(|l| l.items.iter().all(|i| i.time.date() == l.date)));
        let ids: std::collections::HashSet<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(ids.len(), items.len(), "ids are unique");
        assert_eq!(p.segment_at(p.anchor(2) + time::Duration::seconds(5)), Some(2));
    }
}
