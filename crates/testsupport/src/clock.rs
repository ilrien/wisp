/// Logical milliseconds, advanced only by the test owner.
pub trait Clock {
    fn now(&self) -> u64;
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ManualClock {
    tick: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockOverflow;

impl Clock for ManualClock {
    fn now(&self) -> u64 {
        self.tick
    }
}

impl ManualClock {
    pub fn at(tick: u64) -> Self {
        Self { tick }
    }

    /// Overflow leaves the clock unchanged; time never wraps or reverses.
    pub fn advance(&mut self, millis: u64) -> Result<(), ClockOverflow> {
        self.tick = self.tick.checked_add(millis).ok_or(ClockOverflow)?;
        Ok(())
    }

    pub fn deadline(&self, after: u64) -> Result<u64, ClockOverflow> {
        self.tick.checked_add(after).ok_or(ClockOverflow)
    }

    pub fn reached(&self, deadline: u64) -> bool {
        self.tick >= deadline
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadlines_are_explicit_and_overflow_is_atomic() {
        let mut clock = ManualClock::default();
        let deadline = clock.deadline(7).unwrap();
        clock.advance(6).unwrap();
        assert!(!clock.reached(deadline));
        clock.advance(1).unwrap();
        assert!(clock.reached(deadline));
        let mut clock = ManualClock::at(u64::MAX);
        assert_eq!(clock.advance(1), Err(ClockOverflow));
        assert_eq!(clock.now(), u64::MAX);
        assert_eq!(clock.deadline(1), Err(ClockOverflow));
    }
}
