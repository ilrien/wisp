//! Host wiring for opt-in OTel trace export
//! (`docs/design/otel-instrumentation-v0.md`).
//!
//! The recorder reads `OTEL_*` once per process; with no endpoint set it
//! records nothing and opens no socket. Exports go through the existing
//! channel HTTP transport (std TCP + rustls, bounded deadline). A failed
//! export is counted and dropped, never surfaced into a turn outcome.

use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use channels::http::{Header, HttpTransport};
use observe::otel::{ExportStats, Fact, MemoryOp, Poster, Recorder};

use crate::channel_http::RealHttpTransport;

/// Current Unix epoch nanoseconds for span timestamps.
pub(crate) fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0)
}

struct HttpPoster {
    transport: RealHttpTransport,
}

impl Poster for HttpPoster {
    fn post(
        &self,
        endpoint: &str,
        headers: &[(String, String)],
        body: &str,
    ) -> Result<u16, String> {
        let headers: Vec<Header> = headers
            .iter()
            .map(|(name, value)| Header::new(name, value.clone()))
            .collect();
        let response = self.transport.post_json(endpoint, &headers, body)?;
        Ok(response.status)
    }
}

struct Runtime {
    recorder: Recorder,
    poster: HttpPoster,
}

fn runtime() -> &'static Mutex<Runtime> {
    static RUNTIME: OnceLock<Mutex<Runtime>> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        Mutex::new(Runtime {
            recorder: Recorder::from_env(),
            poster: HttpPoster {
                transport: RealHttpTransport::new(),
            },
        })
    })
}

/// Whether the process has OTLP trace export enabled.
pub(crate) fn enabled() -> bool {
    match runtime().lock() {
        Ok(guard) => guard.recorder.is_enabled(),
        Err(_) => false,
    }
}

/// Records one hooks-v1 lifecycle fact. `session_finished` closes the
/// session span and flushes the session's pending spans.
pub(crate) fn fact(name: &str, session: &str, channel: Option<&str>, fields: &[(String, String)]) {
    let Ok(mut guard) = runtime().lock() else {
        return;
    };
    let recorded = Fact {
        name,
        session,
        channel,
        fields,
    };
    guard.recorder.on_fact(&recorded, now_ns());
    if name == "session_finished" {
        let Runtime { recorder, poster } = &mut *guard;
        let _ = recorder.export(poster);
    }
}

/// Records one memory receipt operation as a point span.
pub(crate) fn memory(session: &str, phase: &str, slot: Option<&str>, outcome: &str) {
    let Ok(mut guard) = runtime().lock() else {
        return;
    };
    let op = MemoryOp {
        session,
        phase,
        slot,
        outcome,
    };
    guard.recorder.on_memory(&op, now_ns());
}

/// Flushes any pending spans (a no-op when disabled or empty).
pub(crate) fn flush() -> ExportStats {
    let Ok(mut guard) = runtime().lock() else {
        return ExportStats::default();
    };
    let Runtime { recorder, poster } = &mut *guard;
    recorder.export(poster)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn now_ns_is_after_the_epoch() {
        assert!(now_ns() > 1_600_000_000_000_000_000);
    }
}
