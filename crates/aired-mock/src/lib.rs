//! `aired-mock`: a pretend station that answers Aired's control API like a real one, so the
//! app can be built and shown with no station, no sound card and no audio. The contract is
//! `docs/api/control-api-v2.md` (section 20 for the mock); the answers come from the example
//! files in `aired/api-examples/`, built in.
//!
//! - [`clock`]: the wall clock (the computer's, or one a test sets and moves).
//! - [`schedule`]: the pretend logs, cut from the example log.
//! - [`station`]: one pretend station: what is on air, the commands, what aired, alarms, audit.
//! - [`command`]: a command's body, read and checked as `aired-station` does.
//! - [`world`]: the stations, the scenarios and what they do to connections.
//! - [`http`]: the server and its routes; [`ws`]: the live status; [`pages`]: `/`, `/mock`,
//!   `/app/`.
//!
//! What it serves: the routes built today (the 8 of section 5, live status included), from the
//! station's own state as it moves; the routes the contract adds for the app answer 501
//! "not built" (`GET /api/v1/me` 404, as an Aired without them does), Plan 4's and Project 6's
//! routes 404. It listens on 127.0.0.1 only.

pub mod app;
pub mod clock;
pub mod command;
pub mod examples;
pub mod http;
pub mod pages;
pub mod schedule;
pub mod station;
pub mod world;
pub mod ws;

use crate::clock::Clock;
use crate::http::Shared;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How the mock is started.
pub struct Options {
    /// The port on 127.0.0.1 (0: one the system chooses).
    pub port: u16,
    /// The key (64 hex characters); None: a new random one.
    pub token: Option<String>,
    /// The app's browser build, served at `/app/`.
    pub app_dir: Option<PathBuf>,
    /// The wall clock (None: the computer's).
    pub clock: Option<Arc<Clock>>,
}

/// A running mock.
pub struct Mock {
    shared: Arc<Shared>,
    addr: SocketAddr,
    accept: Option<JoinHandle<()>>,
    ticker: Option<JoinHandle<()>>,
}

/// A new key: 32 random bytes in hex.
pub fn new_token() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| format!("no random key could be made: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Whether `t` is a key: 64 of `0-9`, `a-f`.
pub fn valid_token(t: &str) -> bool {
    t.len() == 64 && t.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The port to suggest when `port` is in use: two on, or 8790 when that is no port to choose
/// (past 65535, or a port below 1024 that needs an administrator).
pub fn other_port(port: u16) -> u16 {
    port.checked_add(2).filter(|p| *p >= 1024).unwrap_or(8790)
}

impl Mock {
    /// Starts the mock on 127.0.0.1. The error is a sentence for the person who started it.
    pub fn start(options: Options) -> Result<Mock, String> {
        let token = match options.token {
            Some(t) if valid_token(&t) => t,
            Some(_) => return Err("The key must be 64 characters, each 0 to 9 or a to f.".to_owned()),
            None => new_token()?,
        };
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, options.port)).map_err(|e| {
            if e.kind() == std::io::ErrorKind::AddrInUse {
                format!(
                    "Port {} is already in use, perhaps by another copy of the mock. Close it, or start this one with --port and another number, such as --port {}.",
                    options.port,
                    other_port(options.port)
                )
            } else {
                format!("The mock cannot listen on 127.0.0.1 port {}: {e}", options.port)
            }
        })?;
        let addr = listener.local_addr().map_err(|e| e.to_string())?;
        let clock = options.clock.unwrap_or_else(|| Arc::new(Clock::real()));
        let world = world::World::new(clock.now());
        let shared = Arc::new(Shared::new(world, clock, token, addr.port(), options.app_dir));
        let s = shared.clone();
        let accept = std::thread::Builder::new()
            .name("mock-accept".into())
            .spawn(move || http::accept_loop(&listener, &s))
            .map_err(|e| e.to_string())?;
        let s = shared.clone();
        // Moves the station on and rings for alarms at their moment, even with nobody asking.
        let ticker = std::thread::Builder::new()
            .name("mock-tick".into())
            .spawn(move || {
                while !s.stop.load(Ordering::SeqCst) {
                    drop(s.world_now());
                    std::thread::sleep(Duration::from_millis(50));
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Mock { shared, addr, accept: Some(accept), ticker: Some(ticker) })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn token(&self) -> &str {
        &self.shared.token
    }

    /// The pretend stations, moved on to now and held until the guard is dropped: for tests
    /// and for a program that embeds the mock (`/mock` is the way for people).
    pub fn world(&self) -> std::sync::MutexGuard<'_, world::World> {
        self.shared.world_now()
    }

    /// Threads of connections still running.
    pub fn live_threads(&self) -> usize {
        self.shared.live.load(Ordering::SeqCst)
    }

    /// Stops: no new connection is taken, every connection is ended, every thread is waited
    /// for (at most 10 seconds). True when every thread has ended.
    pub fn stop(mut self) -> bool {
        self.shutdown()
    }

    fn shutdown(&mut self) -> bool {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.bell.ring();
        // A blocking accept is woken by a connection of our own.
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_secs(1));
        let mut all = true;
        for h in [self.accept.take(), self.ticker.take()].into_iter().flatten() {
            all &= h.join().is_ok();
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.shared.join_finished() > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        all && self.shared.join_finished() == 0 && self.live_threads() == 0
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        if self.accept.is_some() {
            self.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_port_suggested_is_one_to_choose() {
        assert_eq!(other_port(8788), 8790);
        assert_eq!(other_port(65534), 8790);
        assert_eq!(other_port(65535), 8790);
        assert_eq!(other_port(80), 8790);
        assert_eq!(other_port(1022), 1024);
    }
}
