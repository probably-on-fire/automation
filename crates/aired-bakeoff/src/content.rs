//! Test content for running the real engines, and the fault-free reference render of it.
//!
//! [`generate`] makes a whole station directory from a start time, a length and a seed: tone
//! "songs", the four compressed fixtures, a fill category, a log, the library index and the
//! fallback files. Everything audible is a function of the seed and the start time alone, so
//! two stations made with the same arguments play the same samples.
//!
//! What the log holds, from its start `T` (UTC offset +00:00):
//!
//! | about  | item      | file                     | why                                          |
//! |--------|-----------|--------------------------|----------------------------------------------|
//! | T      | `m4a`     | `formats/tone.m4a`       | hard: a segment starts here; AAC decoder     |
//! | T+2 s  | `ogg`     | `formats/tone.ogg`       | Vorbis decoder                               |
//! | T+4 s  | `mp3`     | `formats/tone.mp3`       | MP3 decoder; the designated *crasher*        |
//! | T+6 s  | `flac`    | `formats/tone.flac`      | FLAC decoder                                 |
//! | T+8 s  | `gap`     | `music/gap.wav` (5 s)    | indexed, then its store file deleted: a 5 s hole |
//! | T+13 s | `missing` | `music/missing.wav`      | never written: a stand-in from `fill` plays  |
//! | then   | `long-mp3-K` | `formats/long.mp3`    | 25 s, 44.1 kHz MP3: decoder and resampler    |
//! | then   | `long-m4a-K` | `formats/long.m4a`    | 25 s, 44.1 kHz AAC: decoder and resampler    |
//! | then   | `song-N`  | `music/song-NN.wav`      | 20–60 s tones, one segment every 3 minutes  |
//!
//! The 2-second fixtures are copied in so every decoder is on the air path within the first
//! seconds of a run. A hard song opens each later 3-minute segment (T + 3 min, T + 6 min, ...);
//! the second song of each segment is soft and the rest are untimed (chained one after the
//! other); every third song is droppable; the first song is the one `cut` segue (all others are
//! `cue`). Songs come from a pool of at most eight files (the first, fourth and seventh are
//! 44.1 kHz, so the resampler is on the air path, the others 48 kHz), each with a short fade;
//! ten fill files of 5–30 s make up the `fill` category, and the first two of them are the
//! fallback set.
//!
//! **Every generated file is WAV with a cart chunk**, Aired's standard format
//! (`docs/engine/formats.md`): AUDs at the end of the lead silence, SEGs at the start of the
//! fade, AUDe at its end, and on every other song and fill file an INTe (intro end) a few
//! seconds into the tone. Only the copied-in fixtures are other formats.
//!
//! **The long compressed files.** Every 3-minute segment plays `formats/long.mp3` and then
//! `formats/long.m4a` (25 s each, our own tone with its position marker, from
//! `scripts/make-fixtures.sh`): in the first segment right after `missing`, in the others right
//! after the hard song (segment K's items are `long-mp3-K` and `long-m4a-K`). That is 50 s of
//! every 180 s, so faults injected every 30 s often land inside an MP3 or AAC decode with
//! resampling (a restarted engine must rejoin mid-file exactly). Each is shorter than the
//! default 30 s fault interval on purpose: a kill landing inside a decoder call leaves a crash
//! record, and two kills of the same engine 30 s apart (KillB, then KillBoth) must never both
//! land inside one item, which would be two crash episodes and skip a healthy file.
//!
//! **The 5-second hole.** A scheduled gap in a log is not a hole on air: the timeline fills any
//! gap of more than the 2 s tolerance from the fill category before a hard item (and before a
//! soft one), so the engines would write fill there. A hole that the engines leave unwritten,
//! and the fallback player covers, needs an item whose indexed file cannot be read: `gap` is a
//! 5.000 s file (its cart timers say so exactly) that is scanned and then has its store file (and source) deleted, so both
//! engines, and the reference render, leave its blocks unwritten.
//!
//! **The crasher.** The `mp3` item is the one a test names with the engines' hidden
//! `--test-abort-on-item`: the engines abort when they start decoding it (about 2 s before it
//! airs, when they decode ahead), until the crash records lead to a skip.

use crate::analyze::Reference;
use crate::procs;
use aired_log::{Item, Kind, Log, Segue, Timing, log_path, publish, to_json};
use aired_media::{Shape, tone, write_wav_with_cart};
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::Path;
use std::time::{Duration, SystemTime};
use time::format_description::well_known::Rfc3339;
use time::{OffsetDateTime, UtcOffset};

/// The station id the generated logs carry.
pub const STATION_ID: &str = "bakeoff";
/// Index rows are effective this long before the log starts: a segment looks its files up as of
/// its hard item's time less 60 s, so 2 minutes leaves a minute to spare.
pub const BACKDATE: Duration = Duration::from_secs(120);
/// The ids of the special items (see the module docs).
pub const CRASHER_ITEM: &str = "mp3";
pub const GAP_ITEM: &str = "gap";
pub const MISSING_ITEM: &str = "missing";
/// Length of the hole the `gap` item leaves, in 48 kHz frames (exactly 5 s).
pub const GAP_FRAMES: u32 = 240_000;
/// A megabyte: 10^6 bytes.
pub const MB: u64 = 1_000_000;

const RATE: u32 = 48_000;
const SEGMENT_SECONDS: i64 = 180;
const MAX_SONGS: usize = 8;
const FILLS: usize = 10;
/// Where the songs are listed from, in seconds from the log's start: after the special items
/// and room for the stand-in (untimed items are chained, so this is nominal).
const SONGS_FROM_SECONDS: f64 = 30.0;

/// The compressed fixtures (Task 4), compiled in so the harness needs no source tree.
const FIXTURES: [(&str, &str, &[u8]); 4] = [
    ("m4a", "formats/tone.m4a", include_bytes!("../../../tests/fixtures/audio/tone-44k-stereo.m4a")),
    ("ogg", "formats/tone.ogg", include_bytes!("../../../tests/fixtures/audio/tone-48k-stereo.ogg")),
    ("mp3", "formats/tone.mp3", include_bytes!("../../../tests/fixtures/audio/tone-44k-stereo.mp3")),
    ("flac", "formats/tone.flac", include_bytes!("../../../tests/fixtures/audio/tone-48k-stereo.flac")),
];

/// The two long compressed files every segment plays (see the module docs): item id prefix,
/// path under `audio/`, bytes.
const LONG_FIXTURES: [(&str, &str, &[u8]); 2] = [
    ("long-mp3", "formats/long.mp3", include_bytes!("../../../tests/fixtures/audio/tone-long-44k.mp3")),
    ("long-m4a", "formats/long.m4a", include_bytes!("../../../tests/fixtures/audio/tone-long-44k.m4a")),
];
/// Length of each long file (`examples/long_tone.rs`): under the default 30 s fault interval
/// (see the module docs).
pub const LONG_SECONDS: f64 = 25.0;
/// The rate of every third song (the others are 48 kHz).
const RATE_44K: u32 = 44_100;

/// A generated WAV file with a cart chunk: where it goes under `audio/`, its tone, its rate, and
/// whether its cart chunk carries an intro end. Its timers are AUDs at the end of the lead
/// silence, SEGs at the start of the fade, AUDe at its end (see [`ToneFile::timers`]).
#[derive(Debug, Clone)]
pub struct ToneFile {
    pub path: String,
    pub shape: Shape,
    /// Whether the cart chunk also has an INTe timer ([`INTRO_MS`] into the tone, or half the
    /// tone if that is shorter).
    pub intro: bool,
    /// Sample rate of the file.
    pub rate: u32,
}

/// Where the INTe timer falls, in ms after the end of the lead silence.
pub const INTRO_MS: u32 = 4_000;

impl ToneFile {
    /// Frames (at the file's own rate) from the start of the file to the end of the lead
    /// silence, to the start of the fade, and to its end.
    fn marks(&self) -> (u32, u32, u32) {
        let f = |ms: u32| (u64::from(self.rate) * u64::from(ms) / 1000) as u32;
        let s = &self.shape;
        let lead = f(s.lead_silence_ms);
        let fade_at = lead + f(s.body_ms);
        (lead, fade_at, fade_at + f(s.fade_out_ms))
    }

    /// The cart timers, in frames at the file's own rate: AUDs, SEGs, AUDe and, if
    /// [`ToneFile::intro`], INTe.
    pub fn timers(&self) -> Vec<([u8; 4], u32)> {
        let (lead, fade_at, end) = self.marks();
        let mut t = vec![(*b"AUDs", lead), (*b"SEGs", fade_at), (*b"AUDe", end)];
        if self.intro {
            let ms = INTRO_MS.min(self.shape.body_ms / 2);
            t.push((*b"INTe", lead + (u64::from(self.rate) * u64::from(ms) / 1000) as u32));
        }
        t
    }

    /// Length in seconds.
    fn seconds(&self) -> f64 {
        let s = &self.shape;
        f64::from(s.lead_silence_ms + s.body_ms + s.fade_out_ms + s.tail_silence_ms) / 1000.0
    }

    /// Size of the WAV file in bytes (16-bit stereo, plus the headers and the cart chunk).
    pub fn bytes(&self) -> u64 {
        let s = &self.shape;
        let ms = u64::from(s.lead_silence_ms + s.body_ms + s.fade_out_ms + s.tail_silence_ms);
        u64::from(self.rate) * ms / 1000 * 4 + 44 + 8 + 2048
    }
}

/// Everything [`write_files`] writes, decided from the start, length and seed alone.
#[derive(Debug, Clone)]
pub struct Plan {
    /// The log's first item; UTC.
    pub start: OffsetDateTime,
    /// One log per UTC date the items touch.
    pub logs: Vec<Log>,
    /// Songs (only those the log names), the fill files and the gap file.
    pub files: Vec<ToneFile>,
    /// Indexed, then deleted (see the module docs).
    pub gap_file: String,
    /// Named by the log, never written.
    pub missing_file: String,
    /// The fill files `prepare-fallback` makes the fallback set from.
    pub fallback_from: Vec<String>,
}

impl Plan {
    /// Every item of every log, in order.
    pub fn items(&self) -> impl Iterator<Item = &Item> {
        self.logs.iter().flat_map(|l| l.items.iter())
    }

    /// Bytes of audio written (fixtures and WAV files; not the index or fallback set).
    pub fn audio_bytes(&self) -> u64 {
        let fixtures: u64 = FIXTURES.iter().chain(&LONG_FIXTURES).map(|f| f.2.len() as u64).sum();
        fixtures + self.files.iter().map(ToneFile::bytes).sum::<u64>()
    }
}

/// splitmix64: small, fast and the same everywhere.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A number in `lo..=hi`.
    fn range(&mut self, lo: u32, hi: u32) -> u32 {
        lo + (self.next() % u64::from(hi - lo + 1)) as u32
    }
}

/// A tone file of `seconds` (whole) at `rate`, with a fade.
fn tone_file(rng: &mut Rng, path: String, seconds: u32, intro: bool, rate: u32) -> ToneFile {
    let lead = rng.range(50, 200);
    let fade = rng.range(500, 1_500);
    let tail = rng.range(100, 300);
    let shape = Shape {
        lead_silence_ms: lead,
        body_ms: seconds * 1000 - lead - fade - tail,
        fade_out_ms: fade,
        tail_silence_ms: tail,
        freq_hz: rng.range(220, 880) as f32,
        level_dbfs: -(rng.range(8, 14) as f32),
    };
    ToneFile { path, shape, intro, rate }
}

fn item(id: &str, kind: Kind, audio: &str, time: OffsetDateTime) -> Item {
    Item {
        id: id.to_owned(),
        kind,
        audio: Some(audio.to_owned()),
        time,
        timing: Timing::None,
        segue: Segue::Cue,
        droppable: false,
        hour: Some(time.hour()),
        break_id: None,
        title: None,
        artist: None,
        command: None,
    }
}

/// What a station made from `start` (taken in UTC), `minutes` long, with `seed` holds. The log
/// runs at least `minutes` (one minute at least); see the module docs.
pub fn plan(start: OffsetDateTime, minutes: u32, seed: u64) -> Plan {
    let start = start.to_offset(UtcOffset::UTC);
    let at = |seconds: f64| start + time::Duration::milliseconds((seconds * 1000.0).floor() as i64);
    let mut rng = Rng(seed);
    let end = f64::from(minutes.max(1)) * 60.0;

    // The song pool: about one file per 45 s of log, two to eight.
    let pool_len = ((end / 45.0).ceil() as usize).clamp(2, MAX_SONGS);
    let pool: Vec<ToneFile> = (0..pool_len)
        .map(|i| {
            let seconds = rng.range(20, 60);
            let rate = if i % 3 == 0 { RATE_44K } else { RATE };
            tone_file(&mut rng, format!("music/song-{:02}.wav", i + 1), seconds, i % 2 == 0, rate)
        })
        .collect();
    let fills: Vec<ToneFile> = (0..FILLS)
        .map(|i| {
            let seconds = rng.range(5, 30);
            tone_file(&mut rng, format!("fill/fill-{:02}.wav", i + 1), seconds, i % 2 == 1, RATE)
        })
        .collect();
    let gap = ToneFile {
        path: "music/gap.wav".to_owned(),
        shape: Shape {
            lead_silence_ms: 0,
            body_ms: 4_900,
            fade_out_ms: 100,
            tail_silence_ms: 0,
            freq_hz: 500.0,
            level_dbfs: -12.0,
        },
        intro: false,
        rate: RATE,
    };
    let missing = "music/missing.wav".to_owned();

    // The special items.
    let mut items: Vec<Item> = Vec::new();
    for (k, (id, path, _)) in FIXTURES.iter().enumerate() {
        items.push(item(id, Kind::Imaging, path, at(2.0 * k as f64)));
    }
    items[0].timing = Timing::Hard;
    items.push(item(GAP_ITEM, Kind::Spot, &gap.path, at(8.0)));
    items.push(item(MISSING_ITEM, Kind::VoiceTrack, &missing, at(13.0)));

    // The two long compressed files, chained from `t`, for segment `k`; returns the new `t`.
    let long_items = |items: &mut Vec<Item>, k: usize, mut t: f64| {
        for (prefix, path, _) in LONG_FIXTURES {
            items.push(item(&format!("{prefix}-{k:02}"), Kind::Song, path, at(t)));
            t += LONG_SECONDS;
        }
        t
    };

    // The songs, with a hard one opening every 3-minute segment, each segment's chain starting
    // with the long files (in the first, before the songs; in the others, after the hard song).
    let mut used = vec![false; pool.len()];
    let mut t = long_items(&mut items, 0, SONGS_FROM_SECONDS);
    let mut next_hard = SEGMENT_SECONDS as f64;
    let mut segment = 0usize;
    let mut in_segment = 0usize;
    let mut last: Option<usize> = None;
    let mut n = 0usize;
    while t < end {
        let hard = t >= next_hard;
        if hard {
            t = next_hard;
            next_hard += SEGMENT_SECONDS as f64;
            segment += 1;
            in_segment = 0;
        }
        let mut pick = (rng.next() % pool.len() as u64) as usize;
        if Some(pick) == last {
            pick = (pick + 1) % pool.len();
        }
        last = Some(pick);
        used[pick] = true;
        n += 1;
        let mut it = item(&format!("song-{n:04}"), Kind::Song, &pool[pick].path, at(t));
        if hard {
            it.timing = Timing::Hard;
        } else if in_segment == 1 {
            it.timing = Timing::Soft;
        }
        it.droppable = !hard && n % 3 == 0;
        if n == 1 {
            it.segue = Segue::Cut;
        }
        items.push(it);
        in_segment += 1;
        t += pool[pick].seconds();
        if hard {
            t = long_items(&mut items, segment, t);
        }
    }

    // One log per UTC date.
    let mut by_date: BTreeMap<time::Date, Vec<Item>> = BTreeMap::new();
    for it in items {
        by_date.entry(it.time.date()).or_default().push(it);
    }
    let logs = by_date.into_iter().map(|(date, items)| Log { station: STATION_ID.to_owned(), date, items }).collect();

    let mut files: Vec<ToneFile> = pool.into_iter().zip(used).filter(|(_, u)| *u).map(|(f, _)| f).collect();
    let fallback_from = fills[..2].iter().map(|f| f.path.clone()).collect();
    files.extend(fills);
    let gap_file = gap.path.clone();
    files.push(gap);
    Plan { start, logs, files, gap_file, missing_file: missing, fallback_from }
}

/// Sets a file's modification time a minute into the past: the scanner leaves files changed in
/// the last 5 s alone (they may still be arriving).
fn backdate(path: &Path) -> Result<(), String> {
    let t = SystemTime::now() - Duration::from_secs(60);
    std::fs::File::options()
        .write(true)
        .open(path)
        .and_then(|f| f.set_modified(t))
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Writes the plan's audio files and logs under `station_dir` (and an empty `state/`), every
/// file back-dated a minute. Returns the bytes of audio written.
pub fn write_files(station_dir: &Path, plan: &Plan) -> Result<u64, String> {
    let mkdir = |p: &Path| std::fs::create_dir_all(p).map_err(|e| format!("{}: {e}", p.display()));
    let audio = station_dir.join("audio");
    for sub in ["music", "formats", "fill"] {
        mkdir(&audio.join(sub))?;
    }
    mkdir(&station_dir.join("logs"))?;
    mkdir(&station_dir.join("state"))?;
    for (_, path, bytes) in FIXTURES.iter().chain(&LONG_FIXTURES) {
        let p = audio.join(path);
        std::fs::write(&p, bytes).map_err(|e| format!("{}: {e}", p.display()))?;
        backdate(&p)?;
    }
    for f in &plan.files {
        let p = audio.join(&f.path);
        let samples = tone(f.rate, 2, f.shape);
        let timers = if f.path == plan.gap_file {
            vec![(*b"AUDs", 0), (*b"SEGs", GAP_FRAMES), (*b"AUDe", GAP_FRAMES)]
        } else {
            f.timers()
        };
        write_wav_with_cart(&p, f.rate, 2, &samples, &timers).map_err(|e| format!("{}: {e}", p.display()))?;
        backdate(&p)?;
    }
    // Each log is written where a person would drop it, and published (in force from the
    // beginning of time) for the engines, which read only published versions.
    let state = station_dir.join("state");
    for log in &plan.logs {
        let p = log_path(station_dir, log.date);
        std::fs::write(&p, to_json(log)).map_err(|e| format!("{}: {e}", p.display()))?;
        publish(&state, log, 0).map_err(|e| format!("publishing the log for {}: {e}", log.date))?;
    }
    Ok(plan.audio_bytes())
}

/// What [`generate`] made.
#[derive(Debug, Clone)]
pub struct Content {
    pub start: OffsetDateTime,
    pub minutes: u32,
    pub seed: u64,
    pub items: usize,
    pub audio_bytes: u64,
    /// Bytes in the fallback folder `prepare-fallback` wrote, measured.
    pub fallback_bytes: u64,
    /// The effective time of the index rows (Unix ns).
    pub effective_ns: u64,
    pub crasher_item: String,
    pub gap_item: String,
    pub missing_item: String,
}

impl Content {
    /// The log's start in Unix ns.
    pub fn start_ns(&self) -> u64 {
        u64::try_from(self.start.unix_timestamp_nanos()).unwrap_or(0)
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "start": self.start.format(&Rfc3339).unwrap_or_default(),
            "minutes": self.minutes,
            "seed": self.seed,
            "items": self.items,
            "audio_bytes": self.audio_bytes,
            "fallback_bytes": self.fallback_bytes,
            "index_effective_ns": self.effective_ns,
            "crasher_item": self.crasher_item,
            "gap_item": self.gap_item,
            "missing_item": self.missing_item,
        })
    }
}

/// Makes a station in `station_dir` (which must not exist or be empty): [`plan`] and
/// [`write_files`], then `aired-library scan` with the rows back-dated to 2 minutes before the
/// start (or to now, if that is earlier, so `prepare-fallback` finds them), the gap file's store
/// file and source deleted, and `aired-library prepare-fallback` from two fill files. The child
/// processes are killed if `stop` turns true.
pub fn generate(
    station_dir: &Path,
    start: OffsetDateTime,
    minutes: u32,
    seed: u64,
    stop: &dyn Fn() -> bool,
) -> Result<Content, String> {
    let not_empty = std::fs::read_dir(station_dir).is_ok_and(|mut d| d.next().is_some());
    if not_empty {
        return Err(format!("{} is not empty; give a new folder", station_dir.display()));
    }
    let plan = plan(start, minutes, seed);
    let audio_bytes = write_files(station_dir, &plan)?;
    let start_ns = u64::try_from(plan.start.unix_timestamp_nanos()).unwrap_or(0);
    let effective_ns = start_ns.saturating_sub(BACKDATE.as_nanos() as u64).min(aired_ring::wall_ns());
    let dir = station_dir.display().to_string();
    let library = |args: &[&str]| -> Result<String, String> {
        let mut a = vec!["--station-dir".to_owned(), dir.clone()];
        a.extend(args.iter().map(|s| (*s).to_owned()));
        let out = procs::run("aired-library", &a, stop)?;
        if !out.success {
            return Err(format!("aired-library {} failed ({}): {}{}", args[0], out.status, out.stdout, out.stderr_tail(5)));
        }
        Ok(out.stdout)
    };
    let scanned = library(&["scan", "--effective-ns", &effective_ns.to_string()])?;
    // `scan` prints a summary line, then one `rejected\t<path>\t<why>` or `error\t<what>` line
    // per file it would not take.
    if let Some(bad) = scanned.lines().find(|l| l.starts_with("rejected\t") || l.starts_with("error\t")) {
        return Err(format!("the library did not take a generated file: {bad}"));
    }
    if !scanned.lines().any(|l| l.starts_with("added ")) {
        return Err(format!("aired-library scan said nothing recognisable: {scanned}"));
    }
    // The hole: engines play the library's store files, so it is the gap file's store file
    // that goes (the source goes too, so nothing is left of it).
    let gap = station_dir.join("audio").join(&plan.gap_file);
    std::fs::remove_file(&gap).map_err(|e| format!("{}: {e}", gap.display()))?;
    let row = aired_library::Index::open_ro(station_dir)
        .and_then(|ix| ix.lookup(&plan.gap_file, u64::MAX))
        .map_err(|e| format!("the gap file's index row: {e}"))?;
    let stored = row.and_then(|r| r.store_file).ok_or_else(|| format!("the gap file {} has no store file", plan.gap_file))?;
    let stored = station_dir.join(aired_library::STORE_DIR).join(stored);
    std::fs::remove_file(&stored).map_err(|e| format!("{}: {e}", stored.display()))?;
    let mut fallback = vec!["prepare-fallback"];
    fallback.extend(plan.fallback_from.iter().map(String::as_str));
    library(&fallback)?;
    let fallback_dir = station_dir.join("fallback");
    let fallback_bytes = std::fs::read_dir(&fallback_dir)
        .map_err(|e| format!("{}: {e}", fallback_dir.display()))?
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum();
    Ok(Content {
        start: plan.start,
        minutes,
        seed,
        items: plan.items().count(),
        audio_bytes,
        fallback_bytes,
        effective_ns,
        crasher_item: CRASHER_ITEM.to_owned(),
        gap_item: GAP_ITEM.to_owned(),
        missing_item: MISSING_ITEM.to_owned(),
    })
}

/// How long after now a run's generated log starts: time to start the output and the engines
/// first, so the run sees the log from its first item.
pub const LEAD: Duration = Duration::from_secs(30);

/// Now plus `lead`, rounded up to a whole second, in UTC.
pub fn start_after(lead: Duration) -> OffsetDateTime {
    let s = (aired_ring::wall_ns() + lead.as_nanos() as u64).div_ceil(1_000_000_000);
    OffsetDateTime::from_unix_timestamp(i64::try_from(s).unwrap_or(i64::MAX)).unwrap_or(OffsetDateTime::UNIX_EPOCH)
}

/// How many crash records and skips a station's state held at some moment: what was appended
/// after it is what a later [`engine_report`] reports.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StateMark {
    crash_records: usize,
    skips: usize,
}

impl StateMark {
    /// The station's state now.
    pub fn now(station_dir: &Path) -> StateMark {
        let state = station_dir.join("state");
        StateMark {
            crash_records: procs::read_events(state.join("crashes.jsonl")).len(),
            skips: aired_render::read_skips(&state).unwrap_or_default().len(),
        }
    }
}

/// What the real engines said and decided between `from_ns` and `to_ns` (wall clock): event
/// counts by kind for each engine (`engine_events`), the items stood in for (`stand_ins`), and
/// the crash records (`crash_records`, as item ids in file order) and distinct skips (`skips`,
/// as `{item_id, from_block}`, first of each item) appended since `since`.
pub fn engine_report(
    station_dir: &Path,
    from_ns: u64,
    to_ns: u64,
    since: StateMark,
) -> serde_json::Map<String, serde_json::Value> {
    use serde_json::{Value, json};
    let state = station_dir.join("state");
    let mut events = serde_json::Map::new();
    let mut stand_ins: Vec<String> = Vec::new();
    for role in ["a", "b"] {
        let mut counts: BTreeMap<String, u64> = BTreeMap::new();
        for e in procs::read_events(state.join(format!("engine-{role}.events.jsonl"))) {
            let at = e["wall_ns"].as_u64().unwrap_or(0);
            if at < from_ns || at > to_ns {
                continue;
            }
            let kind = e["kind"].as_str().unwrap_or("?").to_owned();
            if kind == "stand_in" {
                if let Some(id) = e["item_id"].as_str().filter(|id| !stand_ins.iter().any(|s| s == id)) {
                    stand_ins.push(id.to_owned());
                }
            }
            *counts.entry(kind).or_default() += 1;
        }
        events.insert(role.to_owned(), json!(counts));
    }
    let crash_records: Vec<Value> = procs::read_events(state.join("crashes.jsonl"))
        .iter()
        .skip(since.crash_records)
        .map(|c| c["item_id"].clone())
        .collect();
    let mut skips: Vec<Value> = Vec::new();
    for s in aired_render::read_skips(&state).unwrap_or_default().into_iter().skip(since.skips) {
        if !skips.iter().any(|k| k["item_id"] == s.item_id.as_str()) {
            skips.push(json!({ "item_id": s.item_id, "from_block": s.from_block }));
        }
    }
    let mut m = serde_json::Map::new();
    m.insert("engine_events".into(), Value::Object(events));
    m.insert("stand_ins".into(), json!(stand_ins));
    m.insert("crash_records".into(), json!(crash_records));
    m.insert("skips".into(), json!(skips));
    m
}

/// The fault-free reference for `blocks`: `aired-render --checksums` over the whole seconds
/// that hold them, run now (after the processes have stopped, so with the final skip list in
/// place). The checksum file is left in `station_dir`.
pub fn render_reference(station_dir: &Path, blocks: Range<u64>, stop: &dyn Fn() -> bool) -> Result<Reference, String> {
    if blocks.is_empty() {
        return Ok(Reference::from_le_bytes(blocks.start, &[]));
    }
    let from_s = blocks.start / 100;
    let seconds = blocks.end.div_ceil(100) - from_s;
    let from = i64::try_from(from_s)
        .ok()
        .and_then(|s| OffsetDateTime::from_unix_timestamp(s).ok())
        .and_then(|t| t.format(&Rfc3339).ok())
        .ok_or_else(|| format!("block {} is out of range", blocks.start))?;
    let out = station_dir.join(format!("reference-{from_s}-{seconds}.bin"));
    // A file left from an earlier render must not pass for this one.
    match std::fs::remove_file(&out) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("{}: {e}", out.display())),
        _ => {}
    }
    let args = [
        "--station-dir".to_owned(),
        station_dir.display().to_string(),
        "--from".to_owned(),
        from,
        "--seconds".to_owned(),
        seconds.to_string(),
        "--checksums".to_owned(),
        out.display().to_string(),
    ];
    read_render("aired-render", &args, &out, from_s * 100, seconds * 100, stop)
}

/// The reference checksum files [`render_reference`] has left in `station_dir`, each with its
/// file name (`reference-<first second>-<seconds>.bin`).
pub fn reference_files(station_dir: &Path) -> Vec<(std::path::PathBuf, String)> {
    let mut out: Vec<(std::path::PathBuf, String)> = std::fs::read_dir(station_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            (name.starts_with("reference-") && name.ends_with(".bin")).then(|| (e.path(), name))
        })
        .collect();
    out.sort();
    out
}

/// Runs `bin` with `args` to its end and reads the checksum file `out` it was to write, which
/// must hold exactly `blocks` entries from block `first` on. Errs when the program exits
/// non-zero, writes no file, or writes too few or too many entries. (The second half of
/// [`render_reference`]; public so the tests can feed it a program that misbehaves.)
pub fn read_render(
    bin: &str,
    args: &[String],
    out: &Path,
    first: u64,
    blocks: u64,
    stop: &dyn Fn() -> bool,
) -> Result<Reference, String> {
    let res = procs::run(bin, args, stop)?;
    if !res.success {
        return Err(format!("{bin} failed ({}): {}", res.status, res.stderr_tail(5)));
    }
    let bytes = std::fs::read(out).map_err(|e| format!("{bin} wrote no checksums: {}: {e}", out.display()))?;
    Reference::from_checksum_file(first, blocks, &bytes).map_err(|e| format!("{bin}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    const START: OffsetDateTime = datetime!(2026-12-04 23:58:30 UTC);

    fn file_bytes(dir: &Path) -> BTreeMap<String, Vec<u8>> {
        let mut out = BTreeMap::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    let rel = p.strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/");
                    out.insert(rel, std::fs::read(&p).unwrap());
                }
            }
        }
        out
    }

    #[test]
    fn same_seed_same_station_other_seed_other_songs() {
        let (a, b, c) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        write_files(a.path(), &plan(START, 4, 7)).unwrap();
        write_files(b.path(), &plan(START, 4, 7)).unwrap();
        write_files(c.path(), &plan(START, 4, 8)).unwrap();
        let (fa, fb, fc) = (file_bytes(a.path()), file_bytes(b.path()), file_bytes(c.path()));
        assert!(fa.len() > 10, "{:?}", fa.keys());
        assert_eq!(fa, fb, "the same seed must give the same files and logs");
        assert_ne!(fa.get("audio/music/song-01.wav"), fc.get("audio/music/song-01.wav"));
    }

    #[test]
    fn logs_parse_and_name_files_that_exist_but_one() {
        let dir = tempfile::tempdir().unwrap();
        let p = plan(START, 4, 1);
        write_files(dir.path(), &p).unwrap();
        // 23:58:30 + 4 minutes crosses midnight UTC: two logs, each in its own date's file.
        assert_eq!(p.logs.len(), 2);
        let mut ids = Vec::new();
        for log in &p.logs {
            let text = std::fs::read_to_string(log_path(dir.path(), log.date)).unwrap();
            let parsed = aired_log::parse(&text).unwrap();
            assert_eq!(&parsed, log);
            assert!(parsed.items.iter().all(|i| i.time.date() == log.date && i.time.offset() == UtcOffset::UTC));
            for i in &parsed.items {
                let audio = i.audio.as_deref().unwrap();
                let exists = dir.path().join("audio").join(audio).is_file();
                assert_eq!(exists, audio != p.missing_file, "{} ({audio})", i.id);
                ids.push(i.id.clone());
            }
        }
        // Before the scan the gap file exists; generate deletes it after the scan.
        assert!(dir.path().join("audio").join(&p.gap_file).is_file());
        assert_eq!(&ids[..6], ["m4a", "ogg", CRASHER_ITEM, "flac", GAP_ITEM, MISSING_ITEM]);
        assert_eq!(p.items().next().unwrap().time, START);
        assert!(dir.path().join("state").is_dir());
        // Each log is published, in force from the beginning of time: engines read only that.
        let state = dir.path().join("state");
        let published = aired_log::read_published(&state).unwrap();
        assert_eq!(published.len(), p.logs.len());
        for (v, log) in published.iter().zip(&p.logs) {
            assert_eq!((v.date, v.version, v.from_block), (log.date, 1, 0));
            assert_eq!(&aired_log::load_version(&state, v).unwrap(), log);
        }
    }

    #[test]
    fn log_shape() {
        let p = plan(START, 15, 3);
        let items: Vec<&Item> = p.items().collect();
        assert_eq!(items[0].timing, Timing::Hard, "the first item opens a segment");
        let hard: Vec<i64> = items
            .iter()
            .filter(|i| i.timing == Timing::Hard)
            .map(|i| (i.time - START).whole_seconds())
            .collect();
        assert_eq!(hard, [0, 180, 360, 540, 720], "a hard item every 3 minutes");
        let count = |f: &dyn Fn(&Item) -> bool| items.iter().filter(|i| f(i)).count();
        assert!(count(&|i| i.timing == Timing::Soft) >= 1);
        assert!(count(&|i| i.droppable) >= 1);
        assert_eq!(count(&|i| i.segue == Segue::Cut), 1);
        assert!(items.windows(2).all(|w| w[0].time <= w[1].time));
        assert!((items.last().unwrap().time - START).whole_seconds() >= 14 * 60);
        // Songs 20–60 s, fill 5–30 s, ten fill files; at most eight songs.
        let songs: Vec<&ToneFile> = p.files.iter().filter(|f| f.path.starts_with("music/song-")).collect();
        let fills: Vec<&ToneFile> = p.files.iter().filter(|f| f.path.starts_with("fill/")).collect();
        assert!((2..=8).contains(&songs.len()));
        assert!(songs.iter().all(|f| (20.0..=60.0).contains(&f.seconds())));
        // Some songs and fill files carry an intro end, some do not.
        assert!(songs.iter().any(|f| f.intro) && songs.iter().any(|f| !f.intro));
        assert!(fills.iter().any(|f| f.intro) && fills.iter().any(|f| !f.intro));
        // About a third of the songs are 44.1 kHz (the first, fourth and seventh of the pool).
        assert!(songs.iter().any(|f| f.rate == 44_100) && songs.iter().any(|f| f.rate == 48_000));
        assert!(p.files.iter().filter(|f| f.rate == 44_100).all(|f| f.path.starts_with("music/song-")));
        // Every 3-minute segment plays the long MP3, then the long M4A, before its songs (after
        // the hard song in all but the first).
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        for k in 0..5 {
            let mp3 = ids.iter().position(|id| *id == format!("long-mp3-{k:02}")).unwrap_or_else(|| panic!("segment {k}"));
            assert_eq!(ids[mp3 + 1], format!("long-m4a-{k:02}"));
            let seg = |i: usize| (items[i].time - START).whole_seconds() / 180;
            assert_eq!((seg(mp3), seg(mp3 + 1)), (k as i64, k as i64), "both in segment {k}");
            if k == 0 {
                assert_eq!(ids[mp3 - 1], MISSING_ITEM);
            }
            assert_eq!(items[mp3 - 1].timing, if k == 0 { Timing::None } else { Timing::Hard });
            assert_eq!((items[mp3].timing, items[mp3].droppable), (Timing::None, false));
        }
        assert_eq!(fills.len(), 10);
        assert!(fills.iter().all(|f| (5.0..=30.0).contains(&f.seconds())));
        assert_eq!(p.fallback_from.len(), 2);
        // A 15-minute station's audio stays well under 200 MB (10^6 bytes each). The whole
        // station on disk, fallback set included, is measured by
        // tests/real_engines_null.rs::make_content_station_is_under_200_mb.
        assert!(p.audio_bytes() < 150 * MB, "{} bytes", p.audio_bytes());
    }

    #[test]
    fn gap_file_is_exactly_five_seconds_by_its_cart() {
        let dir = tempfile::tempdir().unwrap();
        let p = plan(START, 8, 1);
        write_files(dir.path(), &p).unwrap();
        let a = aired_media::analyze(&dir.path().join("audio").join(&p.gap_file)).unwrap();
        assert_eq!((a.cue_in, a.segue_at, a.cue_out), (0, u64::from(GAP_FRAMES), u64::from(GAP_FRAMES)));
        assert_eq!(a.cue_source, aired_media::CueSource::Cart);
    }

    /// Every generated song and fill file is WAV with a cart chunk (Aired's standard format),
    /// and the library's analysis takes its marks from it, at 48 kHz and at 44.1 kHz (converted
    /// to 48 kHz frames, rounded to the nearest): AUDs, SEGs and AUDe always, INTe where set.
    #[test]
    fn every_generated_file_is_a_cart_wav_and_its_marks_are_used() {
        let dir = tempfile::tempdir().unwrap();
        let p = plan(START, 8, 1);
        write_files(dir.path(), &p).unwrap();
        let to_48k = |frames: u32, rate: u32| (u64::from(frames) * 48_000 + u64::from(rate) / 2) / u64::from(rate);
        let mut rates = std::collections::BTreeSet::new();
        let mut intros = 0;
        for f in p.files.iter().filter(|f| f.path != p.gap_file) {
            let path = dir.path().join("audio").join(&f.path);
            let bytes = std::fs::read(&path).unwrap();
            assert!(bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WAVE", "{}", f.path);
            assert!(bytes.windows(4).any(|w| w == b"cart"), "{}: no cart chunk", f.path);
            let a = aired_media::analyze(&path).unwrap_or_else(|e| panic!("{}: {e}", f.path));
            assert_eq!(a.cue_source, aired_media::CueSource::Cart, "{}", f.path);
            let timers = f.timers();
            let at = |id: &[u8; 4]| timers.iter().find(|t| &t.0 == id).map(|t| to_48k(t.1, f.rate));
            let want = (at(b"AUDs").unwrap(), at(b"SEGs").unwrap(), at(b"AUDe").unwrap(), at(b"INTe"));
            assert_eq!((a.cue_in, a.segue_at, a.cue_out, a.intro_end), want, "{}", f.path);
            rates.insert(f.rate);
            intros += usize::from(f.intro);
        }
        assert_eq!(rates.into_iter().collect::<Vec<_>>(), [44_100, 48_000]);
        assert!(intros > 0);
    }

    /// The two long fixtures are accepted by the library's analysis and decode to 25 s (within
    /// 30 ms, as for the short fixtures) at 48 kHz, shorter than the default fault interval;
    /// each is under the 400 KB cap.
    #[test]
    fn long_fixtures_are_accepted_and_twenty_five_seconds_long() {
        assert!(LONG_SECONDS < 30.0, "a long item must be shorter than the 30 s fault interval");
        let dir = tempfile::tempdir().unwrap();
        for (_, path, bytes) in LONG_FIXTURES {
            assert!(bytes.len() <= 400_000, "{path}: {} bytes", bytes.len());
            let p = dir.path().join(path.rsplit('/').next().unwrap());
            std::fs::write(&p, bytes).unwrap();
            let a = aired_media::analyze(&p).unwrap_or_else(|e| panic!("{path}: {e}"));
            let want = (LONG_SECONDS * 48_000.0) as u64;
            assert!(a.frames.abs_diff(want) <= 1_440, "{path}: {} frames, want {want} ± 30 ms", a.frames);
            // 250 ms of lead silence, then the tone to the end.
            assert!(a.cue_in.abs_diff(12_000) <= 480, "{path}: cue_in {}", a.cue_in);
            assert!(a.cue_out + 1_440 >= a.frames, "{path}: cue_out {} of {}", a.cue_out, a.frames);
        }
    }
}
