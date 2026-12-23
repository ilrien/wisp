//! Recent prompt turns, reduced from journal facts only. Approval records
//! have no call id, so retain sequence rather than guessing a join.
use super::{json_string as quote, poll_session, Failure, Host, Params};
use corelib::{journal::ReplayItem, EventEnvelope, EventKind};
use looplib::{RunFact, SessionPhase};
use std::collections::VecDeque;

const TURNS: usize = 16;
const FACT_BYTES: usize = 48 * 1024;
/// The kinds a caller may filter on. Anything else is a client bug, not an
/// empty result, so it is refused rather than silently matching nothing.
const KINDS: [&str; 5] = ["tool", "settled", "approval", "edit", "provider"];
const TEXT_LIMIT: usize = 120;

/// What the caller asked to see inside each turn.
///
/// Text matches the fact's own fields and never its sequence number: typing
/// `12` must not select every twelfth frame. Matching happens after the
/// session is resolved, so a filter cannot widen the scope past the selected
/// project, chat and session.
#[derive(Default)]
struct Filter {
    kind: Option<&'static str>,
    text: String,
}

impl Filter {
    fn parse(params: &Params) -> Result<Self, Failure> {
        let kind = match params.get("kind").map(String::as_str) {
            None | Some("" | "all") => None,
            Some(k) => Some(*KINDS.iter().find(|known| **known == k).ok_or(KIND)?),
        };
        let text = params.get("text").map_or("", String::as_str).trim();
        if text.chars().count() > TEXT_LIMIT {
            return Err((400, "Trace filter text too long"));
        }
        Ok(Self {
            kind,
            text: text.to_lowercase(),
        })
    }

    fn active(&self) -> bool {
        self.kind.is_some() || !self.text.is_empty()
    }

    fn keeps(&self, kind: &str, fields: &str) -> bool {
        if self.kind.is_some_and(|wanted| wanted != kind) {
            return false;
        }
        self.text.is_empty() || fields.to_lowercase().contains(&self.text)
    }

    fn json(&self) -> String {
        let kind = self.kind.map_or_else(|| "null".to_string(), quote);
        format!(
            r#","filter":{{"kind":{},"text":{}}},"filtered":{}"#,
            kind,
            quote(&self.text),
            self.active()
        )
    }
}

const KIND: Failure = (400, "Unknown trace kind");

struct Turn {
    sequence: u64,
    prompt: String,
    outcome: Option<SessionPhase>,
    facts: Vec<String>,
    bytes: usize,
    truncated: bool,
    matched: usize,
    hidden: usize,
}

impl Turn {
    fn push(&mut self, sequence: u64, kind: &str, fields: String, filter: &Filter) {
        if filter.active() && !filter.keeps(kind, &fields) {
            self.hidden += 1;
            return;
        }
        self.matched += 1;
        let fact = format!(r#"{{"sequence":{sequence},{fields}}}"#);
        if self.bytes + fact.len() > FACT_BYTES || self.facts.len() >= 128 {
            self.truncated = true;
            return;
        }
        self.bytes += fact.len();
        self.facts.push(fact);
    }

    fn json(self) -> String {
        let outcome = self
            .outcome
            .map_or_else(|| "null".into(), |p| quote(p.tag()));
        format!(
            r#"{{"sequence":{},"prompt":{},"outcome":{outcome},"facts":[{}],"matched":{},"hidden":{},"truncated":{}}}"#,
            self.sequence,
            quote(&self.prompt),
            self.facts.join(","),
            self.matched,
            self.hidden,
            self.truncated
        )
    }
}

fn custom(event: &EventEnvelope) -> Option<(&str, &str)> {
    if event.kind != EventKind::Custom || event.plugin.as_ref()?.as_str() != looplib::LOOP_PLUGIN {
        return None;
    }
    std::str::from_utf8(&event.payload).ok()?.split_once('\n')
}

fn fact(event: &EventEnvelope) -> Option<(&'static str, String)> {
    if matches!(event.kind, EventKind::CallAdmitted | EventKind::CallSettled) {
        let call = quote(event.call.as_ref()?.as_str());
        let text = std::str::from_utf8(&event.payload).ok()?;
        if event.kind == EventKind::CallSettled {
            return Some((
                "settled",
                format!(
                    r#""kind":"settled","call":{call},"outcome":{}"#,
                    quote(text)
                ),
            ));
        }
        let text = text.strip_prefix("tool=")?;
        let (tool, args) = text.split_once('\n').unwrap_or((text, ""));
        return Some((
            "tool",
            format!(
                r#""kind":"tool","call":{call},"tool":{},"arguments":{}"#,
                quote(tool),
                quote(args)
            ),
        ));
    }
    let (schema, body) = custom(event)?;
    match schema {
        looplib::TURN_PROVIDER_SCHEMA => {
            let data = provider::parse_json(body.as_bytes()).ok()?;
            Some((
                "provider",
                format!(
                    r#""kind":"provider","provider":{},"model":{}"#,
                    quote(data.get("provider")?.as_str()?),
                    quote(data.get("model")?.as_str()?)
                ),
            ))
        }
        looplib::RUN_FACT_SCHEMA => match RunFact::parse(body)? {
            RunFact::Approval {
                tool,
                scope,
                decision,
                detail,
            } => Some((
                "approval",
                format!(
                    r#""kind":"approval","tool":{},"scope":{},"decision":{},"detail":{}"#,
                    quote(&tool),
                    quote(&scope),
                    quote(&decision),
                    quote(&detail)
                ),
            )),
            RunFact::Call { .. } => None,
        },
        looplib::EDIT_RECEIPT_SCHEMA => {
            let edit = crate::recovery::EditReceipt::decode(body.as_bytes())?;
            // Hunk coordinates are relative to the captured context, not the file.
            // The renderer normalizes line endings; never call such a change empty.
            let diff = if edit.before.lines().eq(edit.after.lines()) {
                "Line endings changed".to_string()
            } else {
                frontend::view::render_unified_diff(&edit.path, &edit.before, &edit.after)
            };
            Some((
                "edit",
                format!(
                    r#""kind":"edit","call":{},"path":{},"before":{},"after":{},"context_diff":{}"#,
                    quote(&edit.call),
                    quote(&edit.path),
                    quote(&edit.before),
                    quote(&edit.after),
                    quote(&diff)
                ),
            ))
        }
        _ => None,
    }
}

pub(super) fn read(host: &Host, params: &Params) -> Result<String, Failure> {
    let (path, id) = poll_session(host, params)?;
    // Both live inside the resolved session, so a filter narrows what the
    // selected turn shows and can never reach another project or chat.
    let filter = Filter::parse(params)?;
    let mut turns = VecDeque::<Turn>::new();
    let mut truncated = false;
    let mut active = false;
    let mut phase = None;
    corelib::segments::replay_session_dir(&path.join("segments"), &id, |item| {
        let ReplayItem::Record(record) = item else {
            truncated = true;
            active = false;
            phase = None;
            return true;
        };
        let event = record.event();
        let sequence = event.sequence.get();
        let tagged = custom(event);
        if let Some(next) = tagged.and_then(|_| SessionPhase::parse_payload(&event.payload)) {
            // RUNNING precedes a prompt and also resumes a paused approval.
            if next == SessionPhase::Running && phase != Some(SessionPhase::WaitingForHuman) {
                active = false;
            }
            if let Some(turn) = turns.back_mut().filter(|_| active) {
                turn.outcome = Some(next);
            }
            if matches!(next, SessionPhase::Done | SessionPhase::Failed) {
                active = false;
                phase = None;
            } else {
                phase = Some(next);
            }
        } else if let Some((looplib::USER_NOTE_SCHEMA, text)) = tagged {
            if turns.len() == TURNS {
                turns.pop_front();
                truncated = true;
            }
            let prompt = &text[..text.floor_char_boundary(2048)];
            turns.push_back(Turn {
                sequence,
                prompt: prompt.into(),
                outcome: phase,
                facts: Vec::new(),
                bytes: 0,
                truncated: prompt.len() != text.len(),
                matched: 0,
                hidden: 0,
            });
            active = true;
        } else if let Some(turn) = turns.back_mut().filter(|_| active) {
            if event.payload.len() > 64 * 1024 && !matches!(event.kind, EventKind::Message) {
                turn.truncated = true;
            } else if let Some((kind, fields)) = fact(event) {
                turn.push(sequence, kind, fields, &filter);
            }
        }
        true
    })
    .map_err(|e| match e {
        corelib::writer::WriterError::Journal(corelib::journal::JournalError::RecoveryPending) => {
            (503, "Waiting for journal recovery")
        }
        _ => (500, "Cannot read journal"),
    })?;
    let rows = turns
        .into_iter()
        .map(Turn::json)
        .collect::<Vec<_>>()
        .join(",");
    Ok(format!(
        r#"{{"turns":[{rows}],"truncated":{truncated}{}}}"#,
        filter.json()
    ))
}
