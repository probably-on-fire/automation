//! The deliberate restart of both engines, for a command that came too late for what they
//! had rendered ([`crate::commands`]): a pure state machine, driven by the station's tick with
//! how each engine is doing, so that every path is tested without processes.
//!
//! **The rule.** An engine is killed on purpose only while the *other* engine is rendering
//! right now (its status record names its pid, its heartbeat is fresh, and it has rendered
//! past the playhead). So the outputs always have an engine to play, and a deliberate restart
//! never leaves both engines down. An engine that has no status record of its own yet (it is
//! starting) is never killed: it is waited for. An engine that is not running at all (backing
//! off after a crash) is not killed either; it is started afresh anyway, and is waited for.
//!
//! **A cycle.** Engine A, then engine B once A renders again. A cycle that cannot finish
//! within [`GIVE_UP_AFTER`] (the other engine never rendering, the restarted one never coming
//! back) gives up: nothing more is killed, and the station raises the `late-command` alarm.
//! Both engines then play on as they are; each re-reads the command records before every
//! block it renders, so only blocks rendered before the command was written can differ.
//!
//! **Asked again during a cycle** (a second late command): noted, and a new cycle starts
//! when the current one finishes, so the engine restarted before the request is restarted
//! again too. Never a second kill on top of a running cycle.

use std::time::{Duration, Instant};

/// A cycle that has not finished after this long gives up.
pub const GIVE_UP_AFTER: Duration = Duration::from_secs(30);

/// One of the two engines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    A,
    B,
}

impl Engine {
    pub fn other(self) -> Engine {
        match self {
            Engine::A => Engine::B,
            Engine::B => Engine::A,
        }
    }
}

/// How an engine is doing, as the station's tick sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    /// Running; its status record names its pid, the heartbeat is fresh and it has rendered
    /// past the playhead.
    Rendering,
    /// Running with a status record of its own, but not rendering (heartbeat old, or not past
    /// the playhead).
    Behind,
    /// Running, with no status record of its own yet.
    Starting,
    /// Not running (dead and waiting for its restart, or stopped).
    Down,
}

/// What the station is to do now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Kill this engine (marked deliberate first); it is started again as usual.
    Kill(Engine),
    /// The cycle finished: both engines have been restarted since it was asked for.
    Finished,
    /// The cycle gave up: raise the `late-command` alarm.
    GaveUp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Waiting to kill this engine.
    Kill(Engine),
    /// This engine was killed (or was down): waiting for it to render again.
    Back(Engine),
}

#[derive(Debug, Clone, Copy)]
struct Cycle {
    phase: Phase,
    began: Instant,
    /// A kill of this cycle was refused (see [`RestartMachine::kill_refused`]).
    refused: bool,
}

/// The restart's state (see the module docs).
#[derive(Debug, Default)]
pub struct RestartMachine {
    cycle: Option<Cycle>,
    again: bool,
}

impl RestartMachine {
    /// A command asks for both engines to be restarted.
    pub fn request(&mut self, now: Instant) {
        if self.cycle.is_some() {
            self.again = true;
        } else {
            self.cycle = Some(Cycle { phase: Phase::Kill(Engine::A), began: now, refused: false });
        }
    }

    /// Whether a cycle is under way.
    pub fn busy(&self) -> bool {
        self.cycle.is_some()
    }

    /// One look, with each engine's health: what to do now, if anything.
    pub fn step(&mut self, now: Instant, a: Health, b: Health) -> Option<Action> {
        let mut cycle = self.cycle?;
        let health = |e: Engine| if e == Engine::A { a } else { b };
        let mut action = None;
        match cycle.phase {
            Phase::Kill(x) => match health(x) {
                // Started afresh anyway: only waited for.
                Health::Down => cycle.phase = Phase::Back(x),
                Health::Rendering | Health::Behind if health(x.other()) == Health::Rendering => {
                    cycle.phase = Phase::Back(x);
                    action = Some(Action::Kill(x));
                }
                // Starting (no record yet), or the other engine is not rendering: wait.
                _ => {}
            },
            Phase::Back(x) => {
                if health(x) == Health::Rendering {
                    match x {
                        Engine::A => cycle.phase = Phase::Kill(Engine::B),
                        Engine::B => return Some(self.finish(now)),
                    }
                }
            }
        }
        // (A kill that has been refused before is not asked for again once the time is up.)
        if (action.is_none() || cycle.refused) && now.saturating_duration_since(cycle.began) >= GIVE_UP_AFTER {
            self.cycle = None;
            self.again = false;
            return Some(Action::GaveUp);
        }
        self.cycle = Some(cycle);
        action
    }

    /// The kill [`Action::Kill`] asked for was not made (it could not be marked deliberate,
    /// or the process could not be verified): the machine waits to kill `x` again. The cycle's
    /// give-up time still runs.
    pub fn kill_refused(&mut self, x: Engine) {
        if let Some(c) = self.cycle.as_mut() {
            if c.phase == Phase::Back(x) {
                c.phase = Phase::Kill(x);
                c.refused = true;
            }
        }
    }

    fn finish(&mut self, now: Instant) -> Action {
        self.cycle = None;
        if std::mem::take(&mut self.again) {
            self.cycle = Some(Cycle { phase: Phase::Kill(Engine::A), began: now, refused: false });
        }
        Action::Finished
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Health::{Behind, Down, Rendering, Starting};

    fn secs(t: Instant, s: u64) -> Instant {
        t + Duration::from_secs(s)
    }

    /// A kill that was refused is asked for again at the next look, and the cycle still gives
    /// up after its time.
    #[test]
    fn a_refused_kill_is_asked_for_again_until_the_cycle_gives_up() {
        let t = Instant::now();
        let mut m = RestartMachine::default();
        m.request(t);
        assert_eq!(m.step(t, Rendering, Rendering), Some(Action::Kill(Engine::A)));
        m.kill_refused(Engine::A);
        assert_eq!(m.step(secs(t, 1), Rendering, Rendering), Some(Action::Kill(Engine::A)));
        m.kill_refused(Engine::A);
        // Refusing another engine's kill changes nothing.
        m.kill_refused(Engine::B);
        assert_eq!(m.step(secs(t, 2), Rendering, Rendering), Some(Action::Kill(Engine::A)));
        // Made this time: A comes back, then B.
        assert_eq!(m.step(secs(t, 3), Down, Rendering), None);
        assert_eq!(m.step(secs(t, 4), Rendering, Rendering), None);
        assert_eq!(m.step(secs(t, 5), Rendering, Rendering), Some(Action::Kill(Engine::B)));
        m.kill_refused(Engine::B);
        // B's kill refused for the rest of the cycle: asked for at every look until the 30 s
        // are over, then given up.
        let mut last = None;
        for s in 6..40 {
            last = m.step(secs(t, s), Rendering, Rendering);
            if last == Some(Action::GaveUp) {
                break;
            }
            assert_eq!(last, Some(Action::Kill(Engine::B)), "at {s} s");
            m.kill_refused(Engine::B);
        }
        assert_eq!(last, Some(Action::GaveUp));
        assert!(!m.busy());
    }

    #[test]
    fn happy_path_restarts_a_then_b() {
        let t = Instant::now();
        let mut m = RestartMachine::default();
        assert_eq!(m.step(t, Rendering, Rendering), None, "idle");
        m.request(t);
        assert_eq!(m.step(t, Rendering, Rendering), Some(Action::Kill(Engine::A)));
        // A is back up but not rendering yet: B is not touched.
        assert_eq!(m.step(secs(t, 1), Starting, Rendering), None);
        assert_eq!(m.step(secs(t, 2), Behind, Rendering), None);
        assert_eq!(m.step(secs(t, 3), Rendering, Rendering), None);
        assert_eq!(m.step(secs(t, 3), Rendering, Rendering), Some(Action::Kill(Engine::B)));
        assert_eq!(m.step(secs(t, 4), Rendering, Starting), None);
        assert_eq!(m.step(secs(t, 5), Rendering, Rendering), Some(Action::Finished));
        assert!(!m.busy());
        assert_eq!(m.step(secs(t, 6), Rendering, Rendering), None);
    }

    #[test]
    fn a_request_during_phase_b_never_kills_a_while_b_is_down() {
        let t = Instant::now();
        let mut m = RestartMachine::default();
        m.request(t);
        assert_eq!(m.step(t, Rendering, Rendering), Some(Action::Kill(Engine::A)));
        assert_eq!(m.step(secs(t, 1), Rendering, Rendering), None);
        assert_eq!(m.step(secs(t, 1), Rendering, Rendering), Some(Action::Kill(Engine::B)));
        // A second late command while B is coming back.
        m.request(secs(t, 2));
        for s in 2..5 {
            assert_eq!(m.step(secs(t, s), Rendering, Starting), None, "A must not be killed while B is not rendering");
        }
        assert_eq!(m.step(secs(t, 5), Rendering, Rendering), Some(Action::Finished));
        // Then once more, A then B.
        assert!(m.busy());
        assert_eq!(m.step(secs(t, 5), Rendering, Rendering), Some(Action::Kill(Engine::A)));
        assert_eq!(m.step(secs(t, 6), Rendering, Rendering), None);
        assert_eq!(m.step(secs(t, 6), Rendering, Rendering), Some(Action::Kill(Engine::B)));
        assert_eq!(m.step(secs(t, 7), Rendering, Rendering), Some(Action::Finished));
        assert!(!m.busy());
    }

    #[test]
    fn two_requests_in_a_row_are_one_cycle() {
        let t = Instant::now();
        let mut m = RestartMachine::default();
        m.request(t);
        m.request(t);
        assert_eq!(m.step(t, Rendering, Rendering), Some(Action::Kill(Engine::A)));
        // Asked again before A is back: noted, nothing killed now.
        m.request(secs(t, 1));
        assert_eq!(m.step(secs(t, 1), Starting, Rendering), None);
        assert_eq!(m.step(secs(t, 2), Rendering, Rendering), None);
        assert_eq!(m.step(secs(t, 2), Rendering, Rendering), Some(Action::Kill(Engine::B)));
        assert_eq!(m.step(secs(t, 3), Rendering, Rendering), Some(Action::Finished));
        // The request made while the cycle ran gets its own cycle.
        assert_eq!(m.step(secs(t, 3), Rendering, Rendering), Some(Action::Kill(Engine::A)));
    }

    #[test]
    fn a_that_never_renders_gives_up_without_killing_b() {
        let t = Instant::now();
        let mut m = RestartMachine::default();
        m.request(t);
        assert_eq!(m.step(t, Rendering, Rendering), Some(Action::Kill(Engine::A)));
        for s in 1..30 {
            assert_eq!(m.step(secs(t, s), Behind, Rendering), None, "{s} s");
        }
        assert_eq!(m.step(secs(t, 30), Behind, Rendering), Some(Action::GaveUp));
        assert!(!m.busy());
        assert_eq!(m.step(secs(t, 31), Rendering, Rendering), None, "nothing more is killed");
    }

    #[test]
    fn b_backing_off_means_a_is_not_killed() {
        let t = Instant::now();
        let mut m = RestartMachine::default();
        m.request(t);
        for s in 0..10 {
            assert_eq!(m.step(secs(t, s), Rendering, Down), None, "{s} s");
        }
        // B comes back and renders: now A may go.
        assert_eq!(m.step(secs(t, 10), Rendering, Starting), None);
        assert_eq!(m.step(secs(t, 11), Rendering, Rendering), Some(Action::Kill(Engine::A)));
    }

    #[test]
    fn b_that_never_comes_back_gives_up() {
        let t = Instant::now();
        let mut m = RestartMachine::default();
        m.request(t);
        for s in 0..30 {
            assert_eq!(m.step(secs(t, s), Rendering, Down), None, "{s} s");
        }
        assert_eq!(m.step(secs(t, 30), Rendering, Down), Some(Action::GaveUp));
    }

    #[test]
    fn a_starting_engine_is_never_killed() {
        let t = Instant::now();
        let mut m = RestartMachine::default();
        m.request(t);
        // A runs with no status record of its own yet; B renders.
        for s in 0..5 {
            assert_eq!(m.step(secs(t, s), Starting, Rendering), None, "{s} s");
        }
        assert_eq!(m.step(secs(t, 5), Behind, Rendering), Some(Action::Kill(Engine::A)));
    }

    #[test]
    fn a_down_engine_is_waited_for_not_killed() {
        let t = Instant::now();
        let mut m = RestartMachine::default();
        m.request(t);
        // A already down (it will start afresh): waited for, then B.
        assert_eq!(m.step(t, Down, Rendering), None);
        assert_eq!(m.step(secs(t, 1), Starting, Rendering), None);
        assert_eq!(m.step(secs(t, 2), Rendering, Rendering), None);
        assert_eq!(m.step(secs(t, 2), Rendering, Rendering), Some(Action::Kill(Engine::B)));
    }
}
