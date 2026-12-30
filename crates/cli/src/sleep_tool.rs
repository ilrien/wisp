//! Opt-in built-in `tool/sleep`: a durable, bounded timer wait
//! (`docs/design/sleep-tool-v0.md`).
//!
//! Disabled unless the user config enables `tools.builtins = sleep`
//! (eve parity: opt-in, never in the default loadout). The call runs
//! through the same catalog, hard-deny, approval, sandbox, and journal
//! paths as every host tool. When it parks, the session commits an
//! `eve/sleep-park-v0` journal fact carrying the wall-clock deadline
//! before waiting; on expiry or cancel the original call is dispatched
//! through the ordinary gate/journal with the elapsed outcome staged
//! for the executor arm. A session reopened after a process death
//! resumes an open park (expired ones settle immediately) and never
//! duplicates a call whose frames already reached the journal.

use provider::JVal;
#[cfg(test)]
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The optional built-in host tool shipped by this module.
pub(crate) const TOOL: &str = "tool/sleep";
/// The `tools.builtins` name that enables this capability.
pub(crate) const BUILTIN_NAME: &str = config::BUILTIN_SLEEP;
/// Provider-facing description; kept short because it rides every
/// request whenever the optional built-in is enabled.
pub(crate) const TOOL_DESCRIPTION: &str = "wait a bounded number of seconds; seconds is required and must be a positive integer no larger than the configured maximum; the turn parks until the deadline and resumes with the elapsed wait, status cancelled when interrupted, or unavailable when no park could be staged";
/// Poll slice for the system clock wait: bounded so a cancel lands
/// promptly while the wait never busy-spins.
const WAIT_STEP_MS: u64 = 50;

/// A validated `tool/sleep` call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SleepRequest {
    pub(crate) seconds: u64,
}

/// Parses and validates the tool's JSON arguments against the
/// configured maximum. Every failure is a named reason the model reads
/// as the call's failed result, and a refused call never parks.
pub(crate) fn parse_request(args: &[u8], max_seconds: u64) -> Result<SleepRequest, String> {
    let max_seconds = max_seconds.clamp(1, config::SLEEP_MAX_SECONDS_CEILING);
    let value =
        provider::parse_json(args).map_err(|_| "sleep requires a JSON object".to_string())?;
    let JVal::Obj(fields) = value else {
        return Err("sleep requires a JSON object".to_string());
    };
    for (key, _) in &fields {
        if key != "seconds" {
            return Err(format!("unknown field {key:?}"));
        }
    }
    let seconds = fields
        .iter()
        .rev()
        .find(|(key, _)| key == "seconds")
        .map(|(_, value)| value)
        .ok_or_else(|| "seconds is required".to_string())?;
    let seconds = seconds
        .as_u64()
        .ok_or_else(|| "seconds must be a positive integer".to_string())?;
    if seconds == 0 {
        return Err("seconds must be at least 1".to_string());
    }
    if seconds > max_seconds {
        return Err(format!(
            "seconds exceeds the configured maximum of {max_seconds}"
        ));
    }
    Ok(SleepRequest { seconds })
}

/// `{"status":"slept","requested_seconds":N,"elapsed_seconds":M}`.
pub(crate) fn slept_result(requested_seconds: u64, elapsed_seconds: u64) -> String {
    format!(
        "{{\"status\":\"slept\",\"requested_seconds\":{requested_seconds},\"elapsed_seconds\":{elapsed_seconds}}}"
    )
}

/// `{"status":"cancelled","requested_seconds":N,"elapsed_seconds":M}`.
pub(crate) fn cancelled_result(requested_seconds: u64, elapsed_seconds: u64) -> String {
    format!(
        "{{\"status\":\"cancelled\",\"requested_seconds\":{requested_seconds},\"elapsed_seconds\":{elapsed_seconds}}}"
    )
}

/// `{"status":"unavailable"}` when no park outcome was staged.
pub(crate) fn unavailable_result() -> String {
    "{\"status\":\"unavailable\"}".to_string()
}

/// What one settled sleep park hands the executor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SleepOutcome {
    Elapsed { elapsed_seconds: u64 },
    Cancelled { elapsed_seconds: u64 },
}

/// One durable park record: written to the journal before the wait
/// starts so a restart can resume the call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SleepPark {
    pub(crate) call: String,
    pub(crate) name: String,
    pub(crate) args: String,
    pub(crate) seconds: u64,
    pub(crate) parked_ms: u64,
    pub(crate) deadline_ms: u64,
    pub(crate) approved: bool,
}

impl SleepPark {
    pub(crate) fn encode(&self) -> String {
        format!(
            "{{\"call\":{},\"name\":{},\"args\":{},\"seconds\":{},\"parked_ms\":{},\"deadline_ms\":{},\"approved\":{}}}",
            provider::esc(&self.call),
            provider::esc(&self.name),
            provider::esc(&self.args),
            self.seconds,
            self.parked_ms,
            self.deadline_ms,
            if self.approved { "true" } else { "false" }
        )
    }

    pub(crate) fn parse(body: &str) -> Option<Self> {
        let value = provider::parse_json(body.as_bytes()).ok()?;
        let approved = match value.get("approved")? {
            JVal::Bool(flag) => *flag,
            _ => return None,
        };
        Some(Self {
            call: value.get("call")?.as_str()?.to_string(),
            name: value.get("name")?.as_str()?.to_string(),
            args: value.get("args")?.as_str()?.to_string(),
            seconds: value.get("seconds")?.as_u64()?,
            parked_ms: value.get("parked_ms")?.as_u64()?,
            deadline_ms: value.get("deadline_ms")?.as_u64()?,
            approved,
        })
    }
}

/// One durable settle record: written after the parked call is
/// dispatched so the park and the call frames dedupe a reopen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SleepSettle {
    pub(crate) call: String,
    pub(crate) outcome: SleepOutcome,
}

impl SleepSettle {
    pub(crate) fn encode(&self) -> String {
        let (word, elapsed_seconds) = match self.outcome {
            SleepOutcome::Elapsed { elapsed_seconds } => ("elapsed", elapsed_seconds),
            SleepOutcome::Cancelled { elapsed_seconds } => ("cancelled", elapsed_seconds),
        };
        format!(
            "{{\"call\":{},\"outcome\":{},\"elapsed_seconds\":{elapsed_seconds}}}",
            provider::esc(&self.call),
            provider::esc(word)
        )
    }

    pub(crate) fn parse(body: &str) -> Option<Self> {
        let value = provider::parse_json(body.as_bytes()).ok()?;
        let call = value.get("call")?.as_str()?.to_string();
        let elapsed_seconds = value.get("elapsed_seconds")?.as_u64()?;
        let outcome = match value.get("outcome")?.as_str()? {
            "elapsed" => SleepOutcome::Elapsed { elapsed_seconds },
            "cancelled" => SleepOutcome::Cancelled { elapsed_seconds },
            _ => return None,
        };
        Some(Self { call, outcome })
    }
}

/// How one clock wait ended. `Abandoned` is only produced by the test
/// clock to simulate a process death mid-wait; the shipped clock never
/// returns it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SleepWait {
    Elapsed,
    Cancelled,
    Abandoned,
}

/// The clock seam: the park never reads the wall clock directly, so
/// tests drive it deterministically.
pub(crate) trait SleepClock {
    fn now_ms(&self) -> u64;
    /// Waits until `deadline_ms`, the cancel probe says stop, or the
    /// wait is abandoned (test seam only).
    fn wait_until(&self, deadline_ms: u64, cancelled: &mut dyn FnMut() -> bool) -> SleepWait;
}

/// Unix milliseconds from the system clock.
pub(crate) fn system_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

/// The shipped clock: wall time in bounded sleep slices so a cancel
/// lands promptly without busy-spinning.
#[derive(Debug, Default)]
pub(crate) struct SystemSleepClock;

impl SleepClock for SystemSleepClock {
    fn now_ms(&self) -> u64 {
        system_now_ms()
    }

    fn wait_until(&self, deadline_ms: u64, cancelled: &mut dyn FnMut() -> bool) -> SleepWait {
        loop {
            if cancelled() {
                return SleepWait::Cancelled;
            }
            let now = system_now_ms();
            if now >= deadline_ms {
                return SleepWait::Elapsed;
            }
            let remaining = deadline_ms - now;
            std::thread::sleep(Duration::from_millis(remaining.clamp(1, WAIT_STEP_MS)));
        }
    }
}

#[cfg(test)]
struct ManualSleepState {
    now_ms: u64,
    abandon: bool,
}

/// The test clock: holds milliseconds, advances only when told, and
/// wakes a waiting park on a condvar. Cloneable so a test thread can
/// advance the shared clock while the session waits.
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct ManualSleepClock {
    inner: Arc<(Mutex<ManualSleepState>, Condvar)>,
}

#[cfg(test)]
impl ManualSleepClock {
    pub(crate) fn new(now_ms: u64) -> Self {
        Self {
            inner: Arc::new((
                Mutex::new(ManualSleepState {
                    now_ms,
                    abandon: false,
                }),
                Condvar::new(),
            )),
        }
    }

    pub(crate) fn advance(&self, millis: u64) {
        let (lock, cv) = &*self.inner;
        let mut state = lock.lock().expect("manual sleep clock lock");
        state.now_ms = state.now_ms.saturating_add(millis);
        cv.notify_all();
    }

    /// Simulates a process death mid-wait: the next wait returns
    /// `Abandoned` without settling, leaving the journaled park open.
    pub(crate) fn abandon(&self) {
        let (lock, cv) = &*self.inner;
        let mut state = lock.lock().expect("manual sleep clock lock");
        state.abandon = true;
        cv.notify_all();
    }
}

#[cfg(test)]
impl SleepClock for ManualSleepClock {
    fn now_ms(&self) -> u64 {
        let (lock, _) = &*self.inner;
        lock.lock().expect("manual sleep clock lock").now_ms
    }

    fn wait_until(&self, deadline_ms: u64, cancelled: &mut dyn FnMut() -> bool) -> SleepWait {
        loop {
            if cancelled() {
                return SleepWait::Cancelled;
            }
            let (lock, cv) = &*self.inner;
            let state = lock.lock().expect("manual sleep clock lock");
            if state.abandon {
                return SleepWait::Abandoned;
            }
            if state.now_ms >= deadline_ms {
                return SleepWait::Elapsed;
            }
            let _ = cv.wait_timeout(state, Duration::from_millis(5));
        }
    }
}

/// Replays the session journal for open timer parks: a park fact with
/// no settle fact and a call id that never reached the call frames
/// (admitted or settled), in journal order.
pub(crate) fn open_parks(root: &std::path::Path, session: &corelib::SessionId) -> Vec<SleepPark> {
    use std::collections::BTreeSet;
    let mut parks: Vec<SleepPark> = Vec::new();
    let mut settled: BTreeSet<String> = BTreeSet::new();
    let mut dispatched: BTreeSet<String> = BTreeSet::new();
    let segments = root.join("segments");
    let _ = corelib::segments::replay_session_dir(&segments, session, |item| {
        let corelib::journal::ReplayItem::Record(record) = item else {
            return true;
        };
        let event = record.event();
        match event.kind {
            corelib::EventKind::CallAdmitted | corelib::EventKind::CallSettled => {
                if let Some(call) = event.call.as_ref() {
                    dispatched.insert(call.as_str().to_string());
                }
            }
            corelib::EventKind::Custom => {
                let text = String::from_utf8_lossy(&event.payload);
                if let Some(body) = text
                    .strip_prefix(looplib::SLEEP_PARK_SCHEMA)
                    .and_then(|body| body.strip_prefix('\n'))
                {
                    if let Some(park) = SleepPark::parse(body) {
                        parks.push(park);
                    }
                } else if let Some(body) = text
                    .strip_prefix(looplib::SLEEP_SETTLE_SCHEMA)
                    .and_then(|body| body.strip_prefix('\n'))
                {
                    if let Some(settle) = SleepSettle::parse(body) {
                        settled.insert(settle.call);
                    }
                }
            }
            _ => {}
        }
        true
    });
    parks
        .into_iter()
        .filter(|park| !settled.contains(&park.call) && !dispatched.contains(&park.call))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_request_bounds_the_wait() {
        let ok = parse_request(br#"{"seconds":5}"#, 300).expect("valid");
        assert_eq!(ok.seconds, 5);
        for (args, needle) in [
            (br#"{"seconds":0}"#.as_slice(), "at least 1"),
            (
                br#"{"seconds":301}"#.as_slice(),
                "configured maximum of 300",
            ),
            (br#"{"seconds":-3}"#.as_slice(), "positive integer"),
            (br#"{"seconds":1.5}"#.as_slice(), "JSON object"),
            (br#"{"seconds":"5"}"#.as_slice(), "positive integer"),
            (br#"{"seconds":5,"extra":true}"#.as_slice(), "unknown field"),
            (br#"{}"#.as_slice(), "seconds is required"),
            (b"[]".as_slice(), "JSON object"),
        ] {
            let error = parse_request(args, 300).expect_err("refused");
            assert!(error.contains(needle), "{error} did not name {needle}");
        }
    }

    #[test]
    fn park_and_settle_records_round_trip() {
        let park = SleepPark {
            call: "call-1".to_string(),
            name: TOOL.to_string(),
            args: r#"{"seconds":5}"#.to_string(),
            seconds: 5,
            parked_ms: 1000,
            deadline_ms: 6000,
            approved: true,
        };
        assert_eq!(SleepPark::parse(&park.encode()), Some(park));
        let elapsed = SleepSettle {
            call: "call-1".to_string(),
            outcome: SleepOutcome::Elapsed { elapsed_seconds: 5 },
        };
        assert_eq!(SleepSettle::parse(&elapsed.encode()), Some(elapsed));
        let cancelled = SleepSettle {
            call: "call-1".to_string(),
            outcome: SleepOutcome::Cancelled { elapsed_seconds: 2 },
        };
        assert_eq!(SleepSettle::parse(&cancelled.encode()), Some(cancelled));
    }

    #[test]
    fn manual_clock_waits_until_advanced_or_cancelled() {
        let clock = ManualSleepClock::new(1000);
        assert_eq!(clock.now_ms(), 1000);
        clock.advance(500);
        assert_eq!(clock.now_ms(), 1500);
        let mut never = || false;
        assert_eq!(clock.wait_until(1500, &mut never), SleepWait::Elapsed);
        let mut cancel_now = || true;
        assert_eq!(
            clock.wait_until(9000, &mut cancel_now),
            SleepWait::Cancelled
        );
        clock.abandon();
        assert_eq!(clock.wait_until(9000, &mut never), SleepWait::Abandoned);
    }
}
