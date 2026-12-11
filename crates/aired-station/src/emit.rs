//! The supervisor's event lines (standard output), written by a thread of their own so that
//! nothing that reports an event can ever be held up by whoever reads them.
//!
//! A program's standard output can block: on Windows one click in the console window (it
//! selects text, and every write waits until Enter or Esc), anywhere a pipe nobody reads. The
//! supervisor's main loop reports events between looking at its processes and carrying out
//! commands; blocked on a write, it would do neither. So [`Emitter::emit`] only puts the line
//! in a bounded queue and returns. When the queue is full the line is dropped and counted;
//! once the writer gets through again it writes one
//! `{"event":"events_dropped","count":N,"wall_ms":…}` line. The lines are a convenience for
//! whoever watches the window; the station's records (alarms, audit, what aired) are files.

use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Lines waiting to be written; more are dropped.
pub const QUEUE_LINES: usize = 1024;

/// Writes event lines on a thread of its own; see the module docs.
pub struct Emitter {
    tx: SyncSender<String>,
    dropped: Arc<AtomicU64>,
    /// Lines queued and not yet written (or given up on).
    pending: Arc<AtomicU64>,
}

fn wall_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

impl Emitter {
    /// Starts the writer thread on `out` (standard output). If the thread cannot be started,
    /// every line is dropped (and counted): the supervisor runs on.
    pub fn start(mut out: Box<dyn Write + Send>) -> Emitter {
        let (tx, rx) = sync_channel::<String>(QUEUE_LINES);
        let dropped = Arc::new(AtomicU64::new(0));
        let pending = Arc::new(AtomicU64::new(0));
        let (d, p) = (dropped.clone(), pending.clone());
        let _ = std::thread::Builder::new().name("events-out".into()).spawn(move || {
            for line in rx {
                // A closed or failing output must not stop anything: errors are ignored.
                let _ = writeln!(out, "{line}");
                let n = d.swap(0, Ordering::SeqCst);
                if n > 0 {
                    let _ = writeln!(out, "{{\"event\":\"events_dropped\",\"count\":{n},\"wall_ms\":{}}}", wall_ms());
                }
                let _ = out.flush();
                p.fetch_sub(1, Ordering::SeqCst);
            }
        });
        Emitter { tx, dropped, pending }
    }

    /// Queues one line (no line end). Never waits: with the queue full the line is dropped
    /// and counted.
    pub fn emit(&self, line: String) {
        self.pending.fetch_add(1, Ordering::SeqCst);
        if let Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) = self.tx.try_send(line) {
            self.pending.fetch_sub(1, Ordering::SeqCst);
            self.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Lines dropped and not yet reported.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::SeqCst)
    }

    /// Waits, at most `wait`, for the queued lines to be written (at exit: best effort, never
    /// longer than `wait` behind a blocked output).
    pub fn drain(&self, wait: Duration) {
        let end = Instant::now() + wait;
        while self.pending.load(Ordering::SeqCst) > 0 && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;

    /// An output that blocks every write while `held`, and keeps what was written.
    struct Blocking {
        held: Arc<AtomicBool>,
        text: Arc<Mutex<Vec<u8>>>,
    }

    impl Write for Blocking {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            while self.held.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            self.text.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_blocked_output_never_holds_up_the_caller() {
        let held = Arc::new(AtomicBool::new(true));
        let text = Arc::new(Mutex::new(Vec::new()));
        let e = Emitter::start(Box::new(Blocking { held: held.clone(), text: text.clone() }));
        let t0 = Instant::now();
        for k in 0..2_000 {
            e.emit(format!("{{\"event\":\"test\",\"n\":{k}}}"));
        }
        let took = t0.elapsed();
        assert!(took < Duration::from_millis(250), "2,000 emits behind a blocked output took {took:?}");
        // One line is with the writer (blocked), the queue is full, the rest were dropped.
        let dropped = e.dropped();
        assert!((2_000 - QUEUE_LINES as u64 - 1..=2_000 - QUEUE_LINES as u64).contains(&dropped), "{dropped} dropped");
        // A drain gives up on time.
        let t0 = Instant::now();
        e.drain(Duration::from_millis(200));
        assert!(t0.elapsed() < Duration::from_millis(400));
        // The output comes back: what was queued is written, and the drops are reported.
        held.store(false, Ordering::SeqCst);
        e.drain(Duration::from_secs(5));
        let out = String::from_utf8(text.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.iter().filter(|l| l.contains("\"event\":\"test\"")).count() as u64, 2_000 - dropped);
        let reported: u64 = lines
            .iter()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter(|v| v["event"] == "events_dropped")
            .map(|v| v["count"].as_u64().unwrap())
            .sum();
        assert_eq!(reported, dropped);
        assert_eq!(e.dropped(), 0);
        assert!(lines[0].contains("\"n\":0"), "{}", lines[0]);
    }
}
