//! Helpers shared by the aired-library tests.
#![allow(dead_code)]

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use aired_media::{Shape, tone, write_wav_i16};
use tempfile::TempDir;

/// A station directory with an empty `audio/` folder. The folder is named so its name is a
/// valid station id.
pub fn station() -> (TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("test-station");
    fs::create_dir_all(dir.join("audio")).unwrap();
    (tmp, dir)
}

/// Sets a file's modification time `secs` seconds into the past.
pub fn backdate(path: &Path, secs: u64) {
    let t = SystemTime::now() - Duration::from_secs(secs);
    File::options().write(true).open(path).unwrap().set_modified(t).unwrap();
}

/// Writes `audio/<rel>` as a 1 kHz tone WAV (`body_ms` of tone, 200 ms fade, 100 ms of tail
/// silence) at `rate` / `channels`, and back-dates it a minute so a scan takes it.
pub fn write_tone_as(station: &Path, rel: &str, body_ms: u32, rate: u32, channels: u16) -> PathBuf {
    let path = station.join("audio").join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let shape = Shape {
        lead_silence_ms: 0,
        body_ms,
        fade_out_ms: 200,
        tail_silence_ms: 100,
        freq_hz: 1000.0,
        level_dbfs: -12.0,
    };
    write_wav_i16(&path, rate, channels, &tone(rate, channels, shape)).unwrap();
    backdate(&path, 60);
    path
}

pub fn write_tone(station: &Path, rel: &str, body_ms: u32) -> PathBuf {
    write_tone_as(station, rel, body_ms, 48_000, 2)
}

/// A committed fixture under `tests/fixtures/audio/`.
pub fn committed(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/audio").join(name)
}
