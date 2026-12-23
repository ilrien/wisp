use std::collections::VecDeque;

pub const MAX_STEPS: usize = 1024;
pub const MAX_SCRIPT_BYTES: usize = 1 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Chunk(Vec<u8>),
    /// Absolute logical time; remains pending until caller supplies this time.
    WaitUntil(u64),
    Finish,
    TransportDeath,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelEvent {
    Chunk(Vec<u8>),
    Pending,
    Finished,
    Cancelled,
    TransportDied,
    /// No further terminal notification or chunk after a terminal outcome.
    Closed,
}

pub trait ModelStream {
    fn poll(&mut self, now: u64) -> ModelEvent;
    fn cancel(&mut self);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScriptError {
    TooLarge,
    MissingTerminal,
    EarlyTerminal,
}

#[derive(Debug)]
pub struct ScriptedModel {
    steps: VecDeque<Step>,
    cancelled: bool,
    closed: bool,
}

impl ScriptedModel {
    /// Exactly one final terminal step, capped count and total chunk bytes.
    pub fn new(steps: Vec<Step>) -> Result<Self, ScriptError> {
        let bytes = steps.iter().try_fold(0usize, |n, step| {
            n.checked_add(match step {
                Step::Chunk(bytes) => bytes.len(),
                _ => 0,
            })
        });
        if steps.len() > MAX_STEPS || bytes.is_none_or(|n| n > MAX_SCRIPT_BYTES) {
            return Err(ScriptError::TooLarge);
        }
        if !matches!(steps.last(), Some(Step::Finish | Step::TransportDeath)) {
            return Err(ScriptError::MissingTerminal);
        }
        if steps[..steps.len() - 1]
            .iter()
            .any(|s| matches!(s, Step::Finish | Step::TransportDeath))
        {
            return Err(ScriptError::EarlyTerminal);
        }
        Ok(Self {
            steps: steps.into(),
            cancelled: false,
            closed: false,
        })
    }
}

impl ModelStream for ScriptedModel {
    fn poll(&mut self, now: u64) -> ModelEvent {
        if self.closed {
            return ModelEvent::Closed;
        }
        if self.cancelled {
            self.steps.clear();
            self.closed = true;
            return ModelEvent::Cancelled;
        }
        while let Some(Step::WaitUntil(deadline)) = self.steps.front() {
            if now < *deadline {
                return ModelEvent::Pending;
            }
            self.steps.pop_front();
        }
        match self.steps.pop_front() {
            Some(Step::Chunk(bytes)) => ModelEvent::Chunk(bytes),
            Some(Step::TransportDeath) => {
                self.closed = true;
                ModelEvent::TransportDied
            }
            _ => {
                self.closed = true;
                ModelEvent::Finished
            }
        }
    }

    fn cancel(&mut self) {
        self.cancelled = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::{Clock, ManualClock};

    #[test]
    fn streaming_success_and_clock_wait() {
        let mut clock = ManualClock::default();
        let mut model = ScriptedModel::new(vec![
            Step::Chunk(b"a".to_vec()),
            Step::WaitUntil(10),
            Step::Chunk(b"b".to_vec()),
            Step::Finish,
        ])
        .unwrap();
        assert_eq!(model.poll(clock.now()), ModelEvent::Chunk(b"a".to_vec()));
        assert_eq!(model.poll(clock.now()), ModelEvent::Pending);
        clock.advance(10).unwrap();
        assert_eq!(model.poll(clock.now()), ModelEvent::Chunk(b"b".to_vec()));
        assert_eq!(model.poll(clock.now()), ModelEvent::Finished);
        model.cancel();
        assert_eq!(model.poll(clock.now()), ModelEvent::Closed);
    }

    #[test]
    fn cancellation_and_transport_death_are_terminal() {
        let mut model = ScriptedModel::new(vec![Step::WaitUntil(99), Step::Finish]).unwrap();
        model.cancel();
        model.cancel();
        assert_eq!(model.poll(0), ModelEvent::Cancelled);
        assert_eq!(model.poll(100), ModelEvent::Closed);
        let mut model =
            ScriptedModel::new(vec![Step::Chunk(vec![255]), Step::TransportDeath]).unwrap();
        assert_eq!(model.poll(0), ModelEvent::Chunk(vec![255]));
        assert_eq!(model.poll(0), ModelEvent::TransportDied);
        assert_eq!(model.poll(0), ModelEvent::Closed);
    }

    #[test]
    fn rejects_invalid_and_oversized_scripts() {
        assert_eq!(
            ScriptedModel::new(vec![]).unwrap_err(),
            ScriptError::MissingTerminal
        );
        assert_eq!(
            ScriptedModel::new(vec![Step::Finish, Step::Finish]).unwrap_err(),
            ScriptError::EarlyTerminal
        );
        assert_eq!(
            ScriptedModel::new(vec![
                Step::Chunk(vec![0; MAX_SCRIPT_BYTES + 1]),
                Step::Finish
            ])
            .unwrap_err(),
            ScriptError::TooLarge
        );
        assert_eq!(
            ScriptedModel::new(vec![Step::WaitUntil(0); MAX_STEPS + 1]).unwrap_err(),
            ScriptError::TooLarge
        );
    }
}
