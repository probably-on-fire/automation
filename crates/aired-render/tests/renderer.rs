//! The block renderer: samples from files, mixed by the timeline, the same whichever way the
//! blocks are asked for.

use std::collections::HashMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use aired_library::{Index, Row, Status, scan_once};
use aired_log::{Item, Kind, Log, Segue, Timing, in_force, load_version, publish, read_published, version_path};
use aired_media::{Analysis, CueSource, Shape, Tags, decode_all, play_gain, tone, write_wav_i16, write_wav_with_cart};
use aired_render::{
    DecodePhase, FRAMES_PER_BLOCK, Placed, Planner, RenderEvent, Renderer, Settings, Skip, Timeline, append_skip, read_skips,
    segment_containing,
};
use aired_ring::checksum;
use tempfile::TempDir;
use time::macros::date;
use time::{Date, OffsetDateTime};

const DAY: Date = date!(2026 - 06 - 01);
/// Rows are effective long before any test's segment (2026-01-01T00:00:00Z).
const EARLY_NS: u64 = 1_767_225_600_000_000_000;
const SAMPLES: usize = 960;
const FPB: u64 = FRAMES_PER_BLOCK;
/// What tests put in `out` to see that a block was left untouched.
const SENTINEL: f32 = 0.25;

fn at(h: u8, m: u8, s: u8) -> OffsetDateTime {
    DAY.with_hms(h, m, s).unwrap().assume_utc()
}

fn frame(t: OffsetDateTime) -> u64 {
    (t.unix_timestamp_nanos() as u128 * 48_000 / 1_000_000_000) as u64
}

fn block(t: OffsetDateTime) -> u64 {
    frame(t) / FPB
}

fn item(id: &str, audio: &str, time: OffsetDateTime, timing: Timing) -> Item {
    Item {
        id: id.into(),
        kind: Kind::Song,
        audio: Some(audio.into()),
        time,
        timing,
        segue: Segue::Cue,
        droppable: false,
        hour: None,
        break_id: None,
        title: None,
        artist: None,
        command: None,
    }
}

fn hard(id: &str, audio: &str, time: OffsetDateTime) -> Item {
    item(id, audio, time, Timing::Hard)
}

fn none(id: &str, audio: &str, time: OffsetDateTime) -> Item {
    item(id, audio, time, Timing::None)
}

fn cut(mut i: Item) -> Item {
    i.segue = Segue::Cut;
    i
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/audio").join(name)
}

/// Sets a file's modification time a minute into the past, so a scan takes it.
fn backdate(path: &Path) {
    let t = SystemTime::now() - Duration::from_secs(60);
    File::options().write(true).open(path).unwrap().set_modified(t).unwrap();
}

/// A station directory in a temp dir: `audio/`, `logs/`, `state/`.
struct Station {
    _tmp: TempDir,
    dir: PathBuf,
}

impl Station {
    fn new() -> Station {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("test-station");
        for sub in ["audio", "logs", "state"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        Station { _tmp: tmp, dir }
    }

    fn audio(&self, rel: &str) -> PathBuf {
        self.dir.join("audio").join(rel)
    }

    /// A 48 kHz stereo tone WAV: 100 ms of silence, `body_ms` of tone, a 200 ms fade, 100 ms
    /// of silence.
    fn tone(&self, rel: &str, body_ms: u32, freq_hz: f32) -> PathBuf {
        let shape = Shape {
            lead_silence_ms: 100,
            body_ms,
            fade_out_ms: 200,
            tail_silence_ms: 100,
            freq_hz,
            level_dbfs: -12.0,
        };
        self.write_tone(rel, shape)
    }

    fn write_tone(&self, rel: &str, shape: Shape) -> PathBuf {
        let path = self.audio(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        write_wav_i16(&path, 48_000, 2, &tone(48_000, 2, shape)).unwrap();
        backdate(&path);
        path
    }

    fn fixture(&self, name: &str, rel: &str) -> PathBuf {
        let path = self.audio(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::copy(fixture(name), &path).unwrap();
        backdate(&path);
        path
    }

    fn scan(&self) {
        let mut ix = Index::open_rw(&self.dir).unwrap();
        let report = scan_once(&self.dir, &mut ix, Some(EARLY_NS));
        assert!(report.rejected.is_empty() && report.errors.is_empty(), "{report:?}");
    }

    fn write_log(&self, items: Vec<Item>) {
        self.write_log_for(DAY, items);
    }

    /// Publishes the log, in force from the beginning of time.
    fn write_log_for(&self, date: Date, items: Vec<Item>) {
        let log = Log { station: "test-station".into(), date, items };
        publish(&self.dir.join("state"), &log, 0).unwrap();
    }

    fn row(&self, rel: &str) -> Row {
        Index::open_ro(&self.dir).unwrap().lookup(rel, u64::MAX).unwrap().unwrap()
    }

    /// The store file the scan made for a source.
    fn store(&self, rel: &str) -> PathBuf {
        self.dir.join("store").join(self.row(rel).store_file.expect("an ok row has a store file"))
    }

    /// The analysis of a scanned file.
    fn analysis(&self, rel: &str) -> Analysis {
        self.row(rel).analysis.unwrap()
    }

    fn renderer(&self) -> Renderer {
        Renderer::new(&self.dir, Settings::default()).unwrap()
    }

    /// A renderer with the defaults an engine runs with.
    fn engine_renderer(&self) -> Renderer {
        self.renderer()
    }
}

/// The timeline segment holding `f`, built straight from the files (no renderer): the newest
/// published versions of the dates around `DAY` (tests publish from block 0).
fn timeline(st: &Station, f: u64, settings: &Settings) -> Option<Timeline> {
    let ix = Index::open_ro(&st.dir).unwrap();
    let state = st.dir.join("state");
    let around = [DAY.previous_day().unwrap(), DAY, DAY.next_day().unwrap()];
    let logs: Vec<Log> = in_force(&read_published(&state).unwrap(), u64::MAX)
        .iter()
        .filter(|p| around.contains(&p.date))
        .filter_map(|p| load_version(&state, p).ok())
        .collect();
    let skips = read_skips(&st.dir.join("state")).unwrap();
    segment_containing(f, &logs, &ix, &skips, settings).unwrap()
}

fn end_frame(p: &Placed) -> u64 {
    p.start_frame + (p.file_to - p.file_from)
}

/// The fade factor at program frame `f`, written out from the rule.
fn fade_at(fade: Option<(u64, u32)>, f: u64) -> f32 {
    match fade {
        None => 1.0,
        Some((f0, _)) if f < f0 => 1.0,
        Some((f0, len)) if f >= f0 + u64::from(len) => 0.0,
        Some((f0, len)) => (f0 + u64::from(len) - f) as f32 / len as f32,
    }
}

/// An independent reference: for each frame, the timeline segment holding it, its items
/// sorted by (start frame, id), samples from whole-file decodes. Uncovered frames are 0.
struct Reference<'a> {
    st: &'a Station,
    settings: Settings,
    decoded: HashMap<String, Vec<f32>>,
    seg: Option<Timeline>,
}

impl<'a> Reference<'a> {
    fn new(st: &'a Station) -> Reference<'a> {
        Reference { st, settings: Settings::default(), decoded: HashMap::new(), seg: None }
    }

    fn block(&mut self, b: u64) -> Vec<f32> {
        let mut out = vec![0.0f32; SAMPLES];
        let (b0, b1) = (b * FPB, b * FPB + FPB);
        // The segment's items that touch this block, sorted by (start frame, id).
        let mut items: Vec<Placed> = Vec::new();
        for i in 0..FPB {
            let f = b0 + i;
            if !self.seg.as_ref().is_some_and(|t| t.from_frame <= f && f < t.to_frame) {
                self.seg = timeline(self.st, f, &self.settings);
                items.clear();
            }
            let Some(tl) = &self.seg else { continue };
            if items.is_empty() {
                items = tl.placed.iter().filter(|p| p.start_frame < b1 && end_frame(p) > b0).cloned().collect();
                items.sort_by(|a, b| (a.start_frame, &a.item_id).cmp(&(b.start_frame, &b.item_id)));
                for p in &items {
                    if !self.decoded.contains_key(&p.path) {
                        let pcm = decode_all(&self.st.store(&p.path)).unwrap();
                        self.decoded.insert(p.path.clone(), pcm);
                    }
                }
            }
            for ch in 0..2 {
                let mut acc = 0.0f32;
                for p in items.iter().filter(|p| p.start_frame <= f && f < end_frame(p)) {
                    let n = (p.file_from + f - p.start_frame) as usize;
                    let s = self.decoded[&p.path][n * 2 + ch];
                    acc += s * p.gain * fade_at(p.fade_out, f);
                }
                out[i as usize * 2 + ch] = acc.clamp(-1.0, 1.0);
            }
        }
        out
    }
}

/// The block, or None when the renderer did not write it (then `out` must be untouched).
fn render(r: &mut Renderer, b: u64) -> Option<Vec<f32>> {
    let mut out = vec![SENTINEL; SAMPLES];
    if r.render_block(b, &mut out).unwrap() {
        Some(out)
    } else {
        assert!(out.iter().all(|&s| s == SENTINEL), "block {b} not written but `out` was touched");
        None
    }
}

fn sum(r: &mut Renderer, b: u64) -> u64 {
    render(r, b).map_or(0, |o| checksum(&o))
}

// ---------------------------------------------------------------------------------------------
// A 10-minute station: WAV, MP3 and M4A items, a hard cut at 10:05 and fill before a soft item.

struct TenMinutes {
    st: Station,
    /// Blocks 10:00:00 to 10:10:00.
    first: u64,
    last: u64,
    hard_at: u64,
}

fn ten_minutes() -> TenMinutes {
    let st = Station::new();
    st.tone("fill/f4.wav", 3_700, 550.0);
    st.tone("fill/f7.wav", 6_700, 650.0);
    st.tone("music/w10.wav", 10_000, 440.0);
    st.tone("music/w15.wav", 15_000, 330.0);
    st.tone("music/w20.wav", 20_000, 220.0);
    st.tone("music/w25.wav", 25_000, 770.0);
    st.fixture("tone-44k-stereo.mp3", "music/m.mp3");
    st.fixture("tone-44k-stereo.m4a", "music/a.m4a");
    st.scan();
    // Before 10:05: about 5 m 15 s of audio, so the item playing at 10:05 is cut.
    let first_half = [
        "w25", "m", "w20", "a", "w15", "m", "w25", "w10", "a", "w20", "w25", "m", "w15", "w20",
        "w25", "a", "w10", "w20", "w25", "w15", "m", "w25",
    ];
    let mut items = vec![hard("h1", "music/w20.wav", at(10, 0, 0))];
    for (i, name) in first_half.iter().enumerate() {
        items.push(none(&format!("a{i}"), &path_of(name), at(10, 0, 0)));
    }
    items.push(hard("h2", "music/w15.wav", at(10, 5, 0)));
    for (i, name) in ["m", "w10", "a", "w20", "m"].iter().enumerate() {
        items.push(none(&format!("b{i}"), &path_of(name), at(10, 5, 0)));
    }
    // Reached about a minute early: fill goes in ahead of it.
    items.push(item("s1", "music/w25.wav", at(10, 7, 0), Timing::Soft));
    for (i, name) in ["w25", "m", "w20", "a", "w25", "w20", "w25", "w25", "w25", "w25"].iter().enumerate() {
        items.push(none(&format!("c{i}"), &path_of(name), at(10, 7, 0)));
    }
    st.write_log(items);
    let tm = TenMinutes { first: block(at(10, 0, 0)), last: block(at(10, 10, 0)), hard_at: frame(at(10, 5, 0)), st };
    // The station is what the tests say it is.
    let before = timeline(&tm.st, tm.hard_at - 1, &Settings::default()).unwrap();
    assert!(before.placed.iter().any(|p| p.fade_out.is_some_and(|(f0, len)| f0 + u64::from(len) == tm.hard_at)));
    let after = timeline(&tm.st, frame(at(10, 7, 30)), &Settings::default()).unwrap();
    assert!(after.placed.iter().any(|p| p.item_id.contains("+fill")), "no fill placed");
    tm
}

fn path_of(name: &str) -> String {
    match name {
        "m" => "music/m.mp3".into(),
        "a" => "music/a.m4a".into(),
        w => format!("music/{w}.wav"),
    }
}

// ---------------------------------------------------------------------------------------------

#[test]
fn renders_single_item_sample_exact() {
    let st = Station::new();
    st.tone("music/a.wav", 3_000, 440.0);
    st.scan();
    st.write_log(vec![hard("A", "music/a.wav", at(10, 0, 0))]);
    let a = st.analysis("music/a.wav");
    // A target equal to the file's loudness gives gain 1.
    let settings = Settings { target_lufs: a.loudness_lufs, ..Settings::default() };
    let tl = timeline(&st, frame(at(10, 0, 0)), &settings).unwrap();
    assert_eq!(tl.placed[0].gain, 1.0);
    let pcm = decode_all(&st.audio("music/a.wav")).unwrap();
    let mut r = Renderer::new(&st.dir, settings).unwrap();
    let b0 = block(at(10, 0, 0));
    let blocks = (a.cue_out - a.cue_in) / FPB;
    for k in 0..blocks {
        let out = render(&mut r, b0 + k).unwrap_or_else(|| panic!("block {k} not written"));
        let from = (a.cue_in + k * FPB) as usize * 2;
        assert_eq!(out, pcm[from..from + SAMPLES], "block {k}");
    }
    // After the item's natural end, nothing is scheduled.
    assert!(render(&mut r, b0 + blocks + 1).is_none());
}

#[test]
fn overlap_is_sum_of_both_items() {
    let st = Station::new();
    // A's segue point (cart SEGs) is 2.1 s into the file, about 1.2 s before its sound ends.
    let shape = Shape { lead_silence_ms: 100, body_ms: 3_000, fade_out_ms: 200, tail_silence_ms: 100, freq_hz: 440.0, level_dbfs: -12.0 };
    let path = st.audio("music/a.wav");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    write_wav_with_cart(&path, 48_000, 2, &tone(48_000, 2, shape), &[(*b"SEGs", 100_800)]).unwrap();
    backdate(&path);
    st.tone("music/b.wav", 3_000, 660.0);
    st.scan();
    st.write_log(vec![hard("A", "music/a.wav", at(10, 0, 0)), none("B", "music/b.wav", at(10, 0, 0))]);
    let (a, b) = (st.analysis("music/a.wav"), st.analysis("music/b.wav"));
    assert!(a.segue_at < a.cue_out, "no overlap: {a:?}");
    let (ga, gb) = (play_gain(a.loudness_lufs, a.peak, -18.0), play_gain(b.loudness_lufs, b.peak, -18.0));
    let (pa, pb) = (decode_all(&st.audio("music/a.wav")).unwrap(), decode_all(&st.audio("music/b.wav")).unwrap());
    let start = frame(at(10, 0, 0));
    let b_start = start + (a.segue_at - a.cue_in);
    let a_end = start + (a.cue_out - a.cue_in);
    let mut r = st.renderer();
    let mut checked = 0;
    for k in b_start.div_ceil(FPB)..a_end / FPB {
        let out = render(&mut r, k).unwrap();
        for i in 0..FPB {
            let f = k * FPB + i;
            for ch in 0..2 {
                let sa = pa[((a.cue_in + f - start) * 2) as usize + ch];
                let sb = pb[((b.cue_in + f - b_start) * 2) as usize + ch];
                let want = (0.0f32 + sa * ga * 1.0 + sb * gb * 1.0).clamp(-1.0, 1.0);
                assert_eq!(out[i as usize * 2 + ch], want, "frame {f}");
            }
        }
        checked += 1;
    }
    assert!(checked > 5);
}

#[test]
fn hard_fade_is_linear_and_ends_in_silence() {
    let st = Station::new();
    st.tone("music/a.wav", 10_000, 440.0);
    st.tone("music/b.wav", 3_000, 660.0);
    st.scan();
    st.write_log(vec![hard("A", "music/a.wav", at(10, 0, 0)), hard("B", "music/b.wav", at(10, 0, 5))]);
    let (a, b) = (st.analysis("music/a.wav"), st.analysis("music/b.wav"));
    let (ga, gb) = (play_gain(a.loudness_lufs, a.peak, -18.0), play_gain(b.loudness_lufs, b.peak, -18.0));
    let (pa, pb) = (decode_all(&st.audio("music/a.wav")).unwrap(), decode_all(&st.audio("music/b.wav")).unwrap());
    let start = frame(at(10, 0, 0));
    let h = frame(at(10, 0, 5));
    let fade = 50 * 48;
    let mut r = st.renderer();
    for k in (h - fade) / FPB - 1..h / FPB + 3 {
        let out = render(&mut r, k).unwrap();
        for i in 0..FPB {
            let f = k * FPB + i;
            for ch in 0..2 {
                let want = if f < h {
                    let factor = if f < h - fade { 1.0 } else { (h - f) as f32 / fade as f32 };
                    sa_at(&pa, a.cue_in + f - start, ch) * ga * factor
                } else {
                    sa_at(&pb, b.cue_in + f - h, ch) * gb
                };
                assert_eq!(out[i as usize * 2 + ch], want.clamp(-1.0, 1.0), "frame {f}");
            }
        }
    }
    // The last frame of A is at 1/fade of its level; from H on, A adds nothing.
    let last = render(&mut r, (h - 1) / FPB).unwrap();
    let i = ((h - 1) % FPB) as usize * 2;
    assert_eq!(last[i], sa_at(&pa, a.cue_in + h - 1 - start, 0) * ga * (1.0 / fade as f32));
}

fn sa_at(pcm: &[f32], n: u64, ch: usize) -> f32 {
    pcm[n as usize * 2 + ch]
}

#[test]
fn gain_is_applied() {
    let st = Station::new();
    st.tone("music/a.wav", 3_000, 440.0);
    st.scan();
    st.write_log(vec![hard("A", "music/a.wav", at(10, 0, 0))]);
    let a = st.analysis("music/a.wav");
    let gain = play_gain(a.loudness_lufs, a.peak, -18.0);
    assert!((gain - 1.0).abs() > 0.05, "gain {gain} too close to 1 to show");
    let pcm = decode_all(&st.audio("music/a.wav")).unwrap();
    let mut r = st.renderer();
    let b0 = block(at(10, 0, 0));
    for k in [0, 10, 100, 250] {
        let out = render(&mut r, b0 + k).unwrap();
        let from = (a.cue_in + k * FPB) as usize * 2;
        let want: Vec<f32> = pcm[from..from + SAMPLES].iter().map(|s| (s * gain).clamp(-1.0, 1.0)).collect();
        assert_eq!(out, want, "block {k}");
    }
}

#[test]
fn two_renderers_agree_block_for_block() {
    let tm = ten_minutes();
    let mut a = tm.st.renderer();
    let mut b = tm.st.renderer();
    let mut reference = Reference::new(&tm.st);
    for k in tm.first..tm.last {
        let sa = sum(&mut a, k);
        b.prepare(k, 30);
        let sb = sum(&mut b, k);
        assert_eq!(sa, sb, "block {k}");
        // Every block is written (a short gap between fill and the soft item as silence) and
        // is what the independent reference says.
        assert_eq!(sa, checksum(&reference.block(k)), "block {k} differs from the reference");
    }
}

#[test]
fn restart_mid_item_matches_continuous() {
    let tm = ten_minutes();
    let mut a = tm.st.renderer();
    let sums: Vec<u64> = (tm.first..tm.last).map(|k| sum(&mut a, k)).collect();
    let tl = timeline(&tm.st, frame(at(10, 1, 0)), &Settings::default()).unwrap();
    let mp3 = tl.placed.iter().find(|p| p.path.ends_with(".mp3") && p.start_frame > frame(at(10, 0, 30))).unwrap();
    let mid_mp3 = (mp3.start_frame + end_frame(mp3)) / 2 / FPB;
    let (p, q) = tl
        .placed
        .windows(2)
        .map(|w| (&w[0], &w[1]))
        .find(|(p, q)| q.start_frame + 3 * FPB < end_frame(p) && p.start_frame > frame(at(10, 0, 30)))
        .unwrap();
    let in_overlap = (q.start_frame + end_frame(p)) / 2 / FPB;
    let before_cut = tm.hard_at / FPB - 3;
    for n in [mid_mp3, in_overlap, before_cut] {
        let mut b = tm.st.renderer();
        for k in n..n + 500 {
            assert_eq!(sum(&mut b, k), sums[(k - tm.first) as usize], "restart at {n}, block {k}");
        }
    }
}

/// A fixed pseudo-random permutation.
fn shuffled(mut v: Vec<u64>) -> Vec<u64> {
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    for i in (1..v.len()).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        v.swap(i, (x % (i as u64 + 1)) as usize);
    }
    v
}

#[test]
fn random_access_matches_sequential() {
    let tm = ten_minutes();
    let range: Vec<u64> = (tm.hard_at / FPB - 300..tm.hard_at / FPB + 300).collect();
    let mut seq = tm.st.renderer();
    let want: HashMap<u64, u64> = range.iter().map(|&k| (k, sum(&mut seq, k))).collect();
    let mut rnd = tm.st.renderer();
    for k in shuffled(range) {
        assert_eq!(sum(&mut rnd, k), want[&k], "block {k}");
    }
}

#[test]
fn prepare_never_changes_output() {
    let tm = ten_minutes();
    let range = tm.hard_at / FPB - 3_000..tm.hard_at / FPB + 3_000;
    let mut plain = tm.st.renderer();
    let want: Vec<u64> = range.clone().map(|k| sum(&mut plain, k)).collect();
    let mut prepared = tm.st.renderer();
    for (i, k) in range.enumerate() {
        match i % 4 {
            0 => _ = prepared.prepare(k, 50),
            1 => _ = prepared.prepare(k + 1, 10),
            2 => _ = prepared.prepare(k + 2_000, 30),
            _ => {}
        }
        assert_eq!(sum(&mut prepared, k), want[i], "block {k}");
    }
}

/// The prepare budget decides only how much is decoded ahead per call: with a budget so small
/// that each call does one read, and one so large that each does everything, every block is the
/// same as without `prepare`.
#[test]
fn prepare_budget_never_changes_output() {
    let tm = ten_minutes();
    let range = tm.hard_at / FPB - 3_000..tm.hard_at / FPB + 3_000;
    let mut plain = tm.st.renderer();
    let want: Vec<u64> = range.clone().map(|k| sum(&mut plain, k)).collect();
    for budget in [Duration::ZERO, Duration::from_secs(3_600)] {
        // Offline renders, prepared in the pattern of `prepare_never_changes_output`.
        let mut prepared = tm.st.renderer();
        prepared.set_prepare_budget(budget);
        for (i, k) in range.clone().enumerate() {
            match i % 4 {
                0 => _ = prepared.prepare(k, 50),
                1 => _ = prepared.prepare(k + 1, 10),
                2 => _ = prepared.prepare(k + 2_000, 30),
                _ => {}
            }
            assert_eq!(sum(&mut prepared, k), want[i], "budget {budget:?}, block {k}");
        }
        // Engine renders: a slice of `prepare` before every block.
        let mut engine = tm.st.engine_renderer();
        engine.set_prepare_budget(budget);
        for (i, k) in range.clone().enumerate() {
            engine.prepare(k, 30);
            assert_eq!(sum(&mut engine, k), want[i], "budget {budget:?}, engine, block {k}");
        }
    }
}

#[test]
fn decode_observer_sees_every_decoder_call_and_changes_nothing() {
    use std::cell::RefCell;
    use std::rc::Rc;
    let tm = ten_minutes();
    let range = tm.hard_at / FPB - 1_500..tm.hard_at / FPB + 1_500;
    let mut plain = tm.st.renderer();
    let want: Vec<u64> = range.clone().map(|k| sum(&mut plain, k)).collect();
    let seen: Rc<RefCell<Vec<(DecodePhase, Date, String)>>> = Rc::default();
    let mut observed = tm.st.renderer();
    let log = seen.clone();
    observed.set_decode_observer(Box::new(move |phase, date, id| {
        log.borrow_mut().push((phase, date, id.to_string()));
    }));
    for (i, k) in range.clone().enumerate() {
        if i % 3 == 0 {
            observed.prepare(k, 100);
        }
        assert_eq!(sum(&mut observed, k), want[i], "block {k}");
    }
    let seen = seen.borrow();
    assert!(seen.len() > 100, "only {} calls seen", seen.len());
    // Strict Begin, End pairs, each pair naming one item of the log's day.
    for pair in seen.chunks(2) {
        assert_eq!(pair.len(), 2);
        assert_eq!((pair[0].0, pair[1].0), (DecodePhase::Begin, DecodePhase::End));
        assert_eq!((pair[0].1, &pair[0].2), (pair[1].1, &pair[1].2));
        assert_eq!(pair[0].1, DAY);
    }
    // Items on both sides of the hard event at 10:05 were decoded.
    let ids: std::collections::BTreeSet<&str> = seen.iter().map(|s| s.2.as_str()).collect();
    assert!(ids.contains("h2"), "{ids:?}");
    assert!(ids.iter().any(|id| id.starts_with('a')), "{ids:?}");
}

#[test]
fn increasing_blocks_do_not_reopen_files() {
    let st = Station::new();
    st.tone("music/a.wav", 20_000, 440.0);
    st.fixture("tone-44k-stereo.mp3", "music/m.mp3");
    st.scan();
    st.write_log(vec![hard("A", "music/a.wav", at(10, 0, 0)), none("M", "music/m.mp3", at(10, 0, 0))]);
    let mut r = st.renderer();
    let b0 = block(at(10, 0, 0));
    // Every block, then forward jumps, then the MP3 that follows.
    for k in (b0..b0 + 300).chain((b0 + 400..b0 + 1_900).step_by(97)).chain(b0 + 1_900..b0 + 2_150) {
        render(&mut r, k).unwrap();
    }
    assert_eq!(r.files_opened(), 2);
    // Going back re-opens.
    render(&mut r, b0 + 10).unwrap();
    assert_eq!(r.files_opened(), 3);
}

#[test]
fn mid_item_start_needs_no_catch_up() {
    let st = Station::new();
    st.tone("music/a.wav", 20_000, 440.0);
    st.scan();
    st.write_log(vec![hard("A", "music/a.wav", at(10, 0, 0))]);
    // 15 s into the item: with a store file that is a seek, not 720 000 frames of decoding.
    let k = block(at(10, 0, 15));
    let want = sum(&mut st.renderer(), k);
    let mut r = st.engine_renderer();
    assert_eq!(sum(&mut r, k), want);
    assert!(!r.prepare(k, 30), "nothing left to prepare");
    assert_eq!(sum(&mut r, k), want);
    assert_eq!(r.files_opened(), 1);
}

/// A store file of `frames` frames of silence, made sparse (a hand-written WAV header, then
/// the length set), so a 2-hour file costs no disk, with `marker` written at frame `at`.
fn sparse_store_file(path: &Path, frames: u64, at: u64, marker: &[i16]) {
    let data = frames * 4;
    let mut head = b"RIFF".to_vec();
    head.extend_from_slice(&((36 + data) as u32).to_le_bytes());
    head.extend_from_slice(b"WAVEfmt ");
    head.extend_from_slice(&16u32.to_le_bytes());
    head.extend_from_slice(&1u16.to_le_bytes());
    head.extend_from_slice(&2u16.to_le_bytes());
    head.extend_from_slice(&48_000u32.to_le_bytes());
    head.extend_from_slice(&(48_000u32 * 4).to_le_bytes());
    head.extend_from_slice(&4u16.to_le_bytes());
    head.extend_from_slice(&16u16.to_le_bytes());
    head.extend_from_slice(b"data");
    head.extend_from_slice(&(data as u32).to_le_bytes());
    use std::io::{Seek, SeekFrom, Write};
    let mut f = File::create(path).unwrap();
    f.set_len(head.len() as u64 + data).unwrap();
    f.write_all(&head).unwrap();
    f.seek(SeekFrom::Start(head.len() as u64 + at * 4)).unwrap();
    f.write_all(&bytes_of(marker)).unwrap();
}

fn bytes_of(samples: &[i16]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

#[test]
fn mid_file_start_is_instant() {
    use std::cell::RefCell;
    use std::rc::Rc;
    let st = Station::new();
    let frames = 7_150 * 48_000u64;
    fs::create_dir_all(st.dir.join("store")).unwrap();
    // A hand-made row for a 2-hour store file (analysing two hours is not what is tested).
    let at_frame = 110 * 60 * 48_000u64;
    let marker: Vec<i16> = (0..2 * FPB as usize).map(|i| (i as i16 % 2_000) * 7 - 3_000).collect();
    sparse_store_file(&st.dir.join("store").join("long.wav"), frames, at_frame, &marker);
    let mut ix = Index::open_rw(&st.dir).unwrap();
    let row = Row {
        path: "music/long.mp3".into(),
        version: 0,
        effective_ns: 0,
        status: Status::Ok,
        size: 1,
        mtime_ns: 1,
        category: "music".into(),
        analysis: Some(Analysis {
            frames,
            cue_in: 0,
            segue_at: 7_100 * 48_000,
            cue_out: 7_100 * 48_000,
            intro_end: None,
            cue_source: CueSource::Detected,
            loudness_lufs: -18.0,
            peak: 0.5,
            tags: Tags::default(),
        }),
        store_file: Some("long.wav".into()),
    };
    ix.commit(&row, Some(EARLY_NS)).unwrap();
    st.write_log(vec![hard("L", "music/long.mp3", at(10, 0, 0))]);
    let mut r = st.renderer();
    let calls: Rc<RefCell<u64>> = Rc::default();
    let counted = calls.clone();
    r.set_decode_observer(Box::new(move |phase, _, _| {
        if phase == DecodePhase::Begin {
            *counted.borrow_mut() += 1;
        }
    }));
    let k = block(at(10, 0, 0)) + 110 * 60 * 100;
    assert_eq!(k * FPB - frame(at(10, 0, 0)), at_frame);
    let t = Instant::now();
    let out = render(&mut r, k).expect("the block is written");
    let took = t.elapsed();
    assert!(took < Duration::from_secs(2), "the first block 110 minutes in took {took:?}");
    // The right frames: the marker, at the item's gain.
    let gain = play_gain(-18.0, 0.5, -18.0);
    for (i, s) in marker.iter().enumerate() {
        assert_eq!(out[i], (f32::from(*s) / 32768.0 * gain).clamp(-1.0, 1.0), "sample {i}");
    }
    assert_eq!(r.files_opened(), 1);
    // One open and one read, nothing before the frame asked for.
    assert_eq!(*calls.borrow(), 2);
}

#[test]
fn block_straddling_hard_event_mixes_both_segments() {
    let st = Station::new();
    st.tone("music/a.wav", 10_000, 440.0);
    st.tone("music/b.wav", 3_000, 660.0);
    st.scan();
    let h_time = at(10, 0, 5) + time::Duration::nanoseconds(3_100_000);
    st.write_log(vec![hard("A", "music/a.wav", at(10, 0, 0)), hard("B", "music/b.wav", h_time)]);
    let h = frame(h_time);
    assert_ne!(h % FPB, 0, "the hard event must fall inside a block");
    let (a, b) = (st.analysis("music/a.wav"), st.analysis("music/b.wav"));
    let (ga, gb) = (play_gain(a.loudness_lufs, a.peak, -18.0), play_gain(b.loudness_lufs, b.peak, -18.0));
    let (pa, pb) = (decode_all(&st.audio("music/a.wav")).unwrap(), decode_all(&st.audio("music/b.wav")).unwrap());
    let start = frame(at(10, 0, 0));
    let fade = 50 * 48;
    let k = h / FPB;
    let mut r = st.renderer();
    let out = render(&mut r, k).unwrap();
    for i in 0..FPB {
        let f = k * FPB + i;
        for ch in 0..2 {
            let want = if f < h {
                let factor = (h - f) as f32 / fade as f32;
                sa_at(&pa, a.cue_in + f - start, ch) * ga * factor
            } else {
                sa_at(&pb, b.cue_in + f - h, ch) * gb
            };
            assert_eq!(out[i as usize * 2 + ch], want.clamp(-1.0, 1.0), "frame {f}");
        }
    }
    assert_eq!(r.sounding(k), vec![(DAY, "A".to_string()), (DAY, "B".to_string())]);
    assert_eq!(r.sounding(k + 1), vec![(DAY, "B".to_string())]);
}

/// A (cut segue) then B, soft, `gap_ms` (plus under 1 ms) after A ends. No fill category.
fn gap_station(gap_ms: u64) -> (Station, u64, u64) {
    let st = Station::new();
    st.tone("music/a.wav", 3_000, 440.0);
    st.tone("music/b.wav", 3_000, 660.0);
    st.scan();
    let a = st.analysis("music/a.wav");
    let a_ms = (a.cue_out - a.cue_in).div_ceil(48);
    let b_time = at(10, 0, 0) + time::Duration::milliseconds((a_ms + gap_ms) as i64);
    st.write_log(vec![
        cut(hard("A", "music/a.wav", at(10, 0, 0))),
        item("B", "music/b.wav", b_time, Timing::Soft),
    ]);
    let a_end = frame(at(10, 0, 0)) + (a.cue_out - a.cue_in);
    (st, a_end, frame(b_time))
}

#[test]
fn short_gap_is_written_as_silence() {
    let (st, a_end, b_start) = gap_station(1_000);
    let mut r = st.renderer();
    let mut reference = Reference::new(&st);
    for k in a_end / FPB - 5..b_start / FPB + 5 {
        let out = render(&mut r, k).unwrap_or_else(|| panic!("block {k} not written"));
        assert_eq!(out, reference.block(k), "block {k}");
        if k * FPB >= a_end && (k + 1) * FPB <= b_start {
            assert!(out.iter().all(|&s| s == 0.0));
        }
    }
    let gaps = r.take_events().into_iter().filter(|e| matches!(e, RenderEvent::Gap { .. })).count();
    assert_eq!(gaps, 1);
}

#[test]
fn long_gap_returns_false_and_leaves_out_untouched() {
    let (st, a_end, b_start) = gap_station(5_000);
    let mut r = st.renderer();
    for k in a_end / FPB - 5..b_start / FPB + 5 {
        let written = render(&mut r, k).is_some();
        let whole_a = (k + 1) * FPB <= a_end;
        let whole_b = k * FPB >= b_start;
        assert_eq!(written, whole_a || whole_b, "block {k}");
    }
    // Random access gives the same answers.
    let mut fresh = st.renderer();
    assert!(render(&mut fresh, (a_end + b_start) / 2 / FPB).is_none());
    assert!(render(&mut fresh, a_end / FPB - 3).is_some());
    let gaps = r.take_events().into_iter().filter(|e| matches!(e, RenderEvent::Gap { .. })).count();
    assert_eq!(gaps, 1);
}

#[test]
fn no_log_returns_false_and_emits_once() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("test-station");
    // Nothing exists yet: not even the station directory.
    let mut r = Renderer::new(&dir, Settings::default()).unwrap();
    let b0 = block(at(10, 0, 0));
    for k in b0..b0 + 300 {
        assert!(render(&mut r, k).is_none());
    }
    let events = r.take_events();
    assert_eq!(events, vec![RenderEvent::NoLog { block: b0 }]);
    // The station appears; within a second of block time the renderer finds it.
    fs::create_dir_all(dir.join("audio/music")).unwrap();
    fs::create_dir_all(dir.join("logs")).unwrap();
    let st = Station { _tmp: tmp, dir };
    st.tone("music/a.wav", 10_000, 440.0);
    st.scan();
    st.write_log(vec![hard("A", "music/a.wav", at(10, 0, 0))]);
    let first = (b0 + 300..b0 + 500).find(|&k| render(&mut r, k).is_some()).unwrap();
    assert!(first <= b0 + 400, "found only at {first}");
    assert!(!r.take_events().iter().any(|e| matches!(e, RenderEvent::NoLog { .. })));
}

/// Frames a damaged file gives before its decoder stops (ends or fails).
/// Commits the next version of `rel`'s row claiming `extra` more frames than its store file
/// holds (cue points and frame count moved out), as a damaged index would.
fn claim_more_frames(st: &Station, rel: &str, extra: u64) {
    let mut row = st.row(rel);
    let a = row.analysis.as_mut().unwrap();
    (a.frames, a.segue_at, a.cue_out) = (a.frames + extra, a.segue_at + extra, a.cue_out + extra);
    Index::open_rw(&st.dir).unwrap().commit(&row, Some(EARLY_NS + 1)).unwrap();
}

#[test]
fn store_file_ending_before_the_item_fails_at_the_same_frame_everywhere() {
    let st = Station::new();
    st.tone("music/a.wav", 6_000, 440.0);
    st.tone("music/b.wav", 3_000, 660.0);
    st.scan();
    let (held, cue_out) = (st.analysis("music/a.wav").frames, st.analysis("music/a.wav").cue_out);
    claim_more_frames(&st, "music/a.wav", 48_000);
    st.write_log(vec![cut(hard("A", "music/a.wav", at(10, 0, 0))), none("B", "music/b.wav", at(10, 0, 0))]);
    let pa = timeline(&st, frame(at(10, 0, 0)), &Settings::default()).unwrap().placed[0].clone();
    assert_eq!(pa.file_to, cue_out + 48_000);
    assert!(pa.file_to > held);
    // The file gives frames up to `held`; blocks wholly before that program frame are written.
    let stop = pa.start_frame + held - pa.file_from;
    let range: Vec<u64> = (pa.start_frame / FPB..end_frame(&pa) / FPB + 100).collect();
    let mut fresh = st.renderer();
    let want: Vec<u64> = range.iter().map(|&k| sum(&mut fresh, k)).collect();
    let mid = (pa.start_frame + stop) / 2 / FPB;
    let mut restarted = st.renderer();
    let mut prepared = st.renderer();
    for (i, &k) in range.iter().enumerate() {
        if k >= mid {
            assert_eq!(sum(&mut restarted, k), want[i], "restarted, block {k}");
        }
        prepared.prepare(k, [30, 7, 50][i % 3]);
        assert_eq!(sum(&mut prepared, k), want[i], "prepared, block {k}");
    }
    let unwritten: Vec<u64> = range.iter().zip(&want).filter(|(_, s)| **s == 0).map(|(&k, _)| k).collect();
    assert_eq!(unwritten, (stop / FPB..end_frame(&pa).div_ceil(FPB)).collect::<Vec<_>>());
    let failed: Vec<_> = fresh.take_events().into_iter().filter(|e| matches!(e, RenderEvent::DecodeFailed { .. })).collect();
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(matches!(&failed[0], RenderEvent::DecodeFailed { item_id, .. } if item_id == "A"));
    // B still starts where the timeline put it.
    let pb = timeline(&st, frame(at(10, 0, 0)), &Settings::default()).unwrap().placed[1].clone();
    let mut reference = Reference::new(&st);
    for k in pb.start_frame.div_ceil(FPB)..pb.start_frame.div_ceil(FPB) + 200 {
        assert_eq!(render(&mut fresh, k).unwrap(), reference.block(k), "block {k}");
    }
}

#[test]
fn missing_store_file_reports_mismatch() {
    let st = Station::new();
    st.tone("music/a.wav", 3_000, 440.0);
    st.tone("music/b.wav", 3_000, 660.0);
    st.scan();
    st.write_log(vec![cut(hard("A", "music/a.wav", at(10, 0, 0))), none("B", "music/b.wav", at(10, 0, 0))]);
    let tl = timeline(&st, frame(at(10, 0, 0)), &Settings::default()).unwrap();
    fs::remove_file(st.store("music/a.wav")).unwrap();
    let mut r = st.renderer();
    for k in tl.placed[0].start_frame / FPB..end_frame(&tl.placed[0]) / FPB {
        assert!(render(&mut r, k).is_none(), "block {k}");
    }
    for k in tl.placed[1].start_frame.div_ceil(FPB)..tl.placed[1].start_frame.div_ceil(FPB) + 100 {
        assert!(render(&mut r, k).is_some(), "block {k}");
    }
    let events = r.take_events();
    let mismatches: Vec<_> = events.iter().filter(|e| matches!(e, RenderEvent::FileMismatch { .. })).collect();
    assert_eq!(mismatches.len(), 1, "{events:?}");
    assert!(matches!(mismatches[0], RenderEvent::FileMismatch { item_id, .. } if item_id == "A"));
}

#[test]
fn store_file_that_is_not_a_store_file_reports_mismatch() {
    let st = Station::new();
    st.tone("music/a.wav", 3_000, 440.0);
    st.scan();
    st.write_log(vec![hard("A", "music/a.wav", at(10, 0, 0))]);
    fs::write(st.store("music/a.wav"), b"not a wave file at all").unwrap();
    let mut r = st.renderer();
    assert!(render(&mut r, block(at(10, 0, 1))).is_none());
    let events = r.take_events();
    assert!(events.iter().any(|e| matches!(e, RenderEvent::FileMismatch { item_id, .. } if item_id == "A")), "{events:?}");
}

#[test]
fn voice_reads_store_not_source() {
    let st = Station::new();
    st.tone("music/a.wav", 4_000, 440.0);
    st.tone("music/b.wav", 4_000, 660.0);
    st.scan();
    st.write_log(vec![hard("A", "music/a.wav", at(10, 0, 0)), none("B", "music/b.wav", at(10, 0, 0))]);
    let b0 = block(at(10, 0, 0));
    let mut reference = Reference::new(&st);
    let want: Vec<Vec<f32>> = (b0..b0 + 800).map(|k| reference.block(k)).collect();
    assert!(want.iter().any(|b| b.iter().any(|&s| s != 0.0)));
    // The sources are gone; the items still render, as before.
    fs::remove_file(st.audio("music/a.wav")).unwrap();
    fs::remove_file(st.audio("music/b.wav")).unwrap();
    let mut r = st.renderer();
    for k in b0..b0 + 800 {
        assert_eq!(render(&mut r, k).unwrap(), want[(k - b0) as usize], "block {k}");
    }
    assert!(!r.take_events().iter().any(|e| matches!(e, RenderEvent::FileMismatch { .. } | RenderEvent::DecodeFailed { .. })));
}

#[test]
fn skip_appended_while_running_is_applied() {
    let st = Station::new();
    st.tone("music/a.wav", 20_000, 440.0);
    st.tone("music/b.wav", 10_000, 660.0);
    st.scan();
    st.write_log(vec![hard("A", "music/a.wav", at(10, 0, 0)), none("B", "music/b.wav", at(10, 0, 0))]);
    let b0 = block(at(10, 0, 0));
    let mut unskipped = st.renderer();
    let plain: Vec<u64> = (b0 + 500..b0 + 1_500).map(|k| sum(&mut unskipped, k)).collect();
    let mut r = st.renderer();
    for k in b0..b0 + 500 {
        render(&mut r, k).unwrap();
    }
    let skip_block = b0 + 600;
    append_skip(&st.dir.join("state"), &Skip { log_date: DAY, item_id: "A".into(), from_block: skip_block }).unwrap();
    let mut fresh = st.renderer();
    for k in b0 + 500..b0 + 1_500 {
        let s = sum(&mut r, k);
        assert_eq!(s, sum(&mut fresh, k), "block {k}");
        assert_ne!(s, 0, "block {k}");
        let i = (k - b0 - 500) as usize;
        if k < skip_block {
            assert_eq!(s, plain[i], "block {k} before the skip changed");
        }
    }
    assert_ne!(sum(&mut r, skip_block + 50), plain[150]);
    let a_b = vec![(DAY, "A".to_string()), (DAY, "B".to_string())];
    assert_eq!(r.sounding(skip_block), a_b);
    // A's 20 ms fade is over two blocks later; B started at the skip.
    assert_eq!(r.sounding(skip_block + 2), vec![(DAY, "B".to_string())]);
}

/// A skip list that cannot be read (here: a folder where the file should be; on Windows, a
/// scanner holding the file) keeps the list already read, reports once, and is read again
/// once it can be.
#[test]
fn unreadable_skip_list_keeps_the_previous_one() {
    let st = Station::new();
    st.tone("music/a.wav", 20_000, 440.0);
    st.tone("music/b.wav", 10_000, 660.0);
    st.scan();
    st.write_log(vec![hard("A", "music/a.wav", at(10, 0, 0)), none("B", "music/b.wav", at(10, 0, 0))]);
    let b0 = block(at(10, 0, 0));
    let state = st.dir.join("state");
    let skip_block = b0 + 600;
    append_skip(&state, &Skip { log_date: DAY, item_id: "A".into(), from_block: skip_block }).unwrap();
    let mut r = st.renderer();
    render(&mut r, b0).unwrap();
    assert_eq!(r.sounding(skip_block + 2), vec![(DAY, "B".to_string())]);
    // The file turns unreadable (its length, as `stat` sees it, changes too).
    let file = state.join(aired_render::SKIPS_FILE);
    let saved = fs::read(&file).unwrap();
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    for k in b0 + 1..b0 + 300 {
        render(&mut r, k).unwrap();
    }
    assert_eq!(r.sounding(skip_block + 2), vec![(DAY, "B".to_string())], "the skip was lost");
    let unreadable =
        r.take_events().into_iter().filter(|e| matches!(e, RenderEvent::SkipsUnreadable { .. })).count();
    assert_eq!(unreadable, 1, "once per outage");
    // Readable again: read anew, and a later outage is reported again.
    fs::remove_dir(&file).unwrap();
    fs::write(&file, &saved).unwrap();
    render(&mut r, b0 + 300).unwrap();
    assert_eq!(r.sounding(skip_block + 2), vec![(DAY, "B".to_string())]);
    assert_eq!(aired_render::read_skips(&state).unwrap().len(), 1);
    // A missing file is an empty list, not an error.
    fs::remove_file(&file).unwrap();
    assert!(aired_render::read_skips(&state).unwrap().is_empty());
}

/// Runs `r` the way an engine does, from playhead `p0` to `until`, the playhead moving `step`
/// blocks per pass (a slow machine): a slice of `prepare`, the 30-block window, then decoding
/// ahead. Returns, for each decoder call that began, its item and the playhead at the time.
fn run_like_an_engine(r: &mut Renderer, p0: u64, until: u64, step: u64) -> Vec<(String, u64)> {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    let playhead = Rc::new(Cell::new(p0));
    let began: Rc<RefCell<Vec<(String, u64)>>> = Rc::default();
    let (ph, log) = (playhead.clone(), began.clone());
    r.set_decode_observer(Box::new(move |phase, _, id| {
        if phase == DecodePhase::Begin {
            log.borrow_mut().push((id.to_string(), ph.get()));
        }
    }));
    let mut next = 0;
    let mut out = vec![0.0f32; SAMPLES];
    while playhead.get() < until {
        let p = playhead.get();
        let window = p.max(next)..p + 30;
        let busy = r.prepare(window.start, 30);
        for k in window {
            r.render_block(k, &mut out).unwrap();
            next = k + 1;
        }
        if !busy {
            r.prepare(p, 1_000);
        }
        playhead.set(p + step);
    }
    began.take()
}

/// Regression (found by the Task 11 harness): with a skip already appended whose `from_block`
/// passes while a fresh renderer is still starting up (catching up the item from its first
/// frame), the skipped item is decoded only while it still sounds at or after the playhead;
/// and a renderer started after `from_block` never decodes it.
#[test]
fn skip_passing_during_start_up_never_decodes_the_item_after_it() {
    let st = Station::new();
    st.tone("music/a.wav", 20_000, 440.0);
    st.tone("music/b.wav", 20_000, 660.0);
    st.tone("music/c.wav", 20_000, 550.0);
    st.scan();
    st.write_log(vec![
        hard("A", "music/a.wav", at(10, 0, 0)),
        none("B", "music/b.wav", at(10, 0, 0)),
        none("C", "music/c.wav", at(10, 0, 0)),
    ]);
    let b0 = block(at(10, 0, 0));
    let mut plain = st.renderer();
    let b_start = (b0..b0 + 3_000).find(|&k| sum(&mut plain, k) != 0 && plain.sounding(k).iter().any(|s| s.1 == "B")).unwrap();
    // B is cut 15 s in, half a skip delay after the first renderer starts.
    let from = b_start + 1_500;
    append_skip(&st.dir.join("state"), &Skip { log_date: DAY, item_id: "B".into(), from_block: from }).unwrap();
    let mut skipped = st.renderer();
    let last_b = (from - 10..from + 10)
        .filter(|&k| {
            sum(&mut skipped, k);
            skipped.sounding(k).iter().any(|s| s.1 == "B")
        })
        .max()
        .unwrap();
    assert!((from..from + 3).contains(&last_b), "B sounds to {last_b}, skip at {from}");

    // Started 50 blocks before the skip: catching B up from its first frame takes several
    // passes, during which the playhead goes past the skip.
    let began = run_like_an_engine(&mut st.engine_renderer(), from - 50, from + 500, 20);
    let b_at: Vec<u64> = began.iter().filter(|(id, _)| id == "B").map(|&(_, p)| p).collect();
    assert!(!b_at.is_empty(), "B was never decoded while it sounded");
    assert!(b_at.iter().all(|&p| p <= last_b), "B decoded at playheads {b_at:?}; it sounds to {last_b}");
    assert!(began.iter().any(|(id, _)| id == "C"), "C never decoded");

    // Started once the skip has passed: B is never touched.
    for p0 in [last_b + 1, from + 40] {
        let began = run_like_an_engine(&mut st.engine_renderer(), p0, from + 500, 5);
        assert!(began.iter().all(|(id, _)| id != "B"), "started at {p0}: B decoded");
    }
}

// ---------------------------------------------------------------------------------------------
// Measurements (run by hand: cargo test --release -p aired-render -- --ignored --nocapture).

#[test]
#[ignore = "measurement: renders 24 hours"]
fn full_day_render_speed() {
    let st = Station::new();
    // Three distinct files of 3 m 10 s; 456 items, 19 an hour, each hour's first one hard.
    for (i, freq) in [440.0, 550.0, 660.0].iter().enumerate() {
        let shape = Shape {
            lead_silence_ms: 0,
            body_ms: 189_000,
            fade_out_ms: 1_000,
            tail_silence_ms: 0,
            freq_hz: *freq,
            level_dbfs: -12.0,
        };
        st.write_tone(&format!("music/s{i}.wav"), shape);
    }
    st.scan();
    let mut items = Vec::new();
    for h in 0..24u8 {
        items.push(hard(&format!("h{h}"), "music/s0.wav", at(h, 0, 0)));
        for j in 1..19 {
            items.push(none(&format!("h{h}i{j}"), &format!("music/s{}.wav", j % 3), at(h, 0, 0)));
        }
    }
    assert_eq!(items.len(), 456);
    st.write_log(items);
    let sums = st.dir.join("sums.bin");
    let t = Instant::now();
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_aired-render"))
        .arg("--station-dir")
        .arg(&st.dir)
        .args(["--from", "2026-06-01T00:00:00Z", "--seconds", "86400", "--checksums"])
        .arg(&sums)
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    let took = t.elapsed();
    assert!(status.success());
    let bytes = fs::read(&sums).unwrap();
    assert_eq!(bytes.len(), 8_640_000 * 8);
    let written = bytes.chunks_exact(8).filter(|c| c != &[0u8; 8]).count();
    println!(
        "full_day_render_speed: 24 h (456 items) rendered in {:.1} s on one thread; {written} of 8640000 blocks written",
        took.as_secs_f64()
    );
}

// ---------------------------------------------------------------------------------------------
// The offline program.

#[test]
fn offline_render_writes_checksums_and_wav() {
    let st = Station::new();
    st.tone("music/a.wav", 2_000, 440.0);
    st.scan();
    st.write_log(vec![hard("A", "music/a.wav", at(10, 0, 0))]);
    let (sums, wav) = (st.dir.join("sums.bin"), st.dir.join("out.wav"));
    let status = std::process::Command::new(env!("CARGO_BIN_EXE_aired-render"))
        .arg("--station-dir")
        .arg(&st.dir)
        .args(["--from", "2026-06-01T11:59:59+02:00", "--seconds", "4", "--checksums"])
        .arg(&sums)
        .arg("--wav")
        .arg(&wav)
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    let bytes = fs::read(&sums).unwrap();
    assert_eq!(bytes.len(), 400 * 8);
    let got: Vec<u64> = bytes.chunks_exact(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect();
    let mut r = st.renderer();
    let b0 = block(at(9, 59, 59));
    let want: Vec<u64> = (b0..b0 + 400).map(|k| sum(&mut r, k)).collect();
    assert_eq!(got, want);
    assert_eq!(got[..100], [0; 100]);
    assert!(got[100..300].iter().all(|&s| s != 0));
    let pcm = decode_all(&wav).unwrap();
    assert_eq!(pcm.len(), 400 * SAMPLES);
}

// ---------------------------------------------------------------------------------------------
// Fix round 1.

fn on(date: Date, h: u8, m: u8, s: u8) -> OffsetDateTime {
    date.with_hms(h, m, s).unwrap().assume_utc()
}

#[test]
fn missing_file_is_tried_again_each_second_of_block_time() {
    let st = Station::new();
    st.tone("music/a.wav", 10_000, 440.0);
    st.scan();
    st.write_log(vec![hard("A", "music/a.wav", at(10, 0, 0))]);
    let path = st.store("music/a.wav");
    let away = st.dir.join("a.wav.away");
    fs::rename(&path, &away).unwrap();
    let b0 = block(at(10, 0, 0));
    assert_eq!(b0 % 100, 0);
    let mut plain = st.renderer();
    let mut prepared = st.renderer();
    let mut reference = Reference::new(&st);
    for k in b0..b0 + 350 {
        if k == b0 + 150 {
            // Back, as it was.
            fs::rename(&away, &path).unwrap();
        }
        prepared.prepare(k, 30);
        let (p, q) = (render(&mut plain, k), render(&mut prepared, k));
        assert_eq!(p, q, "block {k}");
        // The renders of 10:00:01 failed to open the file; the next try is at 10:00:02.
        if k < b0 + 200 {
            assert!(p.is_none(), "block {k}");
        } else {
            assert_eq!(p.unwrap(), reference.block(k), "block {k}");
        }
    }
    for r in [&mut plain, &mut prepared] {
        let events = r.take_events();
        let mismatches = events.iter().filter(|e| matches!(e, RenderEvent::FileMismatch { block, .. } if *block == b0)).count();
        assert_eq!(mismatches, 1, "{events:?}");
        assert!(!events.iter().any(|e| matches!(e, RenderEvent::DecodeFailed { .. })));
    }
}

#[test]
fn log_set_follows_the_utc_date() {
    let st = Station::new();
    st.tone("music/a.wav", 30_000, 440.0);
    st.tone("music/b.wav", 10_000, 660.0);
    st.scan();
    let day2 = DAY.next_day().unwrap();
    st.write_log(vec![hard("A", "music/a.wav", on(DAY, 23, 59, 40))]);
    st.write_log_for(day2, vec![hard("B", "music/b.wav", on(day2, 0, 0, 5))]);
    let mut r = st.renderer();
    let mut reference = Reference::new(&st);
    let (from, to) = (block(on(DAY, 23, 59, 40)), block(on(day2, 0, 0, 15)));
    for k in from..to {
        let out = render(&mut r, k).unwrap_or_else(|| panic!("block {k} not written"));
        assert_eq!(out, reference.block(k), "block {k}");
    }
    assert_eq!(r.sounding(block(on(day2, 0, 0, 7))), vec![(day2, "B".to_string())]);
    // A renderer that starts after midnight (its set is 06-01..06-03) agrees.
    let mut late = st.renderer();
    for k in block(on(day2, 0, 0, 1))..to {
        assert_eq!(render(&mut late, k).unwrap(), reference.block(k), "block {k}");
    }
}

#[test]
fn unreadable_log_is_reported_once_and_ignored() {
    let st = Station::new();
    st.tone("music/a.wav", 10_000, 440.0);
    st.scan();
    st.write_log(vec![hard("A", "music/a.wav", at(10, 0, 0))]);
    let day2 = DAY.next_day().unwrap();
    // A published version whose file was then spoilt.
    st.write_log_for(day2, vec![hard("B", "music/a.wav", on(day2, 10, 0, 0))]);
    fs::write(version_path(&st.dir.join("state"), day2, 1), "this is not a log").unwrap();
    let mut r = st.renderer();
    let mut reference = Reference::new(&st);
    let b0 = block(at(10, 0, 0));
    for k in b0..b0 + 500 {
        assert_eq!(render(&mut r, k).unwrap(), reference.block(k), "block {k}");
    }
    let events = r.take_events();
    let unreadable: Vec<_> = events.iter().filter(|e| matches!(e, RenderEvent::LogUnreadable { .. })).collect();
    assert_eq!(unreadable.len(), 1, "{events:?}");
    assert!(matches!(unreadable[0], RenderEvent::LogUnreadable { log_date, .. } if *log_date == day2));
}

#[test]
fn next_days_log_appearing_is_picked_up_at_the_next_block() {
    let st = Station::new();
    st.tone("music/a.wav", 3_000, 440.0);
    st.tone("music/b.wav", 3_000, 660.0);
    st.scan();
    st.write_log(vec![hard("A", "music/a.wav", at(12, 0, 0))]);
    let day2 = DAY.next_day().unwrap();
    let b_time = at(12, 0, 6).to_offset(time::UtcOffset::from_hms(14, 0, 0).unwrap());
    let b0 = block(at(12, 0, 0));
    let mut r = st.renderer();
    for k in b0..b0 + 450 {
        render(&mut r, k);
    }
    // Tomorrow's log appears; it starts B at 12:00:06 UTC (02:00:06 on 06-02 at +14:00).
    st.write_log_for(day2, vec![hard("B", "music/b.wav", b_time)]);
    let b_block = block(at(12, 0, 7));
    assert!(r.sounding(b_block).is_empty(), "the list was read before a block");
    // The list is looked at before every block.
    render(&mut r, b0 + 450);
    assert_eq!(r.sounding(b_block), vec![(day2, "B".to_string())]);
    let mut reference = Reference::new(&st);
    for k in b0 + 600..b0 + 900 {
        assert_eq!(render(&mut r, k).unwrap(), reference.block(k), "block {k}");
    }
}

#[test]
fn item_and_stand_in_events_fire_once_at_their_blocks() {
    let st = Station::new();
    st.tone("music/a.wav", 2_000, 440.0);
    st.tone("fill/f.wav", 3_000, 550.0);
    st.scan();
    // B's file does not exist: a fill file stands in for it.
    st.write_log(vec![hard("A", "music/a.wav", at(10, 0, 0)), none("B", "music/missing.wav", at(10, 0, 0))]);
    let tl = timeline(&st, frame(at(10, 0, 0)), &Settings::default()).unwrap();
    let (pa, pb) = (&tl.placed[0], &tl.placed[1]);
    assert_eq!(pb.outcome, aired_render::Outcome::StandIn { for_item: "B".into() });
    let mut r = st.renderer();
    let (from, to) = (pa.start_frame / FPB - 50, end_frame(pb) / FPB + 50);
    for k in from..to {
        render(&mut r, k);
    }
    // Rendering earlier blocks again adds nothing.
    for k in from..from + 300 {
        render(&mut r, k);
    }
    let mut got: Vec<String> = r
        .take_events()
        .into_iter()
        .filter(|e| matches!(e, RenderEvent::ItemStart { .. } | RenderEvent::ItemEnd { .. } | RenderEvent::StandIn { .. }))
        .map(|e| format!("{e:?}"))
        .collect();
    let ev = |e: RenderEvent| format!("{e:?}");
    let mut want = vec![
        ev(RenderEvent::ItemStart { block: pa.start_frame / FPB, log_date: DAY, item_id: "A".into() }),
        ev(RenderEvent::ItemEnd { block: (end_frame(pa) - 1) / FPB, log_date: DAY, item_id: "A".into() }),
        ev(RenderEvent::ItemStart { block: pb.start_frame / FPB, log_date: DAY, item_id: "B".into() }),
        ev(RenderEvent::StandIn { block: pb.start_frame / FPB, log_date: DAY, item_id: "B".into(), path: "fill/f.wav".into() }),
        ev(RenderEvent::ItemEnd { block: (end_frame(pb) - 1) / FPB, log_date: DAY, item_id: "B".into() }),
    ];
    got.sort();
    want.sort();
    assert_eq!(got, want);
}

// ---------------------------------------------------------------------------------------------
// Files and logs that change under a running renderer. Two engines may then differ only in
// that one writes a block the other leaves unwritten; a block both write is the same.

/// Every block both renderers wrote is the same, and the reference's.
fn only_written_or_not(k: u64, a: &Option<Vec<f32>>, b: &Option<Vec<f32>>, reference: &[f32]) {
    for out in [a, b].into_iter().flatten() {
        assert_eq!(out.as_slice(), reference, "block {k}: written, but not the programme");
    }
}

/// The source is not what plays: overwriting it in place (same path, same size, other audio),
/// then replacing it by a rename, while the item is on air changes no block.
#[test]
fn overwritten_source_does_not_disturb_air() {
    let st = Station::new();
    let path = st.tone("music/a.wav", 10_000, 440.0);
    st.scan();
    st.write_log(vec![hard("A", "music/a.wav", at(10, 0, 0))]);
    let b0 = block(at(10, 0, 0));
    let mut reference = Reference::new(&st);
    let want: Vec<Vec<f32>> = (b0..b0 + 600).map(|k| reference.block(k)).collect();

    let mut r = st.renderer();
    for k in b0..b0 + 600 {
        if k == b0 + 205 {
            // Rewritten in place with other audio of the same length, as an editor saving
            // over it does.
            let other = tone(48_000, 2, Shape { freq_hz: 880.0, ..shape_440() });
            let rewritten = st.dir.join("other.wav");
            write_wav_i16(&rewritten, 48_000, 2, &other).unwrap();
            let bytes = fs::read(&rewritten).unwrap();
            assert_eq!(bytes.len() as u64, fs::metadata(&path).unwrap().len(), "the rewrite must keep the size");
            use std::io::Write;
            let mut f = fs::OpenOptions::new().write(true).open(&path).unwrap();
            f.write_all(&bytes).unwrap();
            f.sync_all().unwrap();
        }
        if k == b0 + 350 {
            // Replaced (copied in beside it, then renamed over it, as a sync tool does).
            let fresh = st.dir.join("a.wav.new");
            write_wav_i16(&fresh, 48_000, 2, &tone(48_000, 2, Shape { body_ms: 12_000, ..shape_440() })).unwrap();
            fs::rename(&fresh, &path).unwrap();
        }
        r.prepare(k, 30);
        assert_eq!(render(&mut r, k).as_ref(), Some(&want[(k - b0) as usize]), "block {k}");
    }
    let events = r.take_events();
    assert!(!events.iter().any(|e| matches!(e, RenderEvent::FileMismatch { .. } | RenderEvent::DecodeFailed { .. })), "{events:?}");
}

fn shape_440() -> Shape {
    Shape { lead_silence_ms: 100, body_ms: 10_000, fade_out_ms: 200, tail_silence_ms: 100, freq_hz: 440.0, level_dbfs: -12.0 }
}

#[test]
fn read_error_mid_item_is_retried_at_the_next_block_second() {
    let st = Station::new();
    st.tone("music/a.wav", 10_000, 660.0);
    st.scan();
    st.write_log(vec![hard("A", "music/a.wav", at(10, 0, 0))]);
    let b0 = block(at(10, 0, 0));
    let mut reference = Reference::new(&st);
    let want: Vec<Vec<f32>> = (b0..b0 + 700).map(|k| reference.block(k)).collect();

    // `a` reads straight through; its read fails once in the middle of 10:00:02.
    // `b` starts later, reads without trouble, and decodes ahead with `prepare` as an engine.
    let mut a = st.renderer();
    let mut b = st.renderer();
    for k in b0..b0 + 700 {
        if k == b0 + 250 {
            a.inject_read_error("A");
        }
        let out_a = render(&mut a, k);
        let out_b = if k >= b0 + 120 {
            b.prepare(k, 30);
            render(&mut b, k)
        } else {
            None
        };
        only_written_or_not(k, &out_a, &out_b, &want[(k - b0) as usize]);
        if k >= b0 + 120 {
            assert!(out_b.is_some(), "block {k}");
        }
        // `a` reads only what each block needs, so the failed read is block 250's own: from
        // there through the end of that second its blocks are unwritten (no reopen within the
        // second); from 10:00:03 the file is reopened and decoded from its first frame, and
        // gives the same frames as ever.
        assert_eq!(out_a.is_some(), !(b0 + 250..b0 + 300).contains(&k), "block {k}");
    }
    let failed: Vec<_> = a.take_events().into_iter().filter(|e| matches!(e, RenderEvent::DecodeFailed { .. })).collect();
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(matches!(&failed[0], RenderEvent::DecodeFailed { reason, .. } if reason.contains("i/o error")), "{failed:?}");
    // Opened once, then once more at 10:00:03 (decoding from the start).
    assert_eq!(a.files_opened(), 2);
}

#[test]
fn read_error_holds_the_voice_until_the_next_second_whatever_prepare_does() {
    let st = Station::new();
    st.tone("music/a.wav", 10_000, 440.0);
    st.scan();
    st.write_log(vec![hard("A", "music/a.wav", at(10, 0, 0))]);
    let b0 = block(at(10, 0, 0));
    let mut reference = Reference::new(&st);
    let mut r = st.renderer();
    let mut written = Vec::new();
    let mut reopened_at = None;
    for k in b0..b0 + 500 {
        if k == b0 + 230 {
            r.inject_read_error("A");
        }
        r.prepare(k, 30);
        let out = render(&mut r, k);
        if let Some(out) = &out {
            assert_eq!(out, &reference.block(k), "block {k}");
        }
        written.push(out.is_some());
        if reopened_at.is_none() && r.files_opened() == 2 {
            reopened_at = Some(k);
        }
    }
    // The failed read is the render's own (`prepare` reads nothing): blocks go unwritten from
    // it to the end of that second of block time, and the file is reopened only from the next
    // second on, whatever `prepare` does meanwhile.
    let w = |k: u64| written[(k - b0) as usize];
    assert!((b0..b0 + 230).all(w), "{written:?}");
    assert!((b0 + 230..b0 + 300).all(|k| !w(k)), "{written:?}");
    assert!((b0 + 300..b0 + 500).all(w), "{written:?}");
    let reopened_at = reopened_at.expect("reopened");
    assert!(reopened_at >= b0 + 300, "reopened at block {reopened_at}");
}

#[test]
fn segment_without_a_hard_anchor_is_reported_once() {
    let st = Station::new();
    st.tone("music/a.wav", 3_000, 440.0);
    st.tone("music/b.wav", 3_000, 660.0);
    st.scan();
    // The first item is not hard and a later one is: what plays before that one has no anchor
    // of its own (the first item of the oldest log read stands in).
    st.write_log(vec![none("A", "music/a.wav", at(10, 0, 0)), hard("B", "music/b.wav", at(10, 0, 3))]);
    let b0 = block(at(10, 0, 0));
    let mut r = st.renderer();
    for k in b0..b0 + 500 {
        r.prepare(k, 30);
        render(&mut r, k);
    }
    let unanchored: Vec<u64> = r
        .take_events()
        .into_iter()
        .filter_map(|e| match e {
            RenderEvent::NoHardAnchor { block } => Some(block),
            _ => None,
        })
        .collect();
    assert_eq!(unanchored, vec![b0]);

    // With a hard first item: nothing to report.
    st.write_log(vec![hard("A", "music/a.wav", at(10, 0, 0)), none("B", "music/b.wav", at(10, 0, 3))]);
    let mut r = st.renderer();
    for k in b0..b0 + 500 {
        render(&mut r, k);
    }
    assert!(!r.take_events().iter().any(|e| matches!(e, RenderEvent::NoHardAnchor { .. })));

    // With no hard item at all the first item stands in for one: nothing to report, and it
    // starts at its time.
    st.write_log(vec![none("A", "music/a.wav", at(10, 0, 0)), none("B", "music/b.wav", at(10, 0, 3))]);
    let mut r = st.renderer();
    for k in b0..b0 + 500 {
        render(&mut r, k);
    }
    assert!(!r.take_events().iter().any(|e| matches!(e, RenderEvent::NoHardAnchor { .. })));
    assert_eq!(r.sounding(b0 + 1), vec![(DAY, "A".to_string())]);
}

// ---------------------------------------------------------------------------------------------
// What the engines do at a UTC midnight. The dates read for a block are D − 1, D and D + 1 of
// its own UTC date, so at each midnight the oldest date stops being read and a further one
// starts being read (the dates are D − 1 to D + 2: every log that can hold an item of the
// frame's UTC day or the next). The planner treats the midnight like a newly published
// version (the takeover rule in planner.rs): where the dates read from the midnight on play
// what is on air alike, they take over at the midnight with nothing to hear; otherwise the
// stretch on air plays on to its end, or to the first hard item they hold if that is
// earlier. These tests pin what is rendered; the record of what aired
// (aired-station) follows it. `tests/midnight_sweep.rs` checks every time zone.

/// A log of DAY whose last stretch is on air over the midnight (X3 sounds from 23:59:50 to
/// 00:00:10), and a log of two days on, published long before, with a hard item at 00:00:05:
/// that log is read from the midnight on.
fn midnight_with_a_further_dates_hard_item() -> (Station, Date, Date) {
    let st = Station::new();
    for (name, hz) in [("x1", 300.0), ("x2", 400.0), ("x3", 500.0), ("h", 800.0)] {
        st.tone(&format!("music/{name}.wav"), 19_600, hz);
    }
    st.tone("fill/f.wav", 4_600, 600.0);
    st.scan();
    let (day2, day3) = (DAY.next_day().unwrap(), DAY.next_day().unwrap().next_day().unwrap());
    let mut x2 = none("X2", "music/x2.wav", at(23, 59, 30));
    x2.droppable = true;
    st.write_log(vec![hard("X1", "music/x1.wav", at(23, 59, 10)), x2, none("X3", "music/x3.wav", at(23, 59, 50))]);
    st.write_log_for(day3, vec![hard("H", "music/h.wav", on(day2, 0, 0, 5))]);
    (st, day2, day3)
}

/// H is a hard item five seconds after the midnight, in the log of two days on. The engines
/// read, for every frame, every log that can hold an item of that frame's UTC day or the next,
/// so H is known from the stretch's first frame: the stretch is landed on H from the start
/// (X2, droppable, is dropped and fill added), H starts exactly at its time, and nothing is
/// planned again at the midnight. An engine started after the midnight plays the same.
#[test]
fn a_hard_item_just_after_a_utc_midnight_closes_the_stretch_from_its_start() {
    let (st, day2, day3) = midnight_with_a_further_dates_hard_item();
    let midnight = block(on(day2, 0, 0, 0));
    let h = frame(on(day2, 0, 0, 5));
    let mut p = Planner::open(&st.dir, Settings::default()).unwrap();
    let before = p.stretch_at_frame(midnight * FPB - 1).unwrap().unwrap();
    let after = p.stretch_at_frame(midnight * FPB).unwrap().unwrap();
    assert_eq!(*before, *after, "planned again at the midnight");
    assert_eq!(before.to_frame, h, "H does not close the stretch");
    assert!(before.dropped.iter().any(|d| d.item_id == "X2"), "{:?}", before.dropped);
    let next = p.stretch_at_frame(h).unwrap().unwrap();
    assert_eq!((next.from_frame, next.placed[0].item_id.as_str(), next.placed[0].start_frame), (h, "H", h));
    let mut r = st.renderer();
    for k in midnight - 500..midnight + 500 {
        assert!(render(&mut r, k).is_some(), "block {k}");
        let on_air = r.sounding(k);
        assert!(on_air.iter().all(|(d, id)| *d == DAY && id.contains("+fill")), "block {k}: {on_air:?}");
    }
    assert_eq!(r.sounding(h / FPB + 1), vec![(day3, "H".to_string())]);
    // A renderer started after the midnight plays the same.
    let (mut first, mut late) = (st.renderer(), st.renderer());
    for k in midnight - 3..midnight {
        render(&mut first, k);
    }
    for k in midnight..midnight + 700 {
        assert_eq!(render(&mut first, k), render(&mut late, k), "block {k}");
    }
}

/// The same logs, but the further date's log is published while the stretch is on air (in
/// force from 23:59:40) instead of long before. X2 has played by then, so the stretch cannot
/// be planned again as if the log had been there (that would drop X2): it plays on as it is,
/// and H, in force before its time, cuts it there and starts on time, from its beginning.
#[test]
fn at_a_utc_midnight_a_log_published_during_the_stretch_is_cut_by_its_hard_item() {
    let (st, day2, day3) = midnight_with_a_further_dates_hard_item();
    let state = st.dir.join("state");
    let h = load_version(&state, &in_force(&read_published(&state).unwrap(), u64::MAX).into_iter().find(|p| p.date == day3).unwrap()).unwrap();
    fs::remove_file(state.join(aired_log::LOGS_LIST)).unwrap();
    st.write_log(vec![
        hard("X1", "music/x1.wav", at(23, 59, 10)),
        none("X2", "music/x2.wav", at(23, 59, 30)),
        none("X3", "music/x3.wav", at(23, 59, 50)),
    ]);
    publish(&state, &h, block(at(23, 59, 40))).unwrap();
    let midnight = block(on(day2, 0, 0, 0));
    let hard_at = block(on(day2, 0, 0, 5));
    let mut r = st.renderer();
    assert!(r.sounding(block(at(23, 59, 35))).contains(&(DAY, "X2".to_string())), "X2 was dropped though it had played");
    for k in midnight - 500..hard_at {
        assert!(render(&mut r, k).is_some(), "block {k}");
        assert_eq!(r.sounding(k), vec![(DAY, "X3".to_string())], "block {k}");
    }
    for k in hard_at..hard_at + 300 {
        assert!(render(&mut r, k).is_some(), "block {k}");
        assert_eq!(r.sounding(k), vec![(day3, "H".to_string())], "block {k}");
    }
    let mut p = Planner::open(&st.dir, Settings::default()).unwrap();
    let hs = p.stretch_holding(hard_at * FPB).unwrap().unwrap();
    assert_eq!((hs.from_frame, hs.timeline.placed[0].start_frame), (hard_at * FPB, hard_at * FPB), "H is joined part-way");
    // A renderer started after the publish, and one after the midnight, play the same.
    let (mut first, mut late) = (st.renderer(), st.renderer());
    for k in midnight - 3..midnight {
        render(&mut first, k);
    }
    for k in midnight..midnight + 900 {
        assert_eq!(render(&mut first, k), render(&mut late, k), "block {k}");
    }
}

/// An item of the log of 05-31, scheduled at 23:59:50 on 06-01 (a log's items may lie up to
/// the end of the day after its date), 20 s long.
fn midnight_with_an_item_of_the_date_that_drops_out() -> (Station, u64) {
    let st = Station::new();
    st.tone("music/y.wav", 19_600, 440.0);
    st.scan();
    st.write_log_for(DAY.previous_day().unwrap(), vec![hard("Y", "music/y.wav", at(23, 59, 50))]);
    (st, block(on(DAY.next_day().unwrap(), 0, 0, 0)))
}

/// The log of 05-31 is read up to the last block of 06-01 only, but Y, on air over the
/// midnight, plays to its end (19.8 s: its lead and tail silence are not played).
#[test]
fn at_a_utc_midnight_an_item_on_air_plays_to_its_end() {
    let (st, midnight) = midnight_with_an_item_of_the_date_that_drops_out();
    let y = vec![(DAY.previous_day().unwrap(), "Y".to_string())];
    let mut r = st.renderer();
    for k in midnight - 1_000..midnight + 950 {
        r.prepare(k, 30);
        assert!(render(&mut r, k).is_some(), "block {k}");
        assert_eq!(r.sounding(k), y, "block {k}");
    }
    // After its end nothing is read that holds anything: no log.
    assert!(render(&mut r, midnight + 1_100).is_none());
    let events = r.take_events();
    assert!(!events.iter().any(|e| matches!(e, RenderEvent::NoLog { block } if *block < midnight + 950)), "{events:?}");
    // A renderer started after the midnight plays the same.
    let (mut early, mut late) = (st.renderer(), st.renderer());
    for k in midnight - 5..midnight {
        render(&mut early, k);
    }
    for k in midnight..midnight + 1_100 {
        assert_eq!(render(&mut early, k), render(&mut late, k), "block {k}");
    }
}

/// The everyday shape of the finding, compressed into two minutes: the log of 06-01 has its
/// last hard item (H1) late in its day, with untimed items after it; the log of 06-02 has no
/// hard item before the UTC midnight that starts 06-03 (west of UTC that midnight is in the
/// afternoon: a log with no fixed-time item before mid-afternoon). Before the midnight the
/// stretch is anchored on H1; from the midnight on the log of 06-01 is no longer read. The
/// stretch on air must not be planned again from the first item of the log of 06-02.
fn midnight_with_the_anchor_in_a_date_no_longer_read() -> (Station, u64) {
    let st = Station::new();
    for (name, hz) in [("a", 300.0), ("b", 400.0)] {
        st.tone(&format!("music/{name}.wav"), 19_600, hz);
    }
    st.scan();
    let (day2, day3) = (DAY.next_day().unwrap(), DAY.next_day().unwrap().next_day().unwrap());
    st.write_log(vec![hard("H1", "music/a.wav", on(day2, 23, 59, 0)), none("N1", "music/b.wav", on(day2, 23, 59, 20))]);
    // Scheduled times that the chain does not keep to the second (it never does): planned
    // from this log's own first item, everything would sit some seconds elsewhere.
    st.write_log_for(
        day2,
        vec![
            none("M1", "music/a.wav", on(day2, 23, 59, 47)),
            none("M2", "music/b.wav", on(day3, 0, 0, 7)),
            none("M3", "music/a.wav", on(day3, 0, 0, 27)),
        ],
    );
    (st, block(on(day3, 0, 0, 0)))
}

#[test]
fn at_a_utc_midnight_a_stretch_anchored_in_a_date_no_longer_read_stays_as_it_is() {
    let (st, midnight) = midnight_with_the_anchor_in_a_date_no_longer_read();
    let mut p = Planner::open(&st.dir, Settings::default()).unwrap();
    let before = p.stretch_at_frame(midnight * FPB - 1).unwrap().unwrap();
    let after = p.stretch_at_frame(midnight * FPB).unwrap().unwrap();
    assert!(before.hard_anchor);
    assert_eq!(*before, *after, "the stretch on air was planned again at the midnight");
    assert!(before.to_frame > (midnight + 2_000) * FPB, "the test's stretch ends too early: {}", before.to_frame);
    // A planner that never saw the day before answers alike.
    let mut fresh = Planner::open(&st.dir, Settings::default()).unwrap();
    assert_eq!(*fresh.stretch_at_frame(midnight * FPB).unwrap().unwrap(), *before);

    // Block for block: an engine started before the midnight and one started after it.
    let mut early = st.renderer();
    let before_midnight: Vec<_> = (midnight - 500..midnight).map(|k| render(&mut early, k)).collect();
    assert!(before_midnight.iter().all(Option::is_some));
    let mut late = st.renderer();
    for k in midnight..midnight + 500 {
        let (e, l) = (render(&mut early, k), render(&mut late, k));
        assert!(e.is_some(), "block {k}");
        assert_eq!(e, l, "block {k}");
    }
    // And one continuous item across it: no jump inside the file.
    let (a, b) = (early.sounding(midnight - 1), early.sounding(midnight));
    assert_eq!(a, b);
    let events = early.take_events();
    assert!(!events.iter().any(|e| matches!(e, RenderEvent::NoHardAnchor { .. })), "{events:?}");
}

/// A day with no log: the last stretch of the log before is bridged with fill to the first
/// hard item of the next log there is. The fill plays on over the midnight at which its
/// anchor's log stops being read, up to that hard item.
#[test]
fn at_a_utc_midnight_fill_bridging_a_missing_day_plays_on() {
    let st = Station::new();
    st.tone("music/x.wav", 9_600, 300.0);
    st.tone("music/h.wav", 9_600, 800.0);
    st.tone("fill/f1.wav", 4_600, 600.0);
    st.tone("fill/f2.wav", 6_600, 700.0);
    st.scan();
    let (day2, day3) = (DAY.next_day().unwrap(), DAY.next_day().unwrap().next_day().unwrap());
    // The log of 06-01 ends late on 06-02; there is no log of 06-02; the log of 06-03 starts
    // with a hard item half a minute into its day.
    st.write_log(vec![hard("X", "music/x.wav", on(day2, 23, 59, 30))]);
    st.write_log_for(day3, vec![hard("H", "music/h.wav", on(day3, 0, 0, 30))]);
    let midnight = block(on(day3, 0, 0, 0));
    let h = block(on(day3, 0, 0, 30));
    let mut r = st.renderer();
    assert_eq!(r.sounding(midnight - 2_900), vec![(DAY, "X".to_string())]);
    let mut silent = 0;
    for k in midnight - 500..h {
        r.prepare(k, 30);
        assert!(render(&mut r, k).is_some(), "block {k}: not written");
        let on_air = r.sounding(k);
        assert!(on_air.iter().all(|(d, id)| *d == DAY && id.contains("+fill")), "block {k}: {on_air:?}");
        silent += usize::from(on_air.is_empty());
    }
    // (The last fill file may end within the tolerance of H.)
    assert!(silent <= 200, "{silent} blocks with nothing on air");
    assert_eq!(r.sounding(h + 100), vec![(day3, "H".to_string())]);
    let mut late = st.renderer();
    for k in midnight..h + 200 {
        assert_eq!(render(&mut late, k), render(&mut r, k), "block {k}");
    }
}

/// East of UTC (here UTC+1, compressed): the log of 06-02 starts late on 06-01 by UTC with its
/// one hard item, and its untimed items run on past the first hard item of the log of 06-03
/// (00:00:20 UTC on 06-02). That item is the day's cut: it must start exactly at its time,
/// with what was sounding cut by the hard fade, whichever side of the UTC midnight the stretch
/// was first asked for, and for an engine started after the midnight.
#[test]
fn east_of_utc_the_next_days_first_hard_item_cuts_the_day_before() {
    let st = Station::new();
    for (name, hz) in [("a", 300.0), ("b", 400.0), ("h", 800.0)] {
        st.tone(&format!("music/{name}.wav"), 19_600, hz);
    }
    st.scan();
    let (day2, day3) = (DAY.next_day().unwrap(), DAY.next_day().unwrap().next_day().unwrap());
    let mut items = vec![hard("D0", "music/a.wav", at(23, 59, 0))];
    items.extend((1..6).map(|k| none(&format!("D{k}"), if k % 2 == 0 { "music/a.wav" } else { "music/b.wav" }, at(23, 59, 0))));
    st.write_log_for(day2, items);
    st.write_log_for(day3, vec![hard("H", "music/h.wav", on(day2, 0, 0, 20))]);
    let midnight = block(on(day2, 0, 0, 0));
    let h = frame(on(day2, 0, 0, 20));
    // The planner: the same stretch either side of the midnight, closed by H.
    let mut p = Planner::open(&st.dir, Settings::default()).unwrap();
    let before = p.stretch_at_frame(midnight * FPB - 1).unwrap().unwrap();
    let after = p.stretch_at_frame(midnight * FPB).unwrap().unwrap();
    assert_eq!(before.to_frame, h, "the stretch before the midnight is not closed by the next day's hard item");
    assert_eq!(*before, *after);
    let next = p.stretch_at_frame(h).unwrap().unwrap();
    assert_eq!(next.from_frame, h);
    assert_eq!((next.placed[0].item_id.as_str(), next.placed[0].start_frame), ("H", h));
    // What was sounding is cut there with the hard fade.
    let cut = before.placed.iter().find(|x| x.start_frame < h && x.end_frame() >= h).expect("an item sounding at H");
    assert_eq!(cut.end_frame(), h);
    assert_eq!(cut.fade_out.map(|(f0, len)| f0 + u64::from(len)), Some(h));
    // Block for block: an engine that ran through the midnight and one started after it.
    let mut early = st.renderer();
    for k in midnight - 300..midnight {
        assert!(render(&mut early, k).is_some(), "block {k}");
    }
    let mut late = st.renderer();
    for k in midnight..midnight + 2_600 {
        assert_eq!(render(&mut early, k), render(&mut late, k), "block {k}");
    }
    assert_eq!(early.sounding(h / FPB + 1), vec![(day3, "H".to_string())]);
}
