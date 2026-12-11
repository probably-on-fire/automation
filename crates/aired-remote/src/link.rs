//! The drop rule of `remote-link.md` section 9.4 as a small state machine with no clock of
//! its own: the caller says when a playable frame arrived and what time it is.
//!
//! ```text
//!            grant                 no playable frame for 400 ms            frames return
//!  Standby ─────────▶ Live ─────────────────────────────────────▶ Stalled ───────────────▶ Live
//!     ▲                 │  (grace 0: straight to Standby, "dropped")   │   inside the grace
//!     │                 │                                              │
//!     └─────────────────┴──────────── the grace runs out: "dropped" ───┘
//! ```
//!
//! After a drop the rule stays in `Standby` until it is told to grant again: a grant that was
//! dropped never comes back to life by itself.

use crate::Micros;

/// No playable frame for this long is a stall.
pub const STALL_MS: u32 = 400;
/// The default grace.
pub const DEFAULT_GRACE_MS: u32 = 5_000;
/// The longest grace the setting allows.
pub const MAX_GRACE_MS: u32 = 15_000;

/// Where a source stands under the drop rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkState {
    /// No grant: connected or not, the source is not on air and is not put there by itself.
    Standby,
    /// On air and its audio is arriving.
    Live,
    /// On air, but no playable frame for 400 ms: the station plays its log and waits out
    /// the grace.
    Stalled,
}

/// What the rule decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkChange {
    /// 400 ms without a playable frame. `grace_left_ms` is how long the audio has to return.
    Stalled { grace_left_ms: u32 },
    /// Audio returned inside the grace: back on air, same grant.
    Returned,
    /// The grace ran out (or was 0, or the drop was declared): the grant is ended for good.
    Dropped,
}

/// The drop rule for one source.
#[derive(Debug, Clone)]
pub struct DropRule {
    grace: Micros,
    state: LinkState,
    last_playable: Micros,
    /// Silence that had already passed before `last_playable` and that the caller's clock
    /// cannot express (a restarted program's clock may start near 0). Cleared by a frame.
    owed: Micros,
}

const STALL: Micros = STALL_MS as Micros * 1000;

impl DropRule {
    /// A rule in `Standby`. `grace_ms` is the station's setting, 0 to 15 000 (larger values
    /// are held to 15 000); 0 means "never back on air by itself".
    #[must_use]
    pub fn new(grace_ms: u32) -> DropRule {
        DropRule { grace: Micros::from(grace_ms.min(MAX_GRACE_MS)) * 1000, state: LinkState::Standby, last_playable: 0, owed: 0 }
    }

    /// Changes the grace. Takes effect from the next decision.
    pub fn set_grace_ms(&mut self, grace_ms: u32) {
        self.grace = Micros::from(grace_ms.min(MAX_GRACE_MS)) * 1000;
    }

    /// The grace in ms.
    #[must_use]
    pub fn grace_ms(&self) -> u32 {
        (self.grace / 1000) as u32
    }

    /// Where the source stands.
    #[must_use]
    pub fn state(&self) -> LinkState {
        self.state
    }

    /// Whether a grant is alive (`Live` or `Stalled`).
    #[must_use]
    pub fn granted(&self) -> bool {
        self.state != LinkState::Standby
    }

    /// The source was put on air. Does nothing if it already is. `since_last_playable` is 0
    /// for a new grant; a station that restarted passes how long ago the source was last
    /// known to be on air, so the grace is counted from then.
    pub fn grant(&mut self, now: Micros, since_last_playable: Micros) {
        if self.state == LinkState::Standby {
            self.state = LinkState::Live;
            self.last_playable = now;
            self.owed = since_last_playable;
        }
    }

    /// The source was taken off air on purpose. Nothing is reported: the caller asked.
    pub fn end(&mut self) {
        self.state = LinkState::Standby;
    }

    /// A drop declared from outside (a `bye`, a `leave_air` of the app going away, a new
    /// session that does not continue, the phone removed).
    pub fn drop_now(&mut self) -> Option<LinkChange> {
        if self.state == LinkState::Standby {
            return None;
        }
        self.state = LinkState::Standby;
        Some(LinkChange::Dropped)
    }

    /// How long the source has been silent.
    fn waited(&self, now: Micros) -> Micros {
        now.saturating_sub(self.last_playable) + self.owed
    }

    /// Lets time pass. Call it until it gives `None` (a late call can owe two changes), and
    /// always before [`DropRule::playable`] with the same time.
    pub fn advance(&mut self, now: Micros) -> Option<LinkChange> {
        let waited = self.waited(now);
        match self.state {
            LinkState::Standby => None,
            LinkState::Live if waited >= STALL => {
                if self.grace <= STALL {
                    // A grace of 0 (or shorter than the stall): the stall is at once the drop.
                    self.state = LinkState::Standby;
                    Some(LinkChange::Dropped)
                } else {
                    self.state = LinkState::Stalled;
                    Some(LinkChange::Stalled { grace_left_ms: self.grace_left_ms(now) })
                }
            }
            LinkState::Stalled if waited >= self.grace => {
                self.state = LinkState::Standby;
                Some(LinkChange::Dropped)
            }
            _ => None,
        }
    }

    /// A playable frame arrived at `now`.
    pub fn playable(&mut self, now: Micros) -> Option<LinkChange> {
        match self.state {
            LinkState::Standby => None,
            LinkState::Live => {
                self.last_playable = self.last_playable.max(now);
                self.owed = 0;
                None
            }
            LinkState::Stalled => {
                self.state = LinkState::Live;
                self.last_playable = self.last_playable.max(now);
                self.owed = 0;
                Some(LinkChange::Returned)
            }
        }
    }

    /// When [`DropRule::advance`] next has something to say, if nothing arrives.
    #[must_use]
    pub fn next_deadline(&self) -> Option<Micros> {
        match self.state {
            LinkState::Standby => None,
            LinkState::Live => Some(self.last_playable + STALL.saturating_sub(self.owed)),
            LinkState::Stalled => Some(self.last_playable + self.grace.saturating_sub(self.owed)),
        }
    }

    /// What is left of the grace, in ms (0 outside a grant).
    #[must_use]
    pub fn grace_left_ms(&self, now: Micros) -> u32 {
        if self.state == LinkState::Standby {
            return 0;
        }
        (self.grace.saturating_sub(self.waited(now)) / 1000) as u32
    }

    /// Whether a continuing handshake may keep the grant now: a grant is alive, the grace is
    /// not 0 and has not run out.
    #[must_use]
    pub fn may_continue(&self, now: Micros) -> bool {
        self.granted() && self.grace > 0 && self.waited(now) < self.grace
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: Micros = 1000;

    fn drain(rule: &mut DropRule, now: Micros) -> Vec<LinkChange> {
        let mut out = Vec::new();
        while let Some(change) = rule.advance(now) {
            out.push(change);
        }
        out
    }

    /// Feeds a frame every 20 ms from `from` to `to` (exclusive), then returns every change.
    fn frames(rule: &mut DropRule, from: Micros, to: Micros) -> Vec<(Micros, LinkChange)> {
        let mut out = Vec::new();
        let mut t = from;
        while t < to {
            for c in drain(rule, t) {
                out.push((t, c));
            }
            if let Some(c) = rule.playable(t) {
                out.push((t, c));
            }
            t += 20 * MS;
        }
        out
    }

    /// Lets time pass in 10 ms steps with no frames.
    fn silence(rule: &mut DropRule, from: Micros, to: Micros) -> Vec<(Micros, LinkChange)> {
        let mut out = Vec::new();
        let mut t = from;
        while t <= to {
            for c in drain(rule, t) {
                out.push((t, c));
            }
            t += 10 * MS;
        }
        out
    }

    #[test]
    fn stall_at_400_ms_and_return_inside_the_grace_keeps_the_grant() {
        // gap in ms after the last frame, and what must have happened by its end
        let table: &[(u64, &[&str])] = &[
            (380, &[]),
            (400, &["stalled"]),
            (1000, &["stalled"]),
            (4980, &["stalled"]),
            (5000, &["stalled", "dropped"]),
            (5100, &["stalled", "dropped"]),
            (20_000, &["stalled", "dropped"]),
        ];
        for (gap, expected) in table {
            let mut rule = DropRule::new(5000);
            rule.grant(1_000 * MS, 0);
            assert!(frames(&mut rule, 1_000 * MS, 2_000 * MS).is_empty());
            let last = 1_980 * MS;
            let changes = silence(&mut rule, last + 10 * MS, last + gap * MS);
            let names: Vec<&str> = changes
                .iter()
                .map(|(_, c)| match c {
                    LinkChange::Stalled { .. } => "stalled",
                    LinkChange::Returned => "returned",
                    LinkChange::Dropped => "dropped",
                })
                .collect();
            assert_eq!(&names, expected, "gap {gap} ms");
            if let Some((at, LinkChange::Stalled { grace_left_ms })) = changes.first() {
                assert_eq!(*at, last + 400 * MS, "the stall is 400 ms after the last frame");
                assert_eq!(*grace_left_ms, 4600);
            }
            // Frames come back.
            let back = last + gap * MS + 10 * MS;
            let after = frames(&mut rule, back, back + 200 * MS);
            if expected.contains(&"dropped") {
                assert!(after.is_empty(), "gap {gap}: a dropped grant never comes back by itself");
                assert_eq!(rule.state(), LinkState::Standby);
                assert!(!rule.may_continue(back));
            } else if expected.contains(&"stalled") {
                assert_eq!(after, vec![(back, LinkChange::Returned)], "gap {gap}");
                assert_eq!(rule.state(), LinkState::Live);
            } else {
                assert!(after.is_empty());
                assert_eq!(rule.state(), LinkState::Live);
            }
        }
    }

    #[test]
    fn a_grace_of_zero_drops_at_the_stall_with_no_stalled_state() {
        let mut rule = DropRule::new(0);
        rule.grant(0, 0);
        frames(&mut rule, 0, 1_000 * MS);
        let changes = silence(&mut rule, 990 * MS, 3_000 * MS);
        assert_eq!(changes, vec![(1_380 * MS, LinkChange::Dropped)]);
        assert_eq!(rule.state(), LinkState::Standby);
        assert!(frames(&mut rule, 3_000 * MS, 4_000 * MS).is_empty());
        // And a continuing handshake is never honoured, even while live.
        let mut rule = DropRule::new(0);
        rule.grant(0, 0);
        assert!(!rule.may_continue(10 * MS));
    }

    #[test]
    fn standby_until_told() {
        let mut rule = DropRule::new(1000);
        assert!(frames(&mut rule, 0, 500 * MS).is_empty(), "no grant: frames change nothing");
        rule.grant(500 * MS, 0);
        frames(&mut rule, 500 * MS, 600 * MS);
        let changes = silence(&mut rule, 600 * MS, 2_000 * MS);
        assert_eq!(changes.last().map(|c| c.1), Some(LinkChange::Dropped));
        assert!(frames(&mut rule, 2_000 * MS, 9_000 * MS).is_empty());
        assert_eq!(rule.state(), LinkState::Standby);
        // Told: a new grant starts clean.
        rule.grant(9_000 * MS, 0);
        assert_eq!(rule.state(), LinkState::Live);
        assert!(silence(&mut rule, 9_000 * MS, 9_390 * MS).is_empty());
    }

    #[test]
    fn a_late_call_owes_both_changes_and_a_declared_drop_is_at_once() {
        let mut rule = DropRule::new(5000);
        rule.grant(0, 0);
        assert_eq!(drain(&mut rule, 60_000 * MS), vec![LinkChange::Stalled { grace_left_ms: 0 }, LinkChange::Dropped]);

        let mut rule = DropRule::new(5000);
        rule.grant(0, 0);
        assert_eq!(rule.drop_now(), Some(LinkChange::Dropped));
        assert_eq!(rule.drop_now(), None);

        let mut rule = DropRule::new(5000);
        rule.grant(0, 0);
        rule.end();
        assert_eq!(drain(&mut rule, 60_000 * MS), vec![]);
    }

    #[test]
    fn a_restarted_station_counts_the_grace_from_before() {
        let mut rule = DropRule::new(5000);
        rule.grant(10_000 * MS, 3_000 * MS);
        assert!(rule.may_continue(10_000 * MS));
        assert_eq!(drain(&mut rule, 10_000 * MS), vec![LinkChange::Stalled { grace_left_ms: 2000 }]);
        assert!(rule.may_continue(11_900 * MS));
        assert_eq!(drain(&mut rule, 12_000 * MS), vec![LinkChange::Dropped]);

        // The restarted program's clock may have started a moment ago: the same answers.
        let mut rule = DropRule::new(5000);
        rule.grant(100 * MS, 4_800 * MS);
        assert_eq!(rule.next_deadline(), Some(100 * MS));
        assert_eq!(drain(&mut rule, 100 * MS), vec![LinkChange::Stalled { grace_left_ms: 200 }]);
        assert_eq!(rule.next_deadline(), Some(300 * MS));
        assert!(rule.may_continue(299 * MS));
        assert!(!rule.may_continue(300 * MS));
        assert_eq!(drain(&mut rule, 300 * MS), vec![LinkChange::Dropped]);
        // And a frame in time clears what was owed.
        let mut rule = DropRule::new(5000);
        rule.grant(100 * MS, 4_800 * MS);
        assert_eq!(drain(&mut rule, 100 * MS).len(), 1);
        assert_eq!(rule.playable(250 * MS), Some(LinkChange::Returned));
        assert_eq!(rule.next_deadline(), Some(650 * MS));
        assert_eq!(rule.grace_left_ms(250 * MS), 5000);
    }
}
