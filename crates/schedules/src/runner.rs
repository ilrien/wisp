//! The runner loop, the clock seam, and defer-once overlap
//! (`docs/design/schedules-v0.md`).
//!
//! The runner is a single loop: it computes the due set from the clock,
//! fires one fire at a time, and journals every transition before it is
//! visible. Overlap is defer-once: while a handler executes, minutes that
//! come due defer into one pending fire, and later minutes coalesce into
//! it.

use crate::file::{Schedule, ScheduleSet};
use crate::journal::{Fire, FireOutcome, FireRecord};

/// A UTC minute, precision to the minute.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct UtcMinute(pub u64);

impl UtcMinute {
    pub fn from_parts(year: i64, month: u32, day: u32, hour: u32, minute: u32) -> Self {
        let days = crate::cron::days_from_civil(year, month, day);
        Self((days as u64) * 1440 + (hour as u64) * 60 + minute as u64)
    }

    pub fn minute(self) -> u64 {
        self.0
    }
}

/// Renders a UTC minute as `YYYY-MM-DDThh:mmZ`.
pub fn format_minute(minute: UtcMinute) -> String {
    let (y, m, d, hh, mm) = crate::cron::civil_from_minute(minute.0);
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}Z")
}

/// Parses a canonical UTC minute `YYYY-MM-DDThh:mmZ`, validating the
/// civil date and time by round-tripping the rendered form.
pub fn parse_minute(text: &str) -> Option<UtcMinute> {
    let bytes = text.as_bytes();
    if bytes.len() != 17 {
        return None;
    }
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b'Z'
    {
        return None;
    }
    let year: i64 = text[0..4].parse().ok()?;
    let month: u32 = text[5..7].parse().ok()?;
    let day: u32 = text[8..10].parse().ok()?;
    let hour: u32 = text[11..13].parse().ok()?;
    let minute: u32 = text[14..16].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 {
        return None;
    }
    let parsed = UtcMinute::from_parts(year, month, day, hour, minute);
    if format_minute(parsed) != text {
        return None;
    }
    Some(parsed)
}

/// The clock seam: the runner never reads the wall clock directly.
pub trait Clock {
    fn now(&self) -> UtcMinute;
}

/// The system clock.
#[derive(Debug)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> UtcMinute {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        UtcMinute(secs / 60)
    }
}

/// The test clock: holds a minute, advances only when told.
#[derive(Debug, Clone)]
pub struct ManualClock {
    minute: std::cell::Cell<UtcMinute>,
}

impl ManualClock {
    pub fn new(minute: UtcMinute) -> Self {
        Self {
            minute: std::cell::Cell::new(minute),
        }
    }

    pub fn set(&self, minute: UtcMinute) {
        self.minute.set(minute);
    }

    pub fn advance(&self, minutes: u64) {
        self.minute.set(UtcMinute(self.minute.get().0 + minutes));
    }
}

impl Clock for ManualClock {
    fn now(&self) -> UtcMinute {
        self.minute.get()
    }
}

/// What one fire's handler returned on success.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FireDone {
    pub summary: String,
    pub bytes: u64,
}

/// The host's half of a fire: send the schedule's body as one turn.
pub trait FireHandler {
    fn fire(&mut self, schedule: &Schedule, fire: &Fire) -> Result<FireDone, String>;
    fn cursor(&self) -> Option<u64> {
        None
    }
}

/// The runner: one loop, one fire at a time.
pub struct Runner<'a> {
    sets: ScheduleSet,
    records: Vec<FireRecord>,
    clock: &'a dyn Clock,
    handler: &'a mut dyn FireHandler,
    journal: crate::journal::FireJournal,
}

impl core::fmt::Debug for Runner<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Runner")
            .field("sets", &self.sets)
            .field("records", &self.records)
            .finish_non_exhaustive()
    }
}

impl<'a> Runner<'a> {
    pub fn new(
        sets: ScheduleSet,
        records: Vec<FireRecord>,
        clock: &'a dyn Clock,
        handler: &'a mut dyn FireHandler,
        journal: crate::journal::FireJournal,
    ) -> Self {
        Self {
            sets,
            records,
            clock,
            handler,
            journal,
        }
    }

    /// The facts this runner has seen or journaled.
    pub fn records(&self) -> &[FireRecord] {
        &self.records
    }

    fn has_terminal(&self, name: &str, minute: &str) -> bool {
        self.records.iter().any(|record| match record {
            FireRecord::FireSettled {
                name: n, minute: m, ..
            } => n.as_str() == name && m.as_str() == minute,
            _ => false,
        })
    }

    fn has_started(&self, name: &str, minute: &str) -> bool {
        self.records.iter().any(|record| match record {
            FireRecord::FireStarted {
                name: n, minute: m, ..
            } => n.as_str() == name && m.as_str() == minute,
            _ => false,
        })
    }

    fn schedule_of(&self, name: &str) -> Option<&Schedule> {
        self.sets.by_name(name)
    }

    /// Every fire whose schedule matches at `now`, due, and without a
    /// terminal fact yet.
    pub fn due_fires(&self, now: UtcMinute) -> Vec<Fire> {
        let text = format_minute(now);
        let mut out = Vec::new();
        for schedule in &self.sets.schedules {
            if !schedule.enabled {
                continue;
            }
            if schedule.cron.matches(now.minute()) {
                let fire = Fire::new(schedule.name.clone(), text.clone());
                if !self.has_terminal(&fire.name, &fire.minute)
                    && !self.has_coalesced(&fire.name, &fire.minute)
                {
                    out.push(fire);
                }
            }
        }
        out.sort();
        out
    }

    /// Settles every started fire without a terminal as `unknown`.
    /// Returns the fires it settled.
    fn settle_interrupted(&mut self) -> Vec<Fire> {
        let mut settled = Vec::new();
        loop {
            let mut open: Option<Fire> = None;
            for record in &self.records {
                if let FireRecord::FireStarted { name, minute, .. } = record {
                    if !self.has_terminal(name, minute) {
                        open = Some(Fire::new(name.clone(), minute.clone()));
                        break;
                    }
                }
            }
            let Some(fire) = open else {
                break;
            };
            let reason = "process exited before the fire settled".to_string();
            let _ = self.journal.append(&FireRecord::FireSettled {
                name: fire.name.clone(),
                minute: fire.minute.clone(),
                outcome: FireOutcome::Unknown,
                reason: reason.clone(),
                bytes: 0,
                to: None,
            });
            self.records.push(FireRecord::FireSettled {
                name: fire.name.clone(),
                minute: fire.minute.clone(),
                outcome: FireOutcome::Unknown,
                reason,
                bytes: 0,
                to: None,
            });
            settled.push(fire);
        }
        settled
    }

    /// Runs one fire end to end: due, started, handler, terminal, then
    /// defer-once for the minutes the handler run passed.
    fn execute(&mut self, fire: &Fire) -> FireOutcome {
        let schedule = match self.schedule_of(&fire.name) {
            Some(schedule) => schedule.clone(),
            None => return FireOutcome::Unknown,
        };
        if !self.has_due(fire) {
            let _ = self.journal.append(&FireRecord::FireDue {
                name: fire.name.clone(),
                minute: fire.minute.clone(),
            });
            self.records.push(FireRecord::FireDue {
                name: fire.name.clone(),
                minute: fire.minute.clone(),
            });
        }
        let from = self.handler.cursor();
        let _ = self.journal.append(&FireRecord::FireStarted {
            name: fire.name.clone(),
            minute: fire.minute.clone(),
            from,
        });
        self.records.push(FireRecord::FireStarted {
            name: fire.name.clone(),
            minute: fire.minute.clone(),
            from,
        });
        let before = self.clock.now();
        let done = self.handler.fire(&schedule, fire);
        let after = self.clock.now();
        let to = self.handler.cursor();
        let (outcome, reason, bytes) = match done {
            Ok(finished) => (FireOutcome::Completed, String::new(), finished.bytes),
            Err(text) => (FireOutcome::Failed, text, 0),
        };
        let reason = crate::journal::bound_reason(&reason);
        let _ = self.journal.append(&FireRecord::FireSettled {
            name: fire.name.clone(),
            minute: fire.minute.clone(),
            outcome,
            reason: reason.clone(),
            bytes,
            to,
        });
        self.records.push(FireRecord::FireSettled {
            name: fire.name.clone(),
            minute: fire.minute.clone(),
            outcome,
            reason,
            bytes,
            to,
        });
        self.defer_overlap(before, after, &fire.minute);
        outcome
    }

    /// Minutes that came due while the handler ran defer into one pending
    /// fire per schedule; later minutes coalesce into it.
    fn defer_overlap(&mut self, before: UtcMinute, after: UtcMinute, skip: &str) {
        let end = after.minute();
        for schedule in &self.sets.schedules {
            if !schedule.enabled {
                continue;
            }
            let mut due: Vec<Fire> = Vec::new();
            let mut probe = before.minute() + 1;
            while probe <= end {
                if schedule.cron.matches(probe) {
                    let minute = format_minute(UtcMinute(probe));
                    if minute != skip {
                        let fire = Fire::new(schedule.name.clone(), minute);
                        if !self.has_terminal(&fire.name, &fire.minute)
                            && !self.has_deferred(&fire)
                            && !self.has_coalesced(&fire.name, &fire.minute)
                            && !due.contains(&fire)
                        {
                            due.push(fire);
                        }
                    }
                }
                probe += 1;
            }
            due.sort();
            due.dedup();
            if due.is_empty() {
                continue;
            }
            let into = due[0].minute.clone();
            let _ = self.journal.append(&FireRecord::FireDeferred {
                name: due[0].name.clone(),
                minute: due[0].minute.clone(),
            });
            self.records.push(FireRecord::FireDeferred {
                name: due[0].name.clone(),
                minute: due[0].minute.clone(),
            });
            for fire in &due[1..] {
                let _ = self.journal.append(&FireRecord::FireCoalesced {
                    name: fire.name.clone(),
                    minute: fire.minute.clone(),
                    into: into.clone(),
                });
                self.records.push(FireRecord::FireCoalesced {
                    name: fire.name.clone(),
                    minute: fire.minute.clone(),
                    into: into.clone(),
                });
            }
        }
    }

    fn has_due(&self, fire: &Fire) -> bool {
        self.records.iter().any(|record| match record {
            FireRecord::FireDue { name, minute } => name == &fire.name && minute == &fire.minute,
            _ => false,
        })
    }

    fn has_coalesced(&self, name: &str, minute: &str) -> bool {
        self.records.iter().any(|record| match record {
            FireRecord::FireCoalesced {
                name: n, minute: m, ..
            } => n.as_str() == name && m.as_str() == minute,
            _ => false,
        })
    }

    fn has_deferred(&self, fire: &Fire) -> bool {
        self.records.iter().any(|record| match record {
            FireRecord::FireDeferred { name, minute } => {
                name == &fire.name && minute == &fire.minute
            }
            _ => false,
        })
    }

    /// A fire journaled due but never started: the handler never began.
    fn unstarted_due(&self) -> Option<Fire> {
        let mut best: Option<Fire> = None;
        for record in &self.records {
            if let FireRecord::FireDue { name, minute } = record {
                let fire = Fire::new(name.clone(), minute.clone());
                if self.has_started(&fire.name, &fire.minute) {
                    continue;
                }
                if self.has_terminal(&fire.name, &fire.minute) {
                    continue;
                }
                let better = match &best {
                    Some(current) => fire.minute < current.minute,
                    None => true,
                };
                if better {
                    best = Some(fire);
                }
            }
        }
        best
    }

    fn deferred_pending(&self) -> Option<Fire> {
        let mut best: Option<Fire> = None;
        for record in &self.records {
            if let FireRecord::FireDeferred { name, minute } = record {
                let fire = Fire::new(name.clone(), minute.clone());
                if self.has_terminal(&fire.name, &fire.minute) {
                    continue;
                }
                let better = match &best {
                    Some(current) => fire.minute < current.minute,
                    None => true,
                };
                if better {
                    best = Some(fire);
                }
            }
        }
        best
    }

    /// One pass: settle interrupted fires, run the pending deferred fire,
    /// or fire the next due minute. Returns what it did.
    pub fn tick(&mut self) -> bool {
        if !self.settle_interrupted().is_empty() {
            return true;
        }
        if let Some(unstarted) = self.unstarted_due() {
            self.execute(&unstarted);
            return true;
        }
        if let Some(deferred) = self.deferred_pending() {
            self.execute(&deferred);
            return true;
        }
        let now = self.clock.now();
        let due = self.due_fires(now);
        if due.is_empty() {
            return false;
        }
        let fire = due[0].clone();
        self.execute(&fire);
        true
    }
}
