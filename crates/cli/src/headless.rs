//! Headless outcome seam (RD-37).
//!
//! `wisp exec` settles one turn into a typed outcome
//! (`eve/final-result-v0`), validates an optional caller schema before
//! a successful exit, and reports bounded usage for the run's event
//! range. The JSON bytes, error strings, and exit-status mapping are
//! unchanged.

use crate::result_schema::ResultSchema;
use provider::JVal;
use std::path::Path;

/// The terminal outcome word a script reads from `eve/final-result-v0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExecOutcome {
    Completed,
    Partial,
    Failed,
    Cancelled,
}

impl ExecOutcome {
    /// The outcome's word in the final result object.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Partial => "partial",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Whether the run exits non-zero.
    pub(crate) const fn failed(self) -> bool {
        !matches!(self, Self::Completed)
    }
}

/// Raw turn facts that determine the headless outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TurnOutcomeFacts {
    pub(crate) turn_failed: bool,
    pub(crate) cancelled: bool,
    pub(crate) output_limited: bool,
    pub(crate) final_json: bool,
}

/// Resolves one exec turn into its typed outcome. A cancelled failed
/// turn is `cancelled`; a successful `final-json` turn whose provider
/// hit its output limit is `partial`; every other failure is `failed`;
/// only a clean turn is `completed`.
pub(crate) fn resolve_outcome(facts: TurnOutcomeFacts) -> ExecOutcome {
    let partial = facts.final_json && !facts.turn_failed && facts.output_limited;
    if facts.turn_failed && facts.cancelled {
        ExecOutcome::Cancelled
    } else if partial {
        ExecOutcome::Partial
    } else if facts.turn_failed || partial {
        ExecOutcome::Failed
    } else {
        ExecOutcome::Completed
    }
}

/// Validates a completed run's reply against the caller's schema. The
/// error text is the field-path diagnostic the CLI prints after its
/// `output schema validation failed:` prefix.
pub(crate) fn validate_output_schema(
    schema: &ResultSchema,
    reply: Option<&str>,
) -> Result<JVal, String> {
    match reply {
        None => Err("completed run has no reply".to_string()),
        Some(reply) => match provider::parse_json_floats(reply.as_bytes()) {
            Ok(value) => match schema.validate(&value) {
                Ok(()) => Ok(value),
                Err(errors) => Err(errors.join("; ")),
            },
            Err(error) => Err(format!("reply is not a JSON value ({error})")),
        },
    }
}

/// Everything one `eve/final-result-v0` object carries.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FinalResult<'a> {
    pub(crate) session_id: Option<&'a str>,
    pub(crate) demo: bool,
    pub(crate) outcome: &'a str,
    pub(crate) event_start: Option<u64>,
    pub(crate) event_end: Option<u64>,
    pub(crate) provider: Option<&'a str>,
    pub(crate) model: Option<&'a str>,
    pub(crate) reply: Option<&'a str>,
    pub(crate) error: Option<&'a str>,
    pub(crate) usage_json: &'a str,
    pub(crate) result_json: Option<&'a JVal>,
}

impl FinalResult<'_> {
    /// The session-scoped run id: the session plus the first event of
    /// the run's range, when the range is non-empty and the session is
    /// known.
    pub(crate) fn run_id(&self) -> Option<String> {
        self.event_end
            .filter(|end| *end > self.event_start.unwrap_or(0))
            .zip(self.session_id)
            .map(|(_, session)| format!("{session}:{}", self.event_start.unwrap_or(0) + 1))
    }

    /// Renders one single-line final result object.
    pub(crate) fn render(&self) -> String {
        let value = |value: Option<u64>| {
            value.map_or_else(|| "null".to_string(), |value| value.to_string())
        };
        let json_text = |text: Option<&str>| text.map_or_else(|| "null".to_string(), provider::esc);
        let run_id = self.run_id();
        let result_json = self
            .result_json
            .map_or_else(|| "null".to_string(), jval_json);
        format!(
            "{{\"schema\":\"eve/final-result-v0\",\"session_id\":{},\"run_id\":{},\"provider\":{},\"model\":{},\"demo\":{},\"outcome\":{},\"event_start\":{},\"event_end\":{},\"reply\":{},\"error\":{},\"result\":{},\"usage\":{}}}",
            json_text(self.session_id),
            json_text(run_id.as_deref()),
            json_text(self.provider),
            json_text(self.model),
            self.demo,
            provider::esc(self.outcome),
            value(self.event_start),
            value(self.event_end),
            json_text(self.reply),
            json_text(self.error),
            result_json,
            self.usage_json
        )
    }
}

fn jval_json(value: &JVal) -> String {
    use provider::JVal;
    match value {
        JVal::Null => "null".to_string(),
        JVal::Bool(flag) => flag.to_string(),
        JVal::Int(number) => number.to_string(),
        JVal::Float(number) if number.is_finite() => format!("{number}"),
        JVal::Float(_) => "null".to_string(),
        JVal::Str(text) => provider::esc(text),
        JVal::Arr(items) => {
            let joined: Vec<String> = items.iter().map(jval_json).collect();
            format!("[{}]", joined.join(","))
        }
        JVal::Obj(pairs) => {
            let joined: Vec<String> = pairs
                .iter()
                .map(|(key, item)| format!("{}:{}", provider::esc(key), jval_json(item)))
                .collect();
            format!("{{{}}}", joined.join(","))
        }
    }
}

/// Usage recorded inside one exec run's event range, as data for the
/// typed final result. Complete counters are facts; incomplete or
/// corrupt records make `complete` false and the total cost null.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunUsage {
    rounds: u64,
    reported_rounds: u64,
    incomplete_rounds: u64,
    skipped_corrupt: u64,
    prompt_tokens: u64,
    completion_tokens: u64,
    total_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
    unpriced_rounds: u64,
    priced_cost_usd_micro: u64,
}

impl RunUsage {
    pub(crate) fn empty() -> Self {
        Self {
            rounds: 0,
            reported_rounds: 0,
            incomplete_rounds: 0,
            skipped_corrupt: 0,
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            unpriced_rounds: 0,
            priced_cost_usd_micro: 0,
        }
    }

    pub(crate) fn complete(&self) -> bool {
        self.incomplete_rounds == 0 && self.skipped_corrupt == 0
    }

    pub(crate) fn cost_usd_micro(&self) -> Option<u64> {
        (self.complete() && self.unpriced_rounds == 0).then_some(self.priced_cost_usd_micro)
    }

    pub(crate) fn json(&self) -> String {
        let cost = match self.cost_usd_micro() {
            Some(micro) => micro.to_string(),
            None => "null".to_string(),
        };
        format!(
            "{{\"complete\":{},\"rounds\":{},\"reported_rounds\":{},\"incomplete_rounds\":{},\"skipped_corrupt\":{},\"prompt_tokens\":{},\"completion_tokens\":{},\"total_tokens\":{},\"cache_read_tokens\":{},\"cache_write_tokens\":{},\"unpriced_rounds\":{},\"cost_usd_micro\":{cost}}}",
            self.complete(),
            self.rounds,
            self.reported_rounds,
            self.incomplete_rounds,
            self.skipped_corrupt,
            self.prompt_tokens,
            self.completion_tokens,
            self.total_tokens,
            self.cache_read_tokens,
            self.cache_write_tokens,
            self.unpriced_rounds,
        )
    }
}

/// Sums usage frames within `(start, end]` of one session's journal,
/// behind the same bounded replay `wisp usage` uses. A corrupt frame
/// counts as incomplete, never as a silent zero.
pub(crate) fn summarize_run_usage(
    root: &Path,
    session: &str,
    start: Option<u64>,
    end: Option<u64>,
) -> RunUsage {
    let mut usage = RunUsage::empty();
    let Some(end) = end else {
        return usage;
    };
    let after = start.unwrap_or(0);
    if end <= after {
        return usage;
    }
    let Ok(session_id) = corelib::SessionId::new(session) else {
        usage.skipped_corrupt += 1;
        return usage;
    };
    let replay =
        corelib::segments::replay_session_dir(&root.join("segments"), &session_id, |item| {
            let corelib::journal::ReplayItem::Record(record) = item else {
                return true;
            };
            let sequence = record.event().sequence.get();
            if sequence <= after || sequence > end {
                return true;
            }
            if record.event().kind != corelib::EventKind::Usage {
                return true;
            }
            usage.rounds += 1;
            let payload = String::from_utf8_lossy(record.event().payload.as_slice());
            let Some(billed) = looplib::CallUsage::parse(&payload) else {
                usage.skipped_corrupt += 1;
                return true;
            };
            if !billed.reported {
                usage.incomplete_rounds += 1;
                return true;
            }
            usage.reported_rounds += 1;
            usage.prompt_tokens = usage.prompt_tokens.saturating_add(billed.prompt_tokens);
            usage.completion_tokens = usage
                .completion_tokens
                .saturating_add(billed.completion_tokens);
            usage.total_tokens = usage.total_tokens.saturating_add(billed.total_tokens);
            usage.cache_read_tokens = usage
                .cache_read_tokens
                .saturating_add(billed.cache_read_tokens);
            usage.cache_write_tokens = usage
                .cache_write_tokens
                .saturating_add(billed.cache_write_tokens);
            match billed.cost_usd_micro {
                Some(micro) => {
                    usage.priced_cost_usd_micro = usage.priced_cost_usd_micro.saturating_add(micro);
                }
                None => usage.unpriced_rounds += 1,
            }
            true
        });
    if replay.is_err() {
        usage.skipped_corrupt += 1;
    }
    usage
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(
        turn_failed: bool,
        cancelled: bool,
        output_limited: bool,
        final_json: bool,
    ) -> TurnOutcomeFacts {
        TurnOutcomeFacts {
            turn_failed,
            cancelled,
            output_limited,
            final_json,
        }
    }

    #[test]
    fn outcome_matrix_maps_turn_facts_to_the_final_result_word() {
        assert_eq!(
            resolve_outcome(facts(false, false, false, false)),
            ExecOutcome::Completed
        );
        assert_eq!(
            resolve_outcome(facts(false, false, false, true)),
            ExecOutcome::Completed
        );
        assert_eq!(
            resolve_outcome(facts(true, false, false, false)),
            ExecOutcome::Failed
        );
        assert_eq!(
            resolve_outcome(facts(true, true, false, false)),
            ExecOutcome::Cancelled
        );
        assert_eq!(
            resolve_outcome(facts(true, true, true, true)),
            ExecOutcome::Cancelled
        );
        assert_eq!(
            resolve_outcome(facts(false, false, true, true)),
            ExecOutcome::Partial
        );
        // An output limit only has a partial outcome in final-json mode.
        assert_eq!(
            resolve_outcome(facts(false, false, true, false)),
            ExecOutcome::Completed
        );
        // A failed turn that also saw its limit stays failed, not partial.
        assert_eq!(
            resolve_outcome(facts(true, false, true, true)),
            ExecOutcome::Failed
        );
        assert!(!ExecOutcome::Completed.failed());
        assert!(ExecOutcome::Partial.failed());
        assert!(ExecOutcome::Failed.failed());
        assert!(ExecOutcome::Cancelled.failed());
        assert_eq!(ExecOutcome::Completed.as_str(), "completed");
        assert_eq!(ExecOutcome::Partial.as_str(), "partial");
        assert_eq!(ExecOutcome::Failed.as_str(), "failed");
        assert_eq!(ExecOutcome::Cancelled.as_str(), "cancelled");
    }

    #[test]
    fn final_result_renders_completed_payload_with_derived_run_id() {
        let result = FinalResult {
            session_id: Some("chat"),
            demo: false,
            outcome: "completed",
            event_start: Some(2),
            event_end: Some(5),
            provider: Some("openai"),
            model: Some("gpt-4o"),
            reply: Some("hello \"world\""),
            error: None,
            usage_json: "{\"complete\":true}",
            result_json: None,
        };
        assert_eq!(result.run_id().as_deref(), Some("chat:3"));
        assert_eq!(
            result.render(),
            r#"{"schema":"eve/final-result-v0","session_id":"chat","run_id":"chat:3","provider":"openai","model":"gpt-4o","demo":false,"outcome":"completed","event_start":2,"event_end":5,"reply":"hello \"world\"","error":null,"result":null,"usage":{"complete":true}}"#
        );
    }

    #[test]
    fn final_result_nulls_absent_fields_and_derives_run_id_rules() {
        let failed = FinalResult {
            session_id: None,
            demo: true,
            outcome: "failed",
            event_start: None,
            event_end: None,
            provider: None,
            model: None,
            reply: None,
            error: Some("boom"),
            usage_json: "{}",
            result_json: None,
        };
        assert_eq!(failed.run_id(), None);
        assert_eq!(
            failed.render(),
            r#"{"schema":"eve/final-result-v0","session_id":null,"run_id":null,"provider":null,"model":null,"demo":true,"outcome":"failed","event_start":null,"event_end":null,"reply":null,"error":"boom","result":null,"usage":{}}"#
        );

        let equal_range = FinalResult {
            session_id: Some("s"),
            event_start: Some(5),
            event_end: Some(5),
            ..failed
        };
        assert_eq!(equal_range.run_id(), None);
        let from_start = FinalResult {
            session_id: Some("s"),
            event_start: None,
            event_end: Some(1),
            ..failed
        };
        assert_eq!(from_start.run_id().as_deref(), Some("s:1"));

        let value = JVal::Obj(vec![
            ("ok".to_string(), JVal::Bool(true)),
            ("n".to_string(), JVal::Int(3)),
        ]);
        let with_result = FinalResult {
            session_id: Some("s"),
            event_start: Some(2),
            event_end: Some(5),
            result_json: Some(&value),
            ..failed
        };
        assert!(with_result
            .render()
            .contains(r#""result":{"ok":true,"n":3}"#));
    }

    #[test]
    fn output_schema_validation_accepts_matches_and_reports_diagnostics() {
        let scratch = std::env::temp_dir().join(format!(
            "wisp-headless-schema-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&scratch).expect("scratch");
        let path = scratch.join("schema.json");
        std::fs::write(
            &path,
            r#"{"type":"object","required":["ok"],"properties":{"ok":{"type":"boolean"}},"additionalProperties":false}"#,
        )
        .expect("schema writes");
        let schema = ResultSchema::load(&path).expect("schema loads");
        let valid = validate_output_schema(&schema, Some(r#"{"ok":true}"#)).expect("valid");
        assert_eq!(jval_json(&valid), r#"{"ok":true}"#);
        assert_eq!(
            validate_output_schema(&schema, None),
            Err("completed run has no reply".to_string())
        );
        let mismatch =
            validate_output_schema(&schema, Some(r#"{"ok":1}"#)).expect_err("wrong type rejected");
        assert!(
            mismatch.contains("$.ok: expected boolean, got integer"),
            "{mismatch}"
        );
        let missing = validate_output_schema(&schema, Some("{}")).expect_err("required rejected");
        assert!(
            missing.contains("missing required property \"ok\""),
            "{missing}"
        );
        let not_json =
            validate_output_schema(&schema, Some("hello")).expect_err("non-json rejected");
        assert!(
            not_json.starts_with("reply is not a JSON value ("),
            "{not_json}"
        );
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn run_usage_marks_incomplete_and_unpriced_as_null_cost() {
        let empty = RunUsage::empty();
        assert!(empty.complete());
        assert_eq!(empty.cost_usd_micro(), Some(0));
        assert!(empty.json().contains("\"complete\":true"));
        assert!(empty.json().contains("\"cost_usd_micro\":0"));

        let mut unpriced = RunUsage::empty();
        unpriced.rounds = 1;
        unpriced.reported_rounds = 1;
        unpriced.unpriced_rounds = 1;
        unpriced.priced_cost_usd_micro = 123;
        assert!(unpriced.complete());
        assert_eq!(unpriced.cost_usd_micro(), None);
        let json = unpriced.json();
        assert!(json.contains("\"complete\":true"), "{json}");
        assert!(json.contains("\"unpriced_rounds\":1"), "{json}");
        assert!(json.contains("\"cost_usd_micro\":null"), "{json}");

        let mut incomplete = unpriced.clone();
        incomplete.incomplete_rounds = 1;
        assert!(!incomplete.complete());
        assert_eq!(incomplete.cost_usd_micro(), None);
        assert!(incomplete.json().contains("\"complete\":false"));
    }

    #[test]
    fn summarize_run_usage_filters_the_event_range_and_flags_corrupt_frames() {
        let scratch = std::env::temp_dir().join(format!(
            "wisp-headless-usage-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        let segments = scratch.join("segments");
        std::fs::create_dir_all(&segments).expect("segments");
        let session = corelib::SessionId::new("chat").expect("session id");
        let branch = corelib::BranchId::new("b").expect("branch");
        let reported = looplib::CallUsage {
            model: "m".to_string(),
            via: None,
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 15,
            cache_read_tokens: 2,
            cache_write_tokens: 3,
            cost_usd_micro: Some(100),
            latency_ms: 4,
            attempts: 1,
            pricing_version: 1,
            reported: true,
        };
        {
            let (mut writer, _notice) =
                corelib::segments::LockedSegmentWriter::create_or_recover_with_quota(
                    &segments,
                    session.clone(),
                    corelib::writer::WriteMode::Strict,
                    corelib::segments::SegmentConfig {
                        max_segment_bytes: 1 << 20,
                    },
                    corelib::quota::QuotaConfig {
                        budget_bytes: 1 << 26,
                    },
                )
                .expect("writer opens");
            let mut seq = 0u64;
            let mut append = |kind: corelib::EventKind, payload: Vec<u8>| {
                seq += 1;
                let event = corelib::EventEnvelope {
                    session: session.clone(),
                    branch: branch.clone(),
                    sequence: corelib::Sequence::new(seq).expect("sequence"),
                    parent: if seq == 1 {
                        None
                    } else {
                        Some(corelib::Sequence::new(seq - 1).expect("sequence"))
                    },
                    kind,
                    call: None,
                    plugin: None,
                    schema: corelib::SchemaVersion::V0,
                    payload,
                };
                writer
                    .append(&corelib::encode_envelope(&event).into_bytes())
                    .expect("frame appends");
            };
            append(corelib::EventKind::Usage, reported.encode().into_bytes());
            let unreported = looplib::CallUsage {
                reported: false,
                ..reported.clone()
            };
            append(corelib::EventKind::Usage, unreported.encode().into_bytes());
            append(corelib::EventKind::Usage, b"not a usage record".to_vec());
            writer.commit().expect("commit");
        }

        let all = summarize_run_usage(&scratch, "chat", Some(0), Some(3));
        assert_eq!(all.rounds, 3);
        assert_eq!(all.reported_rounds, 1);
        assert_eq!(all.incomplete_rounds, 1);
        assert_eq!(all.skipped_corrupt, 1);
        assert_eq!(all.prompt_tokens, 10);
        assert_eq!(all.completion_tokens, 5);
        assert_eq!(all.total_tokens, 15);
        assert_eq!(all.cache_read_tokens, 2);
        assert_eq!(all.cache_write_tokens, 3);
        assert_eq!(all.priced_cost_usd_micro, 100);
        assert!(!all.complete());
        assert_eq!(all.cost_usd_micro(), None);

        let tail = summarize_run_usage(&scratch, "chat", Some(1), Some(3));
        assert_eq!(tail.rounds, 2);
        assert_eq!(tail.reported_rounds, 0);
        assert_eq!(tail.incomplete_rounds, 1);
        assert_eq!(tail.skipped_corrupt, 1);

        let empty_range = summarize_run_usage(&scratch, "chat", Some(3), Some(3));
        assert_eq!(empty_range, RunUsage::empty());
        let _ = std::fs::remove_dir_all(&scratch);
    }
}
