//! Where the output took each block from, and the reading of that record back out of the
//! output's events file (feature `events`).

#[cfg(feature = "events")]
use serde_json::Value;


/// Where the output took a block from. The discriminant is the byte stored in tap records.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Source {
    EngineA = 1,
    EngineB = 2,
    Fallback = 3,
    Silence = 4,
}

impl Source {
    /// The source whose byte is `b` (the byte in tap records and in the control block's
    /// source field): 1 engine A, 2 engine B, 3 fallback, 4 silence. None for any other byte
    /// (0 is what a control block holds before its first block).
    pub fn from_u8(b: u8) -> Option<Source> {
        match b {
            1 => Some(Source::EngineA),
            2 => Some(Source::EngineB),
            3 => Some(Source::Fallback),
            4 => Some(Source::Silence),
            _ => None,
        }
    }

    /// The name in `source` events: `a`, `b`, `fallback` or `silence`.
    pub fn name(self) -> &'static str {
        match self {
            Source::EngineA => "a",
            Source::EngineB => "b",
            Source::Fallback => "fallback",
            Source::Silence => "silence",
        }
    }

    /// The source a `source` event names (the inverse of [`Source::name`]).
    pub fn from_name(name: &str) -> Option<Source> {
        [Source::EngineA, Source::EngineB, Source::Fallback, Source::Silence].into_iter().find(|s| s.name() == name)
    }
}

/// A run of consecutive blocks played from one source, as read back from the events file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceRun {
    pub from_block: u64,
    /// The block after the run's last one (exclusive).
    pub to_block: u64,
    pub source: Source,
}

/// Reads the source record out of the output's events-file lines (both files of a rotation,
/// the older `.1` first, can be chained) and returns its runs, in file order, each with an
/// explicit end, following the reading rule in the aired-output program's docs (`main.rs`).
/// What is not known (a `source_unknown` hole) is simply absent. Lines that are not JSON (a
/// torn last line), other events and unknown source names are skipped. A `source_at` line
/// with `since` (written by an output for the one killed before it) counts only for the run
/// that began at that block ([`checkpoint_is_of`]).
///
/// File order is play order. After a backward clock jump, or a restart with the clock stepped
/// back, later runs can cover block numbers an earlier run already covered: both were played,
/// one after the other. Do not sort, merge or deduplicate runs by block number.
#[cfg(feature = "events")]
pub fn source_runs(lines: impl Iterator<Item = String>) -> Vec<SourceRun> {
    /// The open run: its first block, source, and the last block known to have played in it.
    struct Open {
        from: u64,
        source: Source,
        last: u64,
    }
    let close = |runs: &mut Vec<SourceRun>, o: Open, end: u64| {
        // A run holds at least its first block.
        runs.push(SourceRun { from_block: o.from, to_block: end.max(o.from.saturating_add(1)), source: o.source });
    };
    let mut runs = Vec::new();
    let mut open: Option<Open> = None;
    for line in lines {
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        let block = v["block"].as_u64();
        let source = v["source"].as_str().and_then(Source::from_name);
        match v["kind"].as_str() {
            Some("source") => {
                let (Some(block), Some(source)) = (block, source) else { continue };
                if let Some(o) = open.take() {
                    let end = if v["start"].as_bool() == Some(true) {
                        o.last.saturating_add(1)
                    } else if let Some(k) = v["after"].as_u64() {
                        k.saturating_add(1)
                    } else {
                        block
                    };
                    close(&mut runs, o, end);
                }
                open = Some(Open { from: block, source, last: block });
            }
            Some("source_at") => {
                if let (Some(o), Some(block)) = (open.as_mut(), block) {
                    if source == Some(o.source) && checkpoint_is_of(&v, o.from) {
                        o.last = o.last.max(block);
                    }
                }
            }
            Some("source_unknown") => {
                if let Some(o) = open.take() {
                    let end = o.last.saturating_add(1);
                    close(&mut runs, o, end);
                }
            }
            _ => {}
        }
    }
    if let Some(o) = open.take() {
        let end = o.last.saturating_add(1);
        close(&mut runs, o, end);
    }
    runs
}

/// Whether the `source_at` line `v` is a checkpoint of the run whose `source` line names
/// block `run_from`. A checkpoint with no `since` (the playing output's own) belongs to the
/// run it follows in the file. One with `since: R` was written by the next output from what
/// the killed one left in its control file ("every block from R to here came from this
/// source"): it belongs to the run only if that run began at R. If the killed output had
/// changed source after its last written line, R is the block of a change that is not in the
/// file, no run begins there, and the line counts for nothing: what it could not say for
/// certain is left out, never guessed.
#[cfg(feature = "events")]
pub fn checkpoint_is_of(v: &Value, run_from: u64) -> bool {
    match v.get("since") {
        None => true,
        Some(since) => since.as_u64() == Some(run_from),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A recovered checkpoint (with `since`) extends the run that began at that block, and no
    /// other: not a run of the same source that began elsewhere (the killed output changed
    /// source after its last written line), nor one of another source.
    #[cfg(feature = "events")]
    #[test]
    fn a_recovered_checkpoint_counts_only_for_the_run_it_names() {
        let run = |lines: &[&str]| source_runs(lines.iter().map(|l| (*l).to_owned()));
        let a = |from, to| SourceRun { from_block: from, to_block: to, source: Source::EngineA };
        let start = r#"{"kind":"source","block":100,"source":"a","start":true}"#;
        let own = r#"{"kind":"source_at","block":300,"source":"a"}"#;
        let next = r#"{"kind":"source","block":9000,"source":"b","start":true}"#;
        let b = SourceRun { from_block: 9_000, to_block: 9_001, source: Source::EngineB };
        // The run began at 100 and the killed output says "a since 100, up to 780": counted.
        let rec = r#"{"kind":"source_at","block":780,"source":"a","since":100,"recovered":true}"#;
        assert_eq!(run(&[start, own, rec, next]), [a(100, 781), b]);
        // "a since 500": a there-and-back the file does not hold. Not counted.
        let rec = r#"{"kind":"source_at","block":780,"source":"a","since":500,"recovered":true}"#;
        assert_eq!(run(&[start, own, rec, next]), [a(100, 301), b]);
        // Another source's: not counted.
        let rec = r#"{"kind":"source_at","block":780,"source":"b","since":100,"recovered":true}"#;
        assert_eq!(run(&[start, own, rec, next]), [a(100, 301), b]);
        // After a clean stop (the stream's own last checkpoint is later): changes nothing.
        let rec = r#"{"kind":"source_at","block":289,"source":"a","since":100,"recovered":true}"#;
        assert_eq!(run(&[start, own, rec, next]), [a(100, 301), b]);
        // With no run open (a new file): nothing.
        let rec = r#"{"kind":"source_at","block":780,"source":"a","since":100,"recovered":true}"#;
        assert_eq!(run(&[rec, next]), [b]);
    }

    #[test]
    fn source_bytes_and_names_are_stable() {
        for (s, b, n) in [
            (Source::EngineA, 1u8, "a"),
            (Source::EngineB, 2, "b"),
            (Source::Fallback, 3, "fallback"),
            (Source::Silence, 4, "silence"),
        ] {
            assert_eq!(s as u8, b);
            assert_eq!(Source::from_u8(b), Some(s));
            assert_eq!(s.name(), n);
        }
        assert_eq!(Source::from_u8(0), None);
        assert_eq!(Source::from_u8(5), None);
    }
}

#[cfg(all(test, feature = "events"))]
mod event_tests {
    use super::*;

    /// One events-file line.
    fn ev(kind: &str, members: &str) -> String {
        format!("{{\"wall_ns\":1,\"kind\":\"{kind}\"{members}}}")
    }

    fn src_ev(block: u64, source: &str, extra: &str) -> String {
        ev("source", &format!(",\"block\":{block},\"source\":\"{source}\"{extra}"))
    }

    fn at_ev(block: u64, source: &str) -> String {
        ev("source_at", &format!(",\"block\":{block},\"source\":\"{source}\""))
    }

    fn run(from_block: u64, to_block: u64, source: Source) -> SourceRun {
        SourceRun { from_block, to_block, source }
    }

    fn runs_of(lines: &[String]) -> Vec<SourceRun> {
        source_runs(lines.iter().cloned())
    }

    #[test]
    fn source_runs_parse_plain_changes() {
        use Source::*;
        let lines = [
            ev("opened", ",\"detail\":\"x\""),
            src_ev(100, "a", ",\"start\":true"),
            at_ev(140, "a"),
            src_ev(150, "fallback", ""),
            src_ev(170, "b", ""),
            src_ev(171, "silence", ""),
            at_ev(300, "silence"),
        ];
        // The last run ends after the last block named (a checkpoint here).
        assert_eq!(runs_of(&lines), [run(100, 150, EngineA), run(150, 170, Fallback), run(170, 171, EngineB), run(171, 301, Silence)]);
    }

    #[test]
    fn source_runs_parse_jumps() {
        use Source::*;
        // Forward: A played 100..=120, then 700 onwards.
        let lines = [src_ev(100, "a", ",\"start\":true"), src_ev(700, "a", ",\"after\":120"), at_ev(750, "a")];
        assert_eq!(runs_of(&lines), [run(100, 121, EngineA), run(700, 751, EngineA)]);
        // Backward: A played 100..=900, then from 300 again (the next event's block is lower).
        let lines = [src_ev(100, "a", ",\"start\":true"), at_ev(600, "a"), src_ev(300, "a", ",\"after\":900"), src_ev(310, "fallback", "")];
        assert_eq!(runs_of(&lines), [run(100, 901, EngineA), run(300, 310, EngineA), run(310, 311, Fallback)]);
    }

    #[test]
    fn source_runs_parse_a_reopen_and_a_crash() {
        use Source::*;
        // A device reopened: the stream's end was checkpointed at 260; the new stream starts.
        let lines = [src_ev(100, "a", ",\"start\":true"), at_ev(260, "a"), ev("device_lost", ",\"detail\":\"x\""), src_ev(400, "a", ",\"start\":true")];
        assert_eq!(runs_of(&lines), [run(100, 261, EngineA), run(400, 401, EngineA)]);
        // A crash: the last word from the old process is the checkpoint at 1000 (or a later
        // event's block); the restarted process starts its own record.
        let lines = [
            src_ev(100, "a", ",\"start\":true"),
            at_ev(500, "a"),
            at_ev(1000, "a"),
            src_ev(1040, "fallback", ""),
            src_ev(5000, "b", ",\"start\":true"),
        ];
        assert_eq!(runs_of(&lines), [run(100, 1040, EngineA), run(1040, 1041, Fallback), run(5000, 5001, EngineB)]);
    }

    #[test]
    fn source_runs_leave_out_what_was_lost() {
        use Source::*;
        // The queue overflowed: what played after the checkpoint at 130 and before 400 is
        // unknown, so A's run ends at 130 and nothing covers the hole.
        let lines = [
            src_ev(100, "a", ",\"start\":true"),
            at_ev(130, "a"),
            ev("source_unknown", ",\"block\":400,\"lost\":12"),
            src_ev(400, "fallback", ""),
            at_ev(450, "fallback"),
            // A stream that ended with hand-overs lost: its last run ends at its last word.
            ev("source_unknown", ",\"lost\":3,\"last_block\":470"),
        ];
        assert_eq!(runs_of(&lines), [run(100, 131, EngineA), run(400, 451, Fallback)]);
    }

    #[test]
    fn source_runs_ignore_a_torn_last_line_and_strangers() {
        use Source::*;
        let mut lines = vec![src_ev(100, "a", ",\"start\":true"), src_ev(120, "b", ""), src_ev(130, "live", ""), at_ev(140, "b")];
        let torn = src_ev(150, "fallback", "");
        lines.push(torn[..torn.len() - 9].to_owned());
        // "live" is not a source: the line is skipped like any line that is not understood.
        assert_eq!(runs_of(&lines), [run(100, 120, EngineA), run(120, 141, EngineB)]);
    }
}
