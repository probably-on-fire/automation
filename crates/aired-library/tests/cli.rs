//! The `aired-library` program, run as a separate process.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use aired_library::Index;
use aired_log::{Kind, Timing};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use time::macros::date;

/// Runs the program from inside the station directory, so relative playlist paths resolve there.
fn run(station: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_aired-library"))
        .current_dir(station)
        .arg("--station-dir")
        .arg(station)
        .args(args)
        .output()
        .unwrap()
}

fn ok(out: &Output) -> String {
    assert!(
        out.status.success(),
        "exit {:?}\nstdout: {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn failed(out: &Output) -> String {
    assert!(!out.status.success(), "expected failure; stdout: {}", String::from_utf8_lossy(&out.stdout));
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Station with three songs scanned in, back-dated so a lookup "as of now" finds them.
fn scanned_station() -> (tempfile::TempDir, PathBuf) {
    let (tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 1_000);
    common::write_tone(&dir, "songs/b.wav", 1_500);
    common::write_tone(&dir, "songs/c.wav", 700);
    ok(&run(&dir, &["scan", "--effective-ns", "1000"]));
    (tmp, dir)
}

/// segue_at − cue_in of the newest row, in nanoseconds (rounded down).
fn play_ns(dir: &Path, path: &str) -> i128 {
    let ix = Index::open_ro(dir).unwrap();
    let a = ix.lookup(path, u64::MAX).unwrap().unwrap().analysis.unwrap();
    i128::from(a.segue_at - a.cue_in) * 1_000_000_000 / 48_000
}

fn read_log(dir: &Path, d: time::Date) -> aired_log::Log {
    aired_log::parse(&fs::read_to_string(aired_log::log_path(dir, d)).unwrap()).unwrap()
}

#[test]
fn scan_prints_report_and_exits_zero_with_rejects() {
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 500);
    let bad = dir.join("audio/songs/bad.mp3");
    fs::copy(common::committed("truncated.mp3"), &bad).unwrap();
    common::backdate(&bad, 60);
    let out = ok(&run(&dir, &["scan"]));
    assert!(out.contains("added 2"), "{out}");
    assert!(out.contains("songs/bad.mp3"), "{out}");

    let list = ok(&run(&dir, &["list"]));
    assert_eq!(list.lines().count(), 2, "{list}");
    let rejected = ok(&run(&dir, &["list", "--rejected"]));
    assert_eq!(rejected.lines().count(), 1, "{rejected}");
    assert!(rejected.starts_with("songs/bad.mp3"), "{rejected}");
}

#[test]
fn scan_apply_removals_removes_a_held_mass_removal() {
    let (_tmp, dir) = common::station();
    for i in 0..12 {
        common::write_tone(&dir, &format!("songs/{i:02}.wav"), 200);
    }
    ok(&run(&dir, &["scan", "--effective-ns", "1000"]));
    fs::remove_dir_all(dir.join("audio/songs")).unwrap();
    let held = failed(&run(&dir, &["scan", "--effective-ns", "2000"]));
    assert!(held.contains("error(s)"), "{held}");
    let out = ok(&run(&dir, &["scan", "--effective-ns", "3000", "--apply-removals"]));
    assert!(out.contains("removed 12"), "{out}");
    let list = ok(&run(&dir, &["list"]));
    assert!(list.lines().count() == 12 && list.lines().all(|l| l.contains("removed")), "{list}");
}

#[test]
fn import_m3u_writes_valid_log() {
    let (_tmp, dir) = scanned_station();
    fs::create_dir_all(dir.join("playlists")).unwrap();
    // Line 3 is relative to the playlist, lines 2 and 6 to audio/.
    fs::write(
        dir.join("playlists/day.m3u"),
        "#EXTM3U\r\nsongs/a.wav\r\n..\\audio\\songs\\b.wav\r\n\r\n#EXTINF:1,x\r\nsongs\\c.wav\r\n",
    )
    .unwrap();
    let start = "2026-12-05T10:00:00-05:00";
    ok(&run(&dir, &["import-playlist", "playlists/day.m3u", "--start", start]));

    let log = read_log(&dir, date!(2026 - 12 - 05));
    assert_eq!(log.station, "test-station");
    let audio: Vec<_> = log.items.iter().map(|i| i.audio.clone().unwrap()).collect();
    assert_eq!(audio, ["songs/a.wav", "songs/b.wav", "songs/c.wav"]);
    let t0 = OffsetDateTime::parse(start, &Rfc3339).unwrap();
    assert_eq!(log.items[0].time, t0);
    assert_eq!(log.items[0].timing, Timing::Hard);
    for i in 1..3 {
        assert_eq!(log.items[i].timing, Timing::None);
        assert_eq!(log.items[i].time.offset(), t0.offset());
        let step = (log.items[i].time - log.items[i - 1].time).whole_nanoseconds();
        let want = play_ns(&dir, &audio[i - 1]);
        assert!((step - want).abs() <= 1, "item {i}: step {step} ns, want {want} ns");
    }
    assert!(log.items.iter().all(|i| i.kind == Kind::Song));
}

#[test]
fn import_csv_reads_title_and_kind() {
    let (_tmp, dir) = scanned_station();
    let csv = dir.join("list.csv");
    fs::write(
        &csv,
        "Path,Title,artist,kind,notes\n\
         songs/a.wav, \"Hello, \"\"World\"\"\",Someone,voice_track,x\r\
         songs/b.wav,,,,\n",
    )
    .unwrap();
    ok(&run(&dir, &["import-playlist", csv.to_str().unwrap(), "--start", "2026-12-05T10:00:00Z", "--station", "wxyz-fm"]));
    let log = read_log(&dir, date!(2026 - 12 - 05));
    assert_eq!(log.station, "wxyz-fm");
    assert_eq!(log.items.len(), 2);
    assert_eq!(log.items[0].title.as_deref(), Some("Hello, \"World\""));
    assert_eq!(log.items[0].artist.as_deref(), Some("Someone"));
    assert_eq!(log.items[0].kind, Kind::VoiceTrack);
    assert_eq!(log.items[1].kind, Kind::Song);
    assert_eq!(log.items[1].artist, None);
}

#[test]
fn import_unknown_path_names_the_line() {
    let (_tmp, dir) = scanned_station();
    let m3u = dir.join("p.m3u");
    fs::write(&m3u, "songs/a.wav\n# comment\nsongs/nope.wav\n").unwrap();
    let err = failed(&run(&dir, &["import-playlist", m3u.to_str().unwrap(), "--start", "2026-12-05T10:00:00Z"]));
    assert!(err.contains("line 3"), "{err}");
    assert!(err.contains("songs/nope.wav"), "{err}");
    assert!(!dir.join("logs/2026-12-05.json").exists());

    let csv = dir.join("p.csv");
    fs::write(&csv, "title,path\nA,songs/a.wav\nB,songs/missing.wav\n").unwrap();
    let err = failed(&run(&dir, &["import-playlist", csv.to_str().unwrap(), "--start", "2026-12-05T10:00:00Z"]));
    assert!(err.contains("line 3") && err.contains("songs/missing.wav"), "{err}");
}

#[test]
fn import_spanning_midnight_writes_two_logs() {
    let (_tmp, dir) = scanned_station();
    let m3u = dir.join("p.m3u");
    fs::write(&m3u, "songs/a.wav\nsongs/b.wav\nsongs/c.wav\n").unwrap();
    // a plays about 1.2 s, so b starts after local midnight in -05:00 (05:00 UTC).
    let args = ["import-playlist", m3u.to_str().unwrap(), "--start", "2030-12-05T23:59:59-05:00"];
    ok(&run(&dir, &args));
    let day1 = read_log(&dir, date!(2030 - 12 - 05));
    let day2 = read_log(&dir, date!(2030 - 12 - 06));
    assert_eq!(day1.items.len(), 1);
    assert_eq!(day2.items.len(), 2);
    assert_eq!(day2.items[0].audio.as_deref(), Some("songs/b.wav"));
    assert_ne!(day1.items[0].id, day2.items[0].id);
    // Each day's log starts with a hard item, so it is anchored on its own.
    assert_eq!(day1.items[0].timing, Timing::Hard);
    assert_eq!(day2.items[0].timing, Timing::Hard);
    assert_eq!(day2.items[1].timing, Timing::None);

    // Never overwritten without --replace, and nothing is half-written.
    let before = fs::read(aired_log::log_path(&dir, date!(2030 - 12 - 06))).unwrap();
    fs::remove_file(aired_log::log_path(&dir, date!(2030 - 12 - 05))).unwrap();
    let err = failed(&run(&dir, &args));
    assert!(err.contains("2030-12-06"), "{err}");
    assert!(!aired_log::log_path(&dir, date!(2030 - 12 - 05)).exists());
    let mut replace = args.to_vec();
    replace.push("--replace");
    ok(&run(&dir, &replace));
    assert_eq!(fs::read(aired_log::log_path(&dir, date!(2030 - 12 - 06))).unwrap(), before);
    // Both days were published once: the same logs again publish nothing new.
    let published = aired_log::read_published(&dir.join("state")).unwrap();
    let versions: Vec<_> = published.iter().map(|p| (p.date, p.version)).collect();
    assert_eq!(versions, [(date!(2030 - 12 - 05), 1), (date!(2030 - 12 - 06), 1)]);
}

/// Now block: 10 ms blocks since the Unix epoch.
fn now_block() -> u64 {
    u64::try_from(OffsetDateTime::now_utc().unix_timestamp_nanos() / 10_000_000).unwrap()
}

#[test]
fn import_publishes_and_replace_works_on_air() {
    let (_tmp, dir) = scanned_station();
    let state = dir.join("state");
    let (one, two) = (dir.join("one.m3u"), dir.join("two.m3u"));
    fs::write(&one, "songs/a.wav\n").unwrap();
    fs::write(&two, "songs/b.wav\n").unwrap();
    let today = OffsetDateTime::now_utc().date();
    let start = format!("{today}T12:00:00Z");
    let import = |playlist: &Path, extra: &[&str]| {
        let mut args = vec!["import-playlist", playlist.to_str().unwrap(), "--start", start.as_str()];
        args.extend_from_slice(extra);
        run(&dir, &args)
    };
    let before = now_block();
    let out = ok(&import(&one, &[]));
    let after = now_block();
    assert!(out.contains("published") && out.contains("version 1"), "{out}");
    let published = aired_log::read_published(&state).unwrap();
    assert_eq!(published.len(), 1);
    let v1 = &published[0];
    assert_eq!((v1.date, v1.version), (today, 1));
    // With no playhead to read, in force 8 s past the PC clock: past anything an engine has
    // rendered, even while an output catches up a clock step.
    assert!((before + 800..=after + 800).contains(&v1.from_block), "{} not in {before}+800..={after}+800", v1.from_block);
    assert_eq!(aired_log::load_version(&state, v1).unwrap(), read_log(&dir, today));

    // Today's log is replaced while engines may be playing it: a new version is published.
    failed(&import(&two, &[]));
    ok(&import(&two, &["--replace"]));
    let published = aired_log::read_published(&state).unwrap();
    assert_eq!(published.len(), 2);
    assert_eq!(published[1].version, 2);
    assert_eq!(aired_log::load_version(&state, &published[1]).unwrap().items[0].audio.as_deref(), Some("songs/b.wav"));
    // The same log again publishes nothing.
    let out = ok(&import(&two, &["--replace"]));
    assert!(out.contains("unchanged"), "{out}");
    assert_eq!(aired_log::read_published(&state).unwrap().len(), 2);
    // --force-on-air is gone.
    failed(&import(&two, &["--replace", "--force-on-air"]));
}

fn ns_of(t: &str) -> u64 {
    u64::try_from(OffsetDateTime::parse(t, &Rfc3339).unwrap().unix_timestamp_nanos()).unwrap()
}

#[test]
fn import_looks_files_up_as_the_engines_will() {
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 1_000);
    ok(&run(&dir, &["scan", "--effective-ns", "1000"]));
    let start = "2030-01-01T10:00:00Z";
    let start_ns = ns_of(start);
    // b is scanned in 30 s before the playlist starts: the engines look the log up 60 s before
    // its start, so b would be missing on air.
    common::write_tone(&dir, "songs/b.wav", 1_000);
    ok(&run(&dir, &["scan", "--effective-ns", &(start_ns - 30_000_000_000).to_string()]));
    let m3u = dir.join("p.m3u");
    fs::write(&m3u, "songs/a.wav\nsongs/b.wav\n").unwrap();
    let err = failed(&run(&dir, &["import-playlist", m3u.to_str().unwrap(), "--start", start]));
    assert!(err.contains("line 2: songs/b.wav: in the library only since 2030-01-01T09:59:30Z"), "{err}");
    assert!(err.contains("start the playlist later"), "{err}");
    assert!(!dir.join("logs").exists());
    // Started 61 s after b arrived, it imports.
    ok(&run(&dir, &["import-playlist", m3u.to_str().unwrap(), "--start", "2030-01-01T10:00:31Z"]));
}

#[test]
fn each_days_log_is_looked_up_as_of_its_own_start() {
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 1_000);
    ok(&run(&dir, &["scan", "--effective-ns", "1000"]));
    let play = play_ns(&dir, "songs/a.wav") as u64;
    // a starts 1 s before midnight and plays about 1.3 s, so b opens the next day's log.
    let start = "2030-01-01T23:59:59Z";
    let day2_as_of = ns_of(start) + play - 60_000_000_000;
    let m3u = dir.join("p.m3u");
    fs::write(&m3u, "songs/a.wav\nsongs/b.wav\n").unwrap();

    // b arrives after the first log's look-up instant but before the second's: fine.
    common::write_tone(&dir, "songs/b.wav", 1_000);
    ok(&run(&dir, &["scan", "--effective-ns", &(day2_as_of - 100_000_000).to_string()]));
    ok(&run(&dir, &["import-playlist", m3u.to_str().unwrap(), "--start", start]));
    assert_eq!(read_log(&dir, date!(2030 - 01 - 02)).items[0].audio.as_deref(), Some("songs/b.wav"));

    // c first seen just after the second log's look-up instant: refused, naming that log.
    common::write_tone(&dir, "songs/c.wav", 1_000);
    ok(&run(&dir, &["scan", "--effective-ns", &(day2_as_of + 100_000_000).to_string()]));
    fs::write(&m3u, "songs/a.wav\nsongs/c.wav\n").unwrap();
    let err = failed(&run(&dir, &["import-playlist", m3u.to_str().unwrap(), "--start", start, "--replace"]));
    assert!(err.contains("line 2: songs/c.wav: in the library only since"), "{err}");
    assert!(err.contains("the log for 2030-01-02"), "{err}");
}

/// (channels, rate, bits, samples) of a PCM WAV.
fn wav_info(path: &Path) -> (u16, u32, u16, Vec<i16>) {
    let b = fs::read(path).unwrap();
    assert_eq!(&b[..4], b"RIFF");
    assert_eq!(&b[8..12], b"WAVE");
    let (mut at, mut fmt, mut data) = (12, None, None);
    while at + 8 <= b.len() {
        let len = u32::from_le_bytes(b[at + 4..at + 8].try_into().unwrap()) as usize;
        let body = &b[at + 8..at + 8 + len];
        match &b[at..at + 4] {
            b"fmt " => fmt = Some(body.to_vec()),
            b"data" => data = Some(body.to_vec()),
            _ => {}
        }
        at += 8 + len + (len & 1);
    }
    let fmt = fmt.unwrap();
    assert_eq!(u16::from_le_bytes([fmt[0], fmt[1]]), 1, "PCM");
    let samples = data.unwrap().chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
    (
        u16::from_le_bytes([fmt[2], fmt[3]]),
        u32::from_le_bytes(fmt[4..8].try_into().unwrap()),
        u16::from_le_bytes([fmt[14], fmt[15]]),
        samples,
    )
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<_> =
        fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    v.sort();
    v
}

/// The cart chunk of a WAV file: its Title field and its post timers (usage id, value).
fn cart_of(path: &Path) -> (String, Vec<([u8; 4], u32)>) {
    let bytes = fs::read(path).unwrap();
    let mut pos = 12;
    while &bytes[pos..pos + 4] != b"cart" {
        let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        assert_ne!(&bytes[pos..pos + 4], b"data", "{}: no cart chunk before data", path.display());
        pos += 8 + size + (size & 1);
    }
    let cart = &bytes[pos + 8..pos + 8 + 2048];
    assert_eq!(&cart[..4], b"0101");
    let title = String::from_utf8(cart[4..68].iter().copied().take_while(|&b| b != 0).collect()).unwrap();
    let timers = cart[684..748]
        .chunks_exact(8)
        .filter(|t| t[..4] != [0; 4])
        .map(|t| (t[..4].try_into().unwrap(), u32::from_le_bytes(t[4..].try_into().unwrap())))
        .collect();
    (title, timers)
}

#[test]
fn prepare_fallback_writes_pcm16_48k() {
    let (_tmp, dir) = common::station();
    common::write_tone_as(&dir, "songs/a.wav", 1_000, 44_100, 1);
    common::write_tone(&dir, "ids/z.wav", 400);
    common::write_tone(&dir, "ids/m.wav", 300);
    ok(&run(&dir, &["scan", "--effective-ns", "1000"]));

    ok(&run(&dir, &["prepare-fallback", "--target-lufs", "-20", "songs/a.wav", "ids"]));
    let fb = dir.join("fallback");
    assert_eq!(names(&fb), ["0001.wav", "0002.wav", "0003.wav"]);
    let ix = Index::open_ro(&dir).unwrap();
    for (file, src) in [("0001.wav", "songs/a.wav"), ("0002.wav", "ids/m.wav"), ("0003.wav", "ids/z.wav")] {
        let (ch, rate, bits, samples) = wav_info(&fb.join(file));
        assert_eq!((ch, rate, bits), (2, 48_000, 16), "{file}");
        let a = ix.lookup(src, u64::MAX).unwrap().unwrap().analysis.unwrap();
        assert_eq!(samples.len() as u64, a.frames * 2, "{file}");
        let gain = aired_media::play_gain(a.loudness_lufs, a.peak, -20.0);
        assert!(gain < 1.0, "{file}: the test wants a gain that lowers the level");
        let peak = samples.iter().map(|s| f32::from(s.unsigned_abs())).fold(0.0, f32::max) / 32767.0;
        assert!((peak - a.peak * gain).abs() < 2.0 / 32767.0, "{file}: peak {peak} vs {}", a.peak * gain);
        // Aired's standard file: a cart chunk with the title (the file's name here: the tones
        // carry no tags) and the audio's start and end, in samples at 48 kHz.
        let (title, timers) = cart_of(&fb.join(file));
        let stem = Path::new(src).file_stem().unwrap().to_str().unwrap();
        assert_eq!(title, stem, "{file}");
        let frames = a.frames as u32;
        assert_eq!(timers, [(*b"AUDs", 0), (*b"AUDe", frames), (*b"EOD ", frames)], "{file}");
    }

    // A second run replaces the whole set, leaving no temporary folders behind.
    ok(&run(&dir, &["prepare-fallback", "ids/z.wav"]));
    assert_eq!(names(&fb), ["0001.wav"]);
    let mut top = names(&dir);
    top.retain(|n| n != "library.sqlite-wal" && n != "library.sqlite-shm");
    assert_eq!(top, ["audio", "fallback", "library.lock", "library.sqlite", "store"]);

    let err = failed(&run(&dir, &["prepare-fallback", "nothing-here"]));
    assert!(err.contains("nothing-here"), "{err}");
    assert_eq!(names(&fb), ["0001.wav"], "a failed run leaves the old set alone");
}

#[cfg(unix)]
#[test]
fn watch_stops_cleanly_on_sigterm() {
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 300);
    let mut child = Command::new(env!("CARGO_BIN_EXE_aired-library"))
        .arg("--station-dir")
        .arg(&dir)
        .args(["watch", "--interval-seconds", "1"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while Index::open_ro(&dir).ok().and_then(|ix| ix.lookup("songs/a.wav", u64::MAX).unwrap()).is_none() {
        assert!(Instant::now() < deadline, "watch never scanned");
        std::thread::sleep(Duration::from_millis(50));
    }
    let pid = i32::try_from(child.id()).unwrap();
    // SAFETY: sends SIGTERM to the child this test started.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if Instant::now() > deadline {
            child.kill().unwrap();
            panic!("watch did not stop on SIGTERM");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(status.success(), "{status:?}");
}

#[test]
fn import_refuses_paths_outside_audio() {
    let (_tmp, dir) = scanned_station();
    // Real audio outside audio/, so a lookup by accident would find a file.
    for outside in ["elsewhere/x.wav", "playlists/x.wav"] {
        let p = dir.join(outside);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::copy(dir.join("audio/songs/a.wav"), &p).unwrap();
    }
    let inside_abs = dir.join("audio/songs/a.wav").canonicalize().unwrap();
    let relative = "must be a relative path";
    let entries = [
        (inside_abs.to_str().unwrap().to_string(), relative),
        ("/songs/a.wav".to_string(), relative),
        ("C:/songs/a.wav".to_string(), relative),
        ("c:songs/a.wav".to_string(), relative),
        ("C:\\songs\\a.wav".to_string(), relative),
        ("\\\\server\\share\\a.wav".to_string(), relative),
        ("\\songs\\a.wav".to_string(), relative),
        ("..\\x.wav".to_string(), "is outside audio/"),
        ("songs\\..\\..\\outside.wav".to_string(), "is outside audio/"),
        ("../elsewhere/x.wav".to_string(), "is outside audio/"),
        ("songs/../../library.sqlite".to_string(), "is outside audio/"),
        ("../../outside.wav".to_string(), "is outside audio/"),
        // Exists next to the playlist but not in audio/: taken as audio/x.wav, which is not there.
        ("x.wav".to_string(), "not in the library"),
    ];
    for (entry, why) in &entries {
        fs::write(dir.join("playlists/p.m3u"), format!("# first\n{entry}\n")).unwrap();
        let out = run(&dir, &["import-playlist", "playlists/p.m3u", "--start", "2026-12-05T10:00:00Z"]);
        let err = failed(&out);
        assert!(err.contains(&format!("line 2: {entry}: {why}")), "{entry}: {err}");
        assert!(!dir.join("logs").exists(), "{entry}: a log was written");
    }
    let csv = dir.join("playlists/p.csv");
    fs::write(&csv, "path\nsongs\\a.wav\n..\\elsewhere\\x.wav\n").unwrap();
    let err = failed(&run(&dir, &["import-playlist", "playlists/p.csv", "--start", "2026-12-05T10:00:00Z"]));
    assert!(err.contains("line 3: ..\\elsewhere\\x.wav: is outside audio/"), "{err}");
    assert!(!dir.join("logs").exists());
}

#[test]
fn prepare_fallback_refuses_paths_outside_audio() {
    let (_tmp, dir) = scanned_station();
    let abs = dir.join("audio/songs/a.wav");
    for arg in [abs.to_str().unwrap(), "/songs/a.wav", "C:/songs/a.wav", "C:\\songs\\a.wav", "\\\\server\\share\\a.wav", "..", "..\\x.wav", "../audio/songs/a.wav", "songs/../songs/a.wav", ""] {
        let err = failed(&run(&dir, &["prepare-fallback", "songs/b.wav", arg]));
        assert!(err.contains(&format!("argument {arg:?}")), "{arg}: {err}");
        assert!(!dir.join("fallback").exists() && !dir.join(".fallback-new").exists(), "{arg}");
    }
}

#[test]
fn prepare_fallback_recovers_after_crash_between_renames() {
    let (_tmp, dir) = scanned_station();
    ok(&run(&dir, &["prepare-fallback", "songs/a.wav"]));
    let good = fs::read(dir.join("fallback/0001.wav")).unwrap();
    // The state a crash between "fallback -> .fallback-old" and ".fallback-new -> fallback"
    // leaves behind.
    fs::rename(dir.join("fallback"), dir.join(".fallback-old")).unwrap();
    fs::create_dir(dir.join(".fallback-new")).unwrap();
    fs::write(dir.join(".fallback-new/0001.wav"), b"half").unwrap();

    // Even a run that then fails puts the last good set back first.
    failed(&run(&dir, &["prepare-fallback", "nothing-here"]));
    assert_eq!(fs::read(dir.join("fallback/0001.wav")).unwrap(), good);
    assert!(!dir.join(".fallback-old").exists());

    ok(&run(&dir, &["prepare-fallback", "songs/b.wav", "songs/c.wav"]));
    assert_eq!(names(&dir.join("fallback")), ["0001.wav", "0002.wav"]);
    assert!(!dir.join(".fallback-new").exists() && !dir.join(".fallback-old").exists());
}

#[test]
fn prepare_fallback_failure_keeps_previous_set() {
    let (_tmp, dir) = scanned_station();
    ok(&run(&dir, &["prepare-fallback", "songs/a.wav"]));
    let good = fs::read(dir.join("fallback/0001.wav")).unwrap();
    // songs/c.wav is in the index but gone from disk: the second file fails mid-run.
    fs::remove_file(dir.join("audio/songs/c.wav")).unwrap();
    let err = failed(&run(&dir, &["prepare-fallback", "songs/b.wav", "songs/c.wav"]));
    assert!(err.contains("songs/c.wav"), "{err}");
    assert_eq!(names(&dir.join("fallback")), ["0001.wav"]);
    assert_eq!(fs::read(dir.join("fallback/0001.wav")).unwrap(), good);
    assert!(!dir.join(".fallback-new").exists() && !dir.join(".fallback-old").exists());
}

#[test]
fn backslash_paths_are_read_as_folders() {
    let (_tmp, dir) = scanned_station();
    let csv = dir.join("p.csv");
    fs::write(&csv, "path\nsongs\\a.wav\n.\\songs\\b.wav\n").unwrap();
    ok(&run(&dir, &["import-playlist", "p.csv", "--start", "2026-12-05T10:00:00Z"]));
    let log = read_log(&dir, date!(2026 - 12 - 05));
    let audio: Vec<_> = log.items.iter().map(|i| i.audio.clone().unwrap()).collect();
    assert_eq!(audio, ["songs/a.wav", "songs/b.wav"]);

    ok(&run(&dir, &["prepare-fallback", "songs\\c.wav"]));
    assert_eq!(names(&dir.join("fallback")), ["0001.wav"]);
}

#[test]
fn list_shows_the_store_file_and_sweep_runs() {
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 300);
    ok(&run(&dir, &["scan", "--effective-ns", "1000"]));
    let list = ok(&run(&dir, &["list"]));
    assert!(list.contains("\tstore/"), "{list}");
    assert!(ok(&run(&dir, &["sweep"])).contains("deleted 0 old store file(s)"));
}

/// `watch --runtime-dir --station` writes the pid file a restarted supervisor reads, and a
/// clean stop removes it.
#[cfg(unix)]
#[test]
fn watch_writes_a_pid_file_and_removes_it_on_stop() {
    use std::time::{Duration, Instant};
    let (tmp, dir) = common::station();
    let rt = tmp.path().join("run");
    let mut child = Command::new(env!("CARGO_BIN_EXE_aired-library"))
        .arg("--station-dir")
        .arg(&dir)
        .arg("watch")
        .arg("--runtime-dir")
        .arg(&rt)
        .args(["--station", "test-station"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    let pid_path = aired_proc::pid_file_path(&rt, "test-station", "library");
    let end = Instant::now() + Duration::from_secs(10);
    while aired_proc::read_pid_file(&pid_path).is_none_or(|r| r.pid != pid) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    let named = aired_proc::read_pid_file(&pid_path).is_some_and(|r| r.pid == pid);
    // SAFETY: signals our own running child.
    unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    let status = child.wait().unwrap();
    assert!(named, "no pid file naming {pid} at {}", pid_path.display());
    assert!(status.success(), "{status:?}");
    assert!(!pid_path.exists(), "the pid file outlived a clean stop");
}

#[test]
fn watch_refuses_a_bad_station_id_for_the_pid_file() {
    let (tmp, dir) = common::station();
    let rt = tmp.path().join("run");
    let out = run(&dir, &["watch", "--runtime-dir", rt.to_str().unwrap(), "--station", "../x"]);
    assert!(failed(&out).contains("bad station id"));
}

/// The audio folder can be anywhere (`--audio-dir`, before or after the command): the index
/// names files by their path inside it, and every command that reads audio reads it there.
#[test]
fn audio_dir_elsewhere_is_scanned_with_relative_paths() {
    let (tmp, dir) = common::station();
    fs::remove_dir(dir.join("audio")).unwrap();
    // `write_tone` writes under `<folder>/audio`.
    let share = tmp.path().join("share");
    common::write_tone(&share, "songs/a.wav", 1_000);
    common::write_tone(&share, "ids/z.wav", 400);
    let audio = share.join("audio");
    let audio_arg = audio.to_str().unwrap();
    ok(&run(&dir, &["--audio-dir", audio_arg, "scan", "--effective-ns", "1000"]));
    let list = ok(&run(&dir, &["list", "--audio-dir", audio_arg]));
    assert!(list.contains("ids/z.wav\tv1\tok") && list.contains("songs/a.wav\tv1\tok"), "{list}");
    assert!(!list.contains(audio_arg), "paths are relative to the audio folder: {list}");
    assert!(!dir.join("audio").exists(), "the station's own audio folder was made");
    // A scan without --audio-dir looks at <station>/audio, which is not there: it removes
    // nothing (a missing folder is never a reason to).
    let out = run(&dir, &["scan"]);
    assert!(!String::from_utf8_lossy(&out.stdout).contains("removed 1"));
    // The playlist and fallback commands read the files there too.
    fs::write(dir.join("p.m3u"), "songs/a.wav\nids/z.wav\n").unwrap();
    ok(&run(&dir, &["--audio-dir", audio_arg, "import-playlist", "p.m3u", "--start", "2030-01-01T10:00:00Z"]));
    let log = read_log(&dir, date!(2030 - 01 - 01));
    assert_eq!(log.items.iter().map(|i| i.audio.clone().unwrap()).collect::<Vec<_>>(), ["songs/a.wav", "ids/z.wav"]);
    ok(&run(&dir, &["--audio-dir", audio_arg, "prepare-fallback", "songs/a.wav"]));
    assert_eq!(names(&dir.join("fallback")), ["0001.wav"]);
}

/// `--audio-dir` given to a watch: it converts what is there.
#[test]
fn watch_takes_an_audio_dir() {
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    let (tmp, dir) = common::station();
    let share = tmp.path().join("share");
    common::write_tone(&share, "songs/a.wav", 300);
    let watch = Watch(
        Command::new(env!("CARGO_BIN_EXE_aired-library"))
            .arg("--station-dir")
            .arg(&dir)
            .args(["watch", "--interval-seconds", "1", "--audio-dir"])
            .arg(share.join("audio"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    let found = loop {
        let row = Index::open_ro(&dir).ok().and_then(|ix| ix.lookup("songs/a.wav", u64::MAX).ok().flatten());
        if row.is_some() || Instant::now() > deadline {
            break row;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    drop(watch);
    assert_eq!(found.map(|r| r.status), Some(aired_library::Status::Ok));
}

/// Stops a watch this test started: SIGTERM where there is one (a clean stop), else a kill.
fn stop_child(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let pid = i32::try_from(child.id()).unwrap();
        // SAFETY: signals the child this test started.
        unsafe { libc::kill(pid, libc::SIGTERM) };
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while child.try_wait().unwrap().is_none() && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// [`run`], but a program still running after 20 s is killed and the test fails (a second
/// watch that was not refused would run for ever).
fn run_briefly(station: &Path, args: &[&str]) -> Output {
    use std::time::{Duration, Instant};
    let mut child = Command::new(env!("CARGO_BIN_EXE_aired-library"))
        .current_dir(station)
        .arg("--station-dir")
        .arg(station)
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let end = Instant::now() + Duration::from_secs(20);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > end {
            stop_child(&mut child);
            panic!("{args:?} was still running after 20 s");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().unwrap()
}

/// A watch this test started, stopped when dropped (also when the test fails part-way).
struct Watch(std::process::Child);

impl Drop for Watch {
    fn drop(&mut self) {
        stop_child(&mut self.0);
    }
}

/// Starts a watch on `dir` and waits for its first status (written once it holds the lock).
fn start_watch(dir: &Path, extra: &[&str]) -> Watch {
    start_watch_saying(dir, extra, std::process::Stdio::null())
}

/// [`start_watch`], with what the watch says (stderr) sent to `said`.
fn start_watch_saying(dir: &Path, extra: &[&str], said: std::process::Stdio) -> Watch {
    use std::time::{Duration, Instant};
    let watch = Watch(
        Command::new(env!("CARGO_BIN_EXE_aired-library"))
            .arg("--station-dir")
            .arg(dir)
            .args(["watch", "--interval-seconds", "1"])
            .args(extra)
            .stdout(std::process::Stdio::null())
            .stderr(said)
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    while aired_library::read_status(dir).ok().flatten().is_none_or(|s| s.alive_wall_ms == 0) {
        assert!(Instant::now() < deadline, "the watch never wrote its status");
        std::thread::sleep(Duration::from_millis(20));
    }
    watch
}

/// One library program per station: while a watch works on it, a scan run by hand says so,
/// changes nothing and exits 3. Once the watch has stopped, the scan runs.
#[test]
fn a_scan_beside_a_watch_exits_3() {
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 300);
    let watch = start_watch(&dir, &[]);
    common::write_tone(&dir, "songs/b.wav", 300);
    for args in [&["scan"][..], &["scan", "--apply-removals"]] {
        let out = run_briefly(&dir, args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(3), "{args:?}: {err}");
        assert!(err.contains("another library program is working on this station"), "{err}");
        if cfg!(any(unix, windows)) {
            assert!(err.contains(&format!("process {}", watch.0.id())), "{err}");
        }
    }
    drop(watch);
    let out = ok(&run(&dir, &["scan"]));
    assert!(out.contains("errors 0"), "{out}");
}

/// Waits up to 20 s for the station's library status to meet `cond`.
fn status_when(dir: &Path, what: &str, cond: impl Fn(&aired_library::LibraryStatus) -> bool) -> aired_library::LibraryStatus {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(s) = aired_library::read_status(dir).ok().flatten().filter(|s| cond(s)) {
            return s;
        }
        assert!(Instant::now() < deadline, "the status never showed {what}: {:?}", aired_library::read_status(dir));
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A watch that finds another library program at work on the station (a scan by hand, here
/// the test holding the lock) does not stop, which the supervisor would take for a crash: it
/// waits, says so in its status while keeping its sign of life moving, and takes over once the
/// lock is free.
#[test]
fn a_watch_waits_for_a_scan_by_hand_and_then_takes_over() {
    use std::time::{Duration, Instant};
    let (tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 300);
    let rt = tmp.path().join("run");
    let held = aired_library::lock_station(&dir).unwrap();
    let mut watch = Watch(
        Command::new(env!("CARGO_BIN_EXE_aired-library"))
            .arg("--station-dir")
            .arg(&dir)
            .args(["watch", "--interval-seconds", "1", "--runtime-dir", rt.to_str().unwrap(), "--station", "test-station"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    let first = status_when(&dir, "waiting", |s| s.waiting_for_lock && s.alive_wall_ms != 0);
    if cfg!(any(unix, windows)) {
        assert_eq!(first.lock_holder_pid, Some(std::process::id()));
    }
    // The supervisor can find it: the lock is held by a program that is not a watch.
    let pid_path = aired_proc::pid_file_path(&rt, "test-station", "library");
    assert_eq!(aired_proc::read_pid_file(&pid_path).map(|r| r.pid), Some(watch.0.id()));
    // Still waiting, alive, at least every ALIVE_EVERY_MS.
    let deadline = Instant::now() + Duration::from_millis(aired_library::ALIVE_EVERY_MS + 5_000);
    let later = loop {
        assert!(watch.0.try_wait().unwrap().is_none(), "the waiting watch stopped");
        let s = aired_library::read_status(&dir).unwrap().unwrap();
        if s.alive_wall_ms > first.alive_wall_ms {
            break s;
        }
        assert!(Instant::now() < deadline, "the waiting watch's sign of life did not move");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(later.waiting_for_lock && later.last_pass_wall_ms == 0, "{later:?}");
    // Nothing done meanwhile: no index, or an empty one.
    if let Ok(ix) = Index::open_ro(&dir) {
        assert!(ix.rows(u64::MAX).unwrap().is_empty());
    }
    // The scan by hand finishes: the watch takes over and does its pass.
    drop(held);
    let done = status_when(&dir, "a pass", |s| s.last_pass_wall_ms != 0);
    assert!(!done.waiting_for_lock && done.lock_holder_pid.is_none(), "{done:?}");
    // A watch takes a file in once two passes in a row find it the same.
    let deadline = Instant::now() + Duration::from_secs(20);
    while Index::open_ro(&dir).unwrap().rows(u64::MAX).unwrap().len() != 1 {
        assert!(Instant::now() < deadline, "the watch never took the song in");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(watch.0.try_wait().unwrap().is_none());
    stop_child(&mut watch.0);
}

/// A second watch beside a running one (which the supervisor would never start, but a person
/// could) waits too, and never takes the running watch's place in the pid file.
#[test]
fn a_second_watch_waits_and_leaves_the_pid_file_alone() {
    let (tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 300);
    let rt = tmp.path().join("run");
    let rt_arg = ["--runtime-dir", rt.to_str().unwrap(), "--station", "test-station"];
    let first = start_watch(&dir, &rt_arg);
    let pid_path = aired_proc::pid_file_path(&rt, "test-station", "library");
    assert_eq!(aired_proc::read_pid_file(&pid_path).map(|r| r.pid), Some(first.0.id()));
    let mut second = Watch(
        Command::new(env!("CARGO_BIN_EXE_aired-library"))
            .arg("--station-dir")
            .arg(&dir)
            .args(["watch", "--interval-seconds", "1"])
            .args(rt_arg)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    status_when(&dir, "the second watch waiting", |s| s.waiting_for_lock);
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert!(second.0.try_wait().unwrap().is_none(), "the second watch stopped");
    assert_eq!(aired_proc::read_pid_file(&pid_path).map(|r| r.pid), Some(first.0.id()));
    stop_child(&mut second.0);
    drop(first);
}

/// With the folder of converted audio away (its disk not mounted), a watch converts nothing
/// and says so in its status from its first look, before it has finished a pass.
#[test]
fn missing_store_converts_nothing_and_reports() {
    let (_tmp, dir) = common::station();
    for i in 0..12 {
        common::write_tone(&dir, &format!("songs/s{i:02}.wav"), 200);
    }
    ok(&run(&dir, &["scan", "--effective-ns", "1000"]));
    fs::rename(dir.join("store"), dir.join("store-elsewhere")).unwrap();
    common::write_tone(&dir, "songs/new.wav", 200);
    let watch = start_watch(&dir, &[]);
    let first = aired_library::read_status(&dir).unwrap().unwrap();
    assert!(first.store_is_away, "{first:?}");
    // Two passes later (a new file waits one pass): still away, one file waiting, nothing made.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let status = loop {
        let s = aired_library::read_status(&dir).unwrap().unwrap();
        if s.store_away > 0 || std::time::Instant::now() > deadline {
            break s;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    drop(watch);
    assert!(status.store_is_away && status.store_away == 1, "{status:?}");
    assert!(status.last_pass_wall_ms > 0 && status.alive_wall_ms >= status.last_pass_wall_ms, "{status:?}");
    assert!(!dir.join("store").exists(), "a store folder was made");
    let ix = Index::open_ro(&dir).unwrap();
    assert_eq!(ix.lookup("songs/new.wav", u64::MAX).unwrap(), None);
}

/// Every item's time comes from --start alone: the same playlist imported at another moment
/// gives the same log, and a start far from now is kept to the nanosecond.
#[test]
fn import_playlist_start_is_the_time_given() {
    let (_tmp, dir) = scanned_station();
    fs::write(dir.join("p.m3u"), "songs/a.wav\nsongs/b.wav\n").unwrap();
    let start = "2031-03-04T05:06:07.123456789+02:00";
    ok(&run(&dir, &["import-playlist", "p.m3u", "--start", start]));
    let day = date!(2031 - 03 - 04);
    let first = read_log(&dir, day);
    let t0 = OffsetDateTime::parse(start, &Rfc3339).unwrap();
    assert_eq!(first.items[0].time, t0);
    let a_ns = play_ns(&dir, "songs/a.wav");
    assert_eq!(first.items[1].time, t0 + time::Duration::nanoseconds(i64::try_from(a_ns).unwrap()));
    std::thread::sleep(std::time::Duration::from_millis(1100));
    ok(&run(&dir, &["import-playlist", "p.m3u", "--start", start, "--replace"]));
    assert_eq!(read_log(&dir, day), first);
}

/// Something of a running station that keeps saying it is alive (a sound output's control
/// file, or an engine's status record) from a thread of its own, every 100 ms, until dropped:
/// however slow the PC, what it publishes is never taken for stale.
struct Beating {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Beating {
    fn start(beat: impl Fn() + Send + 'static) -> Beating {
        use std::sync::atomic::Ordering;
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let flag = stop.clone();
        let thread = std::thread::spawn(move || {
            beat();
            tx.send(()).unwrap();
            while !flag.load(Ordering::SeqCst) {
                std::thread::sleep(std::time::Duration::from_millis(100));
                beat();
            }
        });
        rx.recv().unwrap();
        Beating { stop, thread: Some(thread) }
    }

    /// A sound output `name` of test-station playing at `playhead`.
    fn output(rt: &Path, name: &str, playhead: u64) -> Beating {
        let path = aired_ring::ctl_path(rt, "test-station", name).unwrap();
        let ctl = aired_ring::ControlBlock::open(&path).unwrap();
        ctl.set_pid(std::process::id());
        ctl.publish(playhead, 0);
        drop(ctl);
        Beating::start(move || aired_ring::ControlBlock::open(&path).unwrap().heartbeat())
    }

    /// Engine `role` of the station in `dir`, with blocks up to `next` rendered.
    fn engine(dir: &Path, role: &'static str, next: u64) -> Beating {
        Beating::engine_on_a_clock(dir, role, next, 0)
    }

    /// The same on a station computer whose clock is `ahead_ms` ahead of this one's (behind
    /// when negative): the engine's signs of life are written by that clock.
    fn engine_on_a_clock(dir: &Path, role: &'static str, next: u64, ahead_ms: i64) -> Beating {
        let state = dir.join("state");
        fs::create_dir_all(&state).unwrap();
        Beating::start(move || {
            let w = aired_ring::engine_status::StatusWriter::open(&state, role).unwrap();
            let heartbeat_ms = u64::try_from(OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000).unwrap();
            let heartbeat_ms = heartbeat_ms.checked_add_signed(ahead_ms).unwrap();
            w.write(&aired_ring::engine_status::EngineStatus {
                run_id: 1,
                pid: std::process::id(),
                next_unrendered: next,
                heartbeat_ms,
                stopped: false,
            });
        })
    }
}

impl Drop for Beating {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn import_today(dir: &Path, extra: &[&str]) -> (String, u64) {
    fs::write(dir.join("p.m3u"), "songs/a.wav\n").unwrap();
    let today = OffsetDateTime::now_utc().date();
    let start = format!("{today}T12:00:00Z");
    let mut args = vec!["import-playlist", "p.m3u", "--start", start.as_str(), "--replace"];
    args.extend_from_slice(extra);
    let out = ok(&run(dir, &args));
    let published = aired_log::read_published(&dir.join("state")).unwrap();
    (out, published.last().unwrap().from_block)
}

/// While the station is on air, an imported log comes into force 250 blocks (2.5 s) past what
/// the sound outputs are playing (their playhead), not from the PC clock: here the playhead
/// is far ahead of the PC clock, as it can be (by seconds) while a clock step is caught up.
#[test]
fn import_takes_over_past_the_station_playhead() {
    let (tmp, dir) = scanned_station();
    let rt = tmp.path().join("run");
    let ahead = now_block() + 3_000;
    let _main = Beating::output(&rt, "main", ahead);
    // A second output that is not playing (no heartbeat), left where it stopped a while ago,
    // is not counted.
    let dead = aired_ring::ControlBlock::open(&aired_ring::ctl_path(&rt, "test-station", "spare").unwrap()).unwrap();
    dead.publish(ahead - 50_000, 0);
    let (out, from) = import_today(&dir, &["--runtime-dir", rt.to_str().unwrap()]);
    assert_eq!(from, ahead + aired_ring::MAX_LOOKAHEAD_BLOCKS + 200);
    assert!(out.contains("2.5 s after what the station is playing now"), "{out}");
    assert_plain(&out);
}

/// Without --runtime-dir, the runtime folder the station's watch was started with (recorded
/// in the station folder) is where the sound outputs are looked for.
#[test]
fn import_finds_the_station_runtime_folder_by_itself() {
    let (tmp, dir) = scanned_station();
    let rt = tmp.path().join("run");
    let ahead = now_block() + 3_000;
    let _main = Beating::output(&rt, "main", ahead);
    // What a watch started by the supervisor records.
    let watch = start_watch(&dir, &["--runtime-dir", rt.to_str().unwrap(), "--station", "test-station"]);
    drop(watch);
    assert_eq!(aired_library::read_runtime_dir(&dir).as_deref(), Some(rt.as_path()));
    let (out, from) = import_today(&dir, &[]);
    assert_eq!(from, ahead + 250);
    assert!(out.contains("2.5 s after what the station is playing now"), "{out}");
    assert_plain(&out);
}

/// An engine running with no sound output found (its runtime folder unknown, or the outputs
/// not playing yet): in force 250 blocks past what the engines have already made ready, never
/// from the PC clock.
#[test]
fn import_with_an_engine_running_goes_past_what_it_made_ready() {
    let (_tmp, dir) = scanned_station();
    let next = now_block() + 3_000;
    let _a = Beating::engine(&dir, "a", next);
    let _b = Beating::engine(&dir, "b", next - 100);
    let (out, from) = import_today(&dir, &[]);
    assert_eq!(from, next + 250);
    assert!(out.contains("2.5 s after what the station's engines have made ready"), "{out}");
    assert_plain(&out);
}

/// One import of a playlist naming `song` for today (a different song each time publishes a
/// new version): what it printed, what it warned of, the block it published from, and the
/// blocks of this computer's clock just before and after.
fn import_song_today(dir: &Path, song: &str) -> (String, String, u64, u64, u64) {
    fs::write(dir.join("p.m3u"), format!("{song}\n")).unwrap();
    let today = OffsetDateTime::now_utc().date();
    let start = format!("{today}T12:00:00Z");
    let before = now_block();
    let out = run(dir, &["import-playlist", "p.m3u", "--start", &start, "--replace"]);
    let after = now_block();
    let text = ok(&out);
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    let from = aired_log::read_published(&dir.join("state")).unwrap().last().unwrap().from_block;
    assert_plain(&format!("{text}{err}"));
    (text, err, from, before, after)
}

/// How far the station's time, as told by a test engine's signs of life, may be from this
/// PC's clock on a slow PC (blocks): the sign of life is up to 100 ms old when read, and its
/// age is counted at the most it can be.
const BEAT_SLACK: u64 = 200;

/// Re-review C-1 and round 3, I-R3-1. An engine that has just started (or opened its ring
/// again) says it has made ready up to 0; an engine whose sound output went away an hour ago
/// still says the block where that output stopped. Both are alive, and neither says where
/// the station is now: the log takes over 8 s from now by the station computer's clock (as
/// the engines' signs of life tell it), not from 1970 and not from an hour ago. And nobody
/// is told that a clock is wrong: none is.
#[test]
fn import_with_idle_engines_goes_by_the_station_clock() {
    let (_tmp, dir) = scanned_station();
    let an_hour_ago = now_block() - 360_000;
    for (a, b, song) in [(0, 0, "songs/a.wav"), (0, an_hour_ago, "songs/b.wav"), (an_hour_ago, an_hour_ago - 7, "songs/c.wav")] {
        let _a = Beating::engine(&dir, "a", a);
        let _b = Beating::engine(&dir, "b", b);
        let (text, err, from, before, after) = import_song_today(&dir, song);
        assert!((before + 800 - BEAT_SLACK..=after + 800 + BEAT_SLACK).contains(&from), "{a} {b}: {from} not near {before}+800..={after}+800");
        assert!(text.contains("8 s from now by the station computer's clock (no sound output was found playing)"), "{text}");
        assert!(err.is_empty(), "{err}");
    }
}

/// Re-review round 2, I-R2-1, as it really happens: the import runs on a computer whose
/// clock is an hour behind, or an hour ahead of, the station computer's (here the engines
/// write their signs of life by a clock an hour off this PC's). The station computer's clock
/// decides when the log takes over, and the warning says which way the clocks differ.
#[test]
fn import_from_a_computer_whose_clock_is_an_hour_out() {
    let (_tmp, dir) = scanned_station();
    const HOUR_MS: i64 = 3_600_000;
    for (ahead_ms, way, song) in [(HOUR_MS, "behind", "songs/a.wav"), (-HOUR_MS, "ahead of", "songs/b.wav")] {
        // The station plays on its own clock: its engines have made ready just past it.
        let station_now = now_block().checked_add_signed(ahead_ms / 10).unwrap();
        let _a = Beating::engine_on_a_clock(&dir, "a", station_now + 50, ahead_ms);
        let _b = Beating::engine_on_a_clock(&dir, "b", 0, ahead_ms);
        let (text, err, from, before, after) = import_song_today(&dir, song);
        let (before, after) = (before.checked_add_signed(ahead_ms / 10).unwrap(), after.checked_add_signed(ahead_ms / 10).unwrap());
        assert!((before + 800 - BEAT_SLACK..=after + 800 + BEAT_SLACK).contains(&from), "{from} not near {before}+800..={after}+800");
        assert!(text.contains("8 s from now by the station computer's clock"), "{text}");
        assert!(err.contains("warning: this computer's clock is") && err.contains(&format!("{way} the station computer's clock")), "{err}");
        assert!(err.contains("Check both clocks"), "{err}");
        assert_eq!(err.lines().count(), 1, "{err}");
    }
}

/// Round-4 review, I-R4-1: a record left by a program that has stopped (here engine B's, and
/// a sound output's that never beat) beside a live engine. The import watches its 2 s for the
/// leftovers; the live engine still counts at the end, and decides.
#[test]
fn import_with_a_leftover_record_beside_a_live_engine() {
    let (tmp, dir) = scanned_station();
    let rt = tmp.path().join("run");
    let next = now_block() + 3_000;
    drop(Beating::engine(&dir, "b", next + 90_000_000));
    let dead = aired_ring::ControlBlock::open(&aired_ring::ctl_path(&rt, "test-station", "old").unwrap()).unwrap();
    dead.publish(next - 90_000_000, 0);
    let _a = Beating::engine(&dir, "a", next);
    let (out, from) = import_today(&dir, &["--runtime-dir", rt.to_str().unwrap()]);
    assert_eq!(from, next + 250);
    assert!(out.contains("2.5 s after what the station's engines have made ready"), "{out}");
}

/// A record left by a program that has stopped is not taken for a running one, however
/// new the time written in it looks: here an engine's record whose sign of life was written
/// just now and never again, saying a position far ahead. The import waits to see it move,
/// does not, and goes by this computer's clock.
#[test]
fn import_leaves_out_a_record_that_does_not_move() {
    let (_tmp, dir) = scanned_station();
    drop(Beating::engine(&dir, "a", now_block() + 500_000));
    let (text, err, from, before, after) = import_song_today(&dir, "songs/a.wav");
    assert!((before + 800..=after + 800).contains(&from), "{from} not in {before}+800..={after}+800");
    assert!(text.contains("nothing of this station was found running"), "{text}");
    // Not silently: the record was written a moment ago, so Aired says it could not tell
    // whether the station is running and which clock it went by; and that it did not wait
    // for a position more than an hour ahead.
    assert!(err.contains("could not tell whether this station is running") && err.contains("went by this computer's clock"), "{err}");
    assert!(err.contains("more than an hour ahead") && err.contains("did not wait"), "{err}");
    assert_eq!(err.lines().count(), 2, "{err}");
}

/// Round-4 review, m-R4-1: a program that has stopped left a record saying it had played, or
/// made ready, sound ahead of now by five minutes (the clock was set back before it
/// stopped). Nothing already played is changed: the log takes over after that, and says why.
#[test]
fn import_goes_past_what_a_stopped_program_had_played_ahead() {
    let (_tmp, dir) = scanned_station();
    let ahead = now_block() + 30_000;
    drop(Beating::engine(&dir, "a", ahead));
    let (text, err, from, _, _) = import_song_today(&dir, "songs/a.wav");
    assert_eq!(from, ahead + 250);
    assert!(text.contains("2.5 s after the last sound"), "{text}");
    assert!(err.contains("a program of this station that has stopped") && err.contains("takes over after that"), "{err}");
}

/// For tests only (the soak uses it): while the file named by
/// `--test-pretend-disk-full-file` exists, a watch behaves as on a disk with too little free
/// space: "disk full" in its status (what the supervisor's alarm reads), the file rejected
/// as "disk full", nothing converted. Once the file is gone, the file is converted. The
/// option is not in the help people read.
#[test]
fn watch_pretends_the_disk_is_full_while_the_test_file_exists() {
    use std::time::{Duration, Instant};
    let (tmp, dir) = common::station();
    let pretend = tmp.path().join("pretend-disk-full");
    fs::write(&pretend, b"").unwrap();
    common::write_tone(&dir, "songs/a.wav", 300);
    let said_path = tmp.path().join("watch-said.txt");
    let said = fs::File::create(&said_path).unwrap();
    let watch = start_watch_saying(&dir, &["--test-pretend-disk-full-file", pretend.to_str().unwrap()], said.into());
    let newest = || Index::open_ro(&dir).ok().and_then(|ix| ix.lookup("songs/a.wav", u64::MAX).ok().flatten());
    let st = status_when(&dir, "a full disk", |s| s.disk_full == 1);
    assert!(st.last_pass_wall_ms > 0, "{st:?}");
    // Never quietly: the status says it is pretend, in words to show as they are.
    assert_eq!(st.test_mode.map(|t| t.words()), Some("TEST MODE: pretending the disk is full"), "{st:?}");
    assert!(fs::read_to_string(aired_library::status_path(&dir)).unwrap().contains("TEST MODE: pretending the disk is full"));
    let row = newest().unwrap();
    assert_eq!((row.status, row.store_file), (aired_library::Status::Rejected(aired_library::DISK_FULL.into()), None));
    // It stays so, pass after pass, and nothing is converted.
    std::thread::sleep(Duration::from_millis(2_500));
    assert_eq!(aired_library::read_status(&dir).unwrap().unwrap().disk_full, 1);
    assert_eq!(newest().unwrap().version, 1);
    let converted = |d: &Path| fs::read_dir(d).map_or(0, |entries| entries.flatten().filter(|e| e.path().is_dir()).count());
    assert_eq!(converted(&dir.join("store")), 0, "a folder of converted audio was made");
    // Room again.
    fs::remove_file(&pretend).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while newest().is_none_or(|r| r.status != aired_library::Status::Ok) {
        assert!(Instant::now() < deadline, "never converted: {:?}", newest());
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(dir.join("store").join(newest().unwrap().store_file.unwrap()).is_file());
    let st = status_when(&dir, "room again", |s| s.disk_full == 0 && s.test_mode.is_none());
    assert!(st.last_pass_wall_ms > 0);
    drop(watch);
    // Said at the start, and on every pass while it lasted (at least the two passes above).
    let said = fs::read_to_string(&said_path).unwrap();
    assert!(said.contains("TEST MODE: this watch was started with --test-pretend-disk-full-file"), "{said}");
    assert!(said.matches("TEST MODE: pretending the disk is full").count() >= 2, "{said}");
    // A watch started the ordinary way never says it.
    let plain = start_watch(&dir, &[]);
    assert_eq!(aired_library::read_status(&dir).unwrap().unwrap().test_mode, None);
    drop(plain);
    let help = ok(&run(&dir, &["watch", "--help"]));
    assert!(help.contains("--interval-seconds") && !help.contains("pretend"), "{help}");
}

/// Words a person never reads from Aired: its own inner names.
fn assert_plain(text: &str) {
    for word in ["block", "blocks", "playhead", "ring", "segment", "segments", "lease"] {
        assert!(!text.split(|c: char| !c.is_alphanumeric()).any(|w| w.eq_ignore_ascii_case(word)), "{word:?} in {text}");
    }
}

/// Review, Important 4: nothing of the station running and no runtime folder to look in:
/// 8 s past this computer's clock, and it says so.
#[test]
fn import_with_no_engine_running_goes_by_the_clock() {
    let (_tmp, dir) = scanned_station();
    let before = now_block();
    let (out, from) = import_today(&dir, &[]);
    let after = now_block();
    assert!((before + 800..=after + 800).contains(&from), "{from} not in {before}+800..={after}+800");
    assert!(out.contains("8 s from now by this computer's clock, as nothing of this station was found running"), "{out}");
    assert_plain(&out);
}
