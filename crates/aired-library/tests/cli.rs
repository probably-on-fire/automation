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
    use std::time::{Duration, Instant};
    let watch = Watch(
        Command::new(env!("CARGO_BIN_EXE_aired-library"))
            .arg("--station-dir")
            .arg(dir)
            .args(["watch", "--interval-seconds", "1"])
            .args(extra)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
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

/// One library program per station: while a watch works on it, a scan (or a second watch)
/// says so, changes nothing and exits 3. Once the watch has stopped, the scan runs.
#[test]
fn second_library_program_exits_3() {
    let (_tmp, dir) = common::station();
    common::write_tone(&dir, "songs/a.wav", 300);
    let watch = start_watch(&dir, &[]);
    common::write_tone(&dir, "songs/b.wav", 300);
    for args in [&["scan"][..], &["watch"], &["scan", "--apply-removals"]] {
        let out = run_briefly(&dir, args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(3), "{args:?}: {err}");
        assert!(err.contains("another library program is working on this station"), "{err}");
        if cfg!(unix) {
            assert!(err.contains(&format!("process {}", watch.0.id())), "{err}");
        }
    }
    drop(watch);
    let out = ok(&run(&dir, &["scan"]));
    assert!(out.contains("errors 0"), "{out}");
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

/// Given the station's runtime folder while it is on air, the log takes over just past what
/// the sound outputs are playing (their playhead), not from the PC clock: here the playhead
/// is far ahead of the PC clock, as it can be (by seconds) while a clock step is caught up.
#[test]
fn import_takes_over_past_the_station_playhead() {
    let (tmp, dir) = scanned_station();
    fs::write(dir.join("p.m3u"), "songs/a.wav\n").unwrap();
    let rt = tmp.path().join("run");
    let ahead = now_block() + 3_000;
    let ctl = aired_ring::ControlBlock::open(&aired_ring::ctl_path(&rt, "test-station", "main").unwrap()).unwrap();
    ctl.set_pid(std::process::id());
    ctl.heartbeat();
    ctl.publish(ahead, 0);
    // A second output that is not playing (no heartbeat) is not counted.
    let dead = aired_ring::ControlBlock::open(&aired_ring::ctl_path(&rt, "test-station", "spare").unwrap()).unwrap();
    dead.publish(ahead + 50_000, 0);
    let today = OffsetDateTime::now_utc().date();
    let start = format!("{today}T12:00:00Z");
    ok(&run(&dir, &["import-playlist", "p.m3u", "--start", &start, "--runtime-dir", rt.to_str().unwrap()]));
    let published = aired_log::read_published(&dir.join("state")).unwrap();
    assert_eq!(published[0].from_block, ahead + aired_ring::MAX_LOOKAHEAD_BLOCKS + 200);
}
