//! The replay window of `remote-link.md` section 3: the highest counter accepted and 1024
//! bits below it.

/// How many counters the window covers, the highest included.
pub const WINDOW: u64 = 1024;
const WORDS: usize = (WINDOW / 64) as usize;

/// Remembers which counters of one direction of one session were accepted.
///
/// The caller asks [`ReplayWindow::would_accept`] first, then checks the packet's tag, and
/// only then calls [`ReplayWindow::accept`]: a packet that fails its tag never changes the
/// window.
#[derive(Debug, Clone)]
pub struct ReplayWindow {
    any: bool,
    highest: u64,
    bits: [u64; WORDS],
}

impl Default for ReplayWindow {
    fn default() -> Self {
        ReplayWindow::new()
    }
}

impl ReplayWindow {
    /// A window that has accepted nothing.
    #[must_use]
    pub fn new() -> ReplayWindow {
        ReplayWindow { any: false, highest: 0, bits: [0; WORDS] }
    }

    /// Whether `counter` is new: not seen before and not more than 1023 below the highest.
    #[must_use]
    pub fn would_accept(&self, counter: u64) -> bool {
        if !self.any || counter > self.highest {
            return true;
        }
        if self.highest - counter >= WINDOW {
            return false;
        }
        !self.bit(counter)
    }

    /// Whether `counter` is higher than every counter accepted so far (the roaming rule).
    #[must_use]
    pub fn is_newest(&self, counter: u64) -> bool {
        !self.any || counter > self.highest
    }

    /// Records `counter` as accepted. Call only after the tag was good and
    /// [`ReplayWindow::would_accept`] said yes.
    pub fn accept(&mut self, counter: u64) {
        if !self.any {
            self.any = true;
            self.highest = counter;
        } else if counter > self.highest {
            let step = counter - self.highest;
            if step >= WINDOW {
                self.bits = [0; WORDS];
            } else {
                // The slots of the counters between the old highest and the new one still
                // hold bits of counters that have just left the window.
                for c in self.highest + 1..counter {
                    self.clear_bit(c);
                }
                self.clear_bit(counter);
            }
            self.highest = counter;
        } else if self.highest - counter >= WINDOW {
            return;
        }
        let (word, mask) = Self::slot(counter);
        self.bits[word] |= mask;
    }

    fn slot(counter: u64) -> (usize, u64) {
        let index = counter % WINDOW;
        ((index / 64) as usize, 1u64 << (index % 64))
    }

    fn bit(&self, counter: u64) -> bool {
        let (word, mask) = Self::slot(counter);
        self.bits[word] & mask != 0
    }

    fn clear_bit(&mut self, counter: u64) {
        let (word, mask) = Self::slot(counter);
        self.bits[word] &= !mask;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The table 14.3 asks for: counters in order, each with accept or drop.
    pub(crate) const TABLE: &[(u64, bool)] = &[
        (0, true),
        (0, false),
        (1, true),
        (5, true),
        (3, true),
        (3, false),
        (5, false),
        (2, true),
        (4, true),
        (1500, true),
        (1500, false),
        (477, true),   // exactly 1023 below the highest: the last counter inside
        (476, false),  // 1024 below: outside
        (477, false),
        (1499, true),
        (5, false),    // long gone
        (2523, true),  // a jump of 1023: 1500 is now the last one inside
        (1500, false), // and it was seen
        (1501, true),
        (1499, false), // outside now
        (10_000, true),
        (8977, true),  // 1023 below
        (8976, false),
        (u64::MAX - 1, true),
        (u64::MAX - 1, false),
        (u64::MAX - 2, true),
    ];

    #[test]
    fn the_table() {
        let mut window = ReplayWindow::new();
        for (i, (counter, expected)) in TABLE.iter().enumerate() {
            let verdict = window.would_accept(*counter);
            assert_eq!(verdict, *expected, "step {i}: counter {counter}");
            if verdict {
                window.accept(*counter);
            }
        }
    }

    #[test]
    fn matches_a_plain_model_on_random_counters() {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut window = ReplayWindow::new();
        let mut seen = std::collections::BTreeSet::new();
        let mut highest: Option<u64> = None;
        let mut base = 5000u64;
        for _ in 0..20_000 {
            let r = next();
            // Mostly near the front, sometimes far back, sometimes a jump ahead.
            let counter = match r % 10 {
                0 => base.saturating_sub(r >> 40 & 0x7ff),
                1 => {
                    base += r >> 50 & 0x7ff;
                    base
                }
                _ => {
                    base += 1;
                    base.saturating_sub(r >> 58)
                }
            };
            let expected = match highest {
                None => true,
                Some(h) => counter > h || (h - counter < WINDOW && !seen.contains(&counter)),
            };
            assert_eq!(window.would_accept(counter), expected, "counter {counter}, highest {highest:?}");
            assert_eq!(window.is_newest(counter), highest.is_none_or(|h| counter > h));
            if expected {
                window.accept(counter);
                seen.insert(counter);
                highest = Some(highest.map_or(counter, |h| h.max(counter)));
            }
        }
    }
}
