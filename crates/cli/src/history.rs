//! The conversation the model is given: the journal's own turns, with
//! the compaction summary standing in for the turns it covers.
//!
//! A worker that forgets its own decision is a worker that repeats it,
//! so the model is given the conversation so far rather than one line
//! at a time. The **journal** is the source: a session that restarts
//! gives the model the same conversation it had before, because the
//! conversation is what was written down.
//!
//! The compaction summary is part of that conversation. The summary the
//! model wrote stands for the turns it covers — it is the model's own
//! account of what was said, so the turns are not sent twice — and the
//! newest summary is the account, because it carries the one before it
//! forward.
//!
//! The bound is a **suffix**: the newest turns win, and an exchange is
//! admitted whole. Half an exchange is a conversation that starts in
//! the middle, and a model told the answer without the question
//! answers a question it was never asked.
//!
//! The bound also says what it could not hold. That is the range the
//! session hands to the compactor: the turns the model is about to
//! lose, named exactly, so the summary that stands for them is written
//! about those turns and not about a byte count.

use std::collections::HashSet;
use std::path::Path;

use corelib::context::{ContextBudget, ContextEvent};
use corelib::ids::{BranchId, SessionId};
use corelib::versioning::Sequence;
use provider::{ChatMessage, ChatRole};

/// One thing said in the conversation, and where it sits in the
/// journal.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Item {
    sequence: u64,
    branch: BranchId,
    role: ChatRole,
    text: String,
}

/// A compaction summary: the range of the journal it covers, what kind
/// of summary it is, and the prose that stands in for it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Summary {
    first: u64,
    last: u64,
    kind: looplib::SummaryKind,
    prose: String,
}

/// One exchange: the question, and the answers that followed it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Exchange {
    question: Option<Item>,
    answers: Vec<Item>,
}

impl Exchange {
    /// The provider messages one exchange is: the question, then the
    /// answers.
    fn messages(&self) -> Vec<ChatMessage> {
        let mut messages = Vec::new();
        if let Some(question) = &self.question {
            messages.push(ChatMessage {
                role: question.role,
                content: question.text.clone(),
                tool_call_id: None,
                tool_calls: Vec::new(),
                images: Vec::new(),
            });
        }
        for answer in &self.answers {
            messages.push(ChatMessage {
                role: answer.role,
                content: answer.text.clone(),
                tool_call_id: None,
                tool_calls: Vec::new(),
                images: Vec::new(),
            });
        }
        messages
    }

    /// Where the exchange starts in the journal.
    ///
    /// The first thing said in it: the question, or the answer when
    /// there was no question.
    fn first_sequence(&self) -> Option<u64> {
        self.question
            .as_ref()
            .map(|question| question.sequence)
            .or_else(|| self.answers.first().map(|answer| answer.sequence))
    }

    /// Where the exchange ends in the journal: the last thing said in
    /// it.
    fn last_sequence(&self) -> Option<u64> {
        self.answers
            .last()
            .map(|answer| answer.sequence)
            .or_else(|| self.question.as_ref().map(|question| question.sequence))
    }

    /// The branch the exchange was said on.
    ///
    /// An exchange with nothing said in it has no branch, and no
    /// sequence either — the two are the same fact.
    fn branch(&self) -> BranchId {
        self.question
            .as_ref()
            .or_else(|| self.answers.first())
            .map(|item| item.branch.clone())
            .expect("an exchange with a sequence has something said in it")
    }

    /// The exchange's own size on the wire.
    fn bytes(&self) -> usize {
        crate::turn::history_bytes(&self.messages())
    }
}

/// The summary a compaction payload carries: the range it covers, what
/// kind of summary it is, and the prose that stands in for it.
///
/// The payload is
/// `"<schema>\nfirst=<a> last=<b> branch=<id> bytes=<n> kind=<k>\n<prose>"`.
/// A header that does not parse is not a coverage claim: the summary
/// is skipped rather than guessed at, because a guess would drop
/// history the journal still holds.
fn parse_summary(text: &str) -> Option<Summary> {
    let body = text
        .strip_prefix(looplib::COMPACTION_SCHEMA)?
        .strip_prefix('\n')?;
    let (header, prose) = body.split_once('\n')?;
    let mut first = None;
    let mut last = None;
    let mut kind = None;
    for field in header.split(' ') {
        if let Some(value) = field.strip_prefix("first=") {
            first = value.parse::<u64>().ok();
        } else if let Some(value) = field.strip_prefix("last=") {
            last = value.parse::<u64>().ok();
        } else if let Some(value) = field.strip_prefix("kind=") {
            kind = Some(looplib::SummaryKind::from_word(value));
        }
    }
    Some(Summary {
        first: first?,
        last: last?,
        // A header with no kind is a ledger: the word did not exist
        // before accounts did, and a summary that predates the
        // distinction covered its history with a count and nothing else.
        kind: kind.unwrap_or(looplib::SummaryKind::Ledger),
        prose: prose.to_string(),
    })
}

/// Reads the conversation out of the journal.
///
/// Only what somebody said is read: the operator's lines, the
/// supervisor's steered lines (the operator's words as far as the
/// conversation is concerned), and the model's own answers. A call's
/// output belongs to the call's row, not to the conversation, and the
/// loop's own bookkeeping is not said by anybody.
///
/// The rule for what counts as said belongs to the loop — it owns the
/// note schemas and writes the model's answers — so it is asked here
/// rather than kept a second time.
fn read(root: &Path, session: &SessionId) -> (Vec<Item>, Vec<Summary>) {
    let mut items: Vec<Item> = Vec::new();
    let mut summaries: Vec<Summary> = Vec::new();
    // The newest in-place clear marker. Everything at or before it is
    // history the journal still holds and the model no longer reads.
    let mut cleared_after: u64 = 0;
    let _ = corelib::segments::replay_session_dir(&root.join("segments"), session, |item| {
        let corelib::journal::ReplayItem::Record(record) = item else {
            return true;
        };
        let event = record.event();
        let sequence = event.sequence.get();
        let branch = event.branch.clone();
        if looplib::context_clear(event) {
            cleared_after = sequence;
            return true;
        }
        match looplib::spoken(event) {
            Some(looplib::Spoken::Operator(text)) => items.push(Item {
                sequence,
                branch,
                role: ChatRole::User,
                text: String::from_utf8_lossy(text).into_owned(),
            }),
            Some(looplib::Spoken::Supervisor(text)) => items.push(Item {
                sequence,
                branch,
                role: ChatRole::User,
                text: String::from_utf8_lossy(text).into_owned(),
            }),
            Some(looplib::Spoken::Model(text)) => items.push(Item {
                sequence,
                branch,
                role: ChatRole::Assistant,
                text: crate::session::strip_provider_envelope(&String::from_utf8_lossy(text)),
            }),
            None => {
                if event.kind == corelib::EventKind::Custom {
                    let text = String::from_utf8_lossy(&event.payload);
                    if let Some(summary) = parse_summary(&text) {
                        summaries.push(summary);
                    }
                }
            }
        }
        true
    });
    items.retain(|item| item.sequence > cleared_after);
    summaries.retain(|summary| summary.last > cleared_after);
    (items, summaries)
}

/// The conversation's exchanges: a question and the answers that
/// followed it.
///
/// Two questions in a row are two exchanges: the second is not an
/// answer to the first, it is a new question.
fn group(items: Vec<Item>) -> Vec<Exchange> {
    let mut exchanges: Vec<Exchange> = Vec::new();
    for item in items {
        match item.role {
            ChatRole::User => exchanges.push(Exchange {
                question: Some(item),
                answers: Vec::new(),
            }),
            _ => match exchanges.last_mut() {
                Some(exchange) => exchange.answers.push(item),
                None => exchanges.push(Exchange {
                    question: None,
                    answers: vec![item],
                }),
            },
        }
    }
    exchanges
}

/// The conversation the model is given, read out of the journal.
///
/// The read and the bound are two steps because the room is not known
/// until the turn's own question is: this turn's question and the tool
/// schemas take their share of the model's window first, and what is
/// left is what the earlier turns may have.
#[derive(Debug, Clone, Default)]
pub struct Conversation {
    exchanges: Vec<Exchange>,
    account: Option<String>,
}

/// What the model is given, and what it is not.
///
/// The messages are the conversation the model reads. The dropped
/// range is the journal stretch the room could not hold — the turns
/// the model is about to lose — and it is what the session hands to
/// the compactor, so the summary that stands for those turns is
/// written about those turns.
#[derive(Debug, Clone, Default)]
pub struct Bound {
    /// The messages the model is given.
    pub messages: Vec<ChatMessage>,
    /// The journal range of the conversation the room could not hold.
    pub dropped: Option<(u64, u64)>,
}

impl Conversation {
    /// Reads the conversation out of the journal.
    ///
    /// It is read *before* the turn's own note is journalled, so the
    /// model is not told the current request twice.
    pub fn read(root: &Path, session: &SessionId) -> Self {
        let (items, summaries) = read(root, session);
        // The newest account is the account: it carries the one before
        // it forward, so the older ones are coverage, not text. A
        // ledger is not an account — it says how much was elided and
        // nothing about what — so it neither stands in for the turns it
        // covers nor is sent.
        let account = summaries
            .iter()
            .rev()
            .find(|summary| summary.kind == looplib::SummaryKind::Account)
            .map(|summary| summary.prose.clone());
        let covered = |sequence: u64| {
            summaries
                .iter()
                .filter(|summary| summary.kind == looplib::SummaryKind::Account)
                .any(|summary| summary.first <= sequence && sequence <= summary.last)
        };
        let exchanges: Vec<Exchange> = group(items)
            .into_iter()
            .map(|exchange| Exchange {
                question: exchange
                    .question
                    .filter(|question| !covered(question.sequence)),
                answers: exchange
                    .answers
                    .into_iter()
                    .filter(|answer| !covered(answer.sequence))
                    .collect(),
            })
            .filter(|exchange| exchange.question.is_some() || !exchange.answers.is_empty())
            .collect();
        Self { exchanges, account }
    }

    /// The journal range of every exchange the conversation holds.
    ///
    /// This is the whole conversation, oldest exchange to newest: what
    /// a manual compaction asks to be covered.
    pub fn range(&self) -> Option<(u64, u64)> {
        let first = self.exchanges.iter().find_map(|e| e.first_sequence())?;
        let last = self
            .exchanges
            .iter()
            .rev()
            .find_map(|e| e.last_sequence())?;
        Some((first, last))
    }

    /// The conversation, bounded to `room` wire bytes.
    ///
    /// The bound drops the oldest exchanges whole, and the summary is
    /// the floor: it is the account of what came before, so it is
    /// admitted first and before any turn.
    ///
    /// A conversation that fits in nothing is empty: the model is given
    /// this turn's question alone, which is what it was given before
    /// the history existed. The summary is not truncated to fit — a
    /// summary that says less than it means is not an account — so a
    /// summary that does not fit takes the conversation with it.
    pub fn bounded(&self, room: usize) -> Bound {
        let mut messages: Vec<ChatMessage> = Vec::new();
        if let Some(account) = &self.account {
            messages.push(ChatMessage {
                role: ChatRole::System,
                content: format!("Summary of the conversation so far:\n\n{account}"),
                tool_call_id: None,
                tool_calls: Vec::new(),
                images: Vec::new(),
            });
        }
        let used = crate::turn::history_bytes(&messages);
        if used > room {
            // The account does not fit, so nothing does: the model is
            // given this turn's question alone rather than half an
            // account.
            return Bound::default();
        }
        // The exchanges, oldest first, each one weighed whole. The
        // selection is core's, so the rule for what fits is one rule:
        // the newest fitting suffix, and an exchange is admitted or it
        // is not.
        let events: Vec<ContextEvent> = self
            .exchanges
            .iter()
            .filter_map(|exchange| {
                let sequence = exchange.first_sequence()?;
                Some(ContextEvent {
                    sequence: Sequence::new(sequence).expect("a journal sequence"),
                    branch: exchange.branch(),
                    bytes: exchange.bytes() as u64,
                    protected: false,
                })
            })
            .collect();
        let window = ContextBudget {
            max_bytes: room.saturating_sub(used) as u64,
        }
        .select(&events);
        let admitted: HashSet<u64> = window.included.iter().map(|e| e.sequence.get()).collect();
        let mut dropped: Option<(u64, u64)> = None;
        for exchange in &self.exchanges {
            let Some(first) = exchange.first_sequence() else {
                continue;
            };
            if admitted.contains(&first) {
                messages.extend(exchange.messages());
            } else {
                // The dropped exchanges are the oldest ones, so the
                // range grows from the front: it names the turns the
                // model is losing, oldest first.
                let last = exchange.last_sequence().unwrap_or(first);
                dropped = Some(match dropped {
                    Some((start, _)) => (start, last),
                    None => (first, last),
                });
            }
        }
        Bound { messages, dropped }
    }

    /// Every message in the conversation, oldest first and unbounded.
    /// Used to rebuild a follow-up chain for a durable park resumed on
    /// open: the parked turn's own exchange is already journaled, so
    /// it leads the history the follow-up model request starts from.
    pub fn all_messages(&self) -> Vec<ChatMessage> {
        let mut messages: Vec<ChatMessage> = Vec::new();
        if let Some(account) = &self.account {
            messages.push(ChatMessage {
                role: ChatRole::System,
                content: format!("Summary of the conversation so far:\n\n{account}"),
                tool_call_id: None,
                tool_calls: Vec::new(),
                images: Vec::new(),
            });
        }
        for exchange in &self.exchanges {
            messages.extend(exchange.messages());
        }
        messages
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A summary's payload, in the shape the loop journals.
    fn summary_payload(first: u64, last: u64, prose: &str) -> String {
        format!(
            "{}\nfirst={first} last={last} branch=b bytes=10 kind=account\n{prose}",
            looplib::COMPACTION_SCHEMA
        )
    }

    #[test]
    fn a_summary_header_that_does_not_parse_is_not_a_coverage_claim() {
        assert_eq!(parse_summary("not a summary"), None);
        assert_eq!(
            parse_summary(&summary_payload(1, 2, "the account")),
            Some(Summary {
                first: 1,
                last: 2,
                kind: looplib::SummaryKind::Account,
                prose: "the account".to_string()
            })
        );
    }

    /// A summary that predates the account/ledger distinction is a
    /// ledger.
    ///
    /// The word did not exist before accounts did, and a summary from
    /// then covered its history with a count and nothing else — so it
    /// must not stand in for the turns it covers.
    #[test]
    fn a_summary_without_a_kind_is_a_ledger() {
        let payload = format!(
            "{}\nfirst=1 last=2 branch=b bytes=10\nthe account",
            looplib::COMPACTION_SCHEMA
        );
        assert_eq!(
            parse_summary(&payload).map(|summary| summary.kind),
            Some(looplib::SummaryKind::Ledger)
        );
    }

    #[test]
    fn two_questions_are_two_exchanges() {
        let items = vec![
            Item {
                sequence: 1,
                branch: BranchId::new("b").expect("valid"),
                role: ChatRole::User,
                text: "first".to_string(),
            },
            Item {
                sequence: 2,
                branch: BranchId::new("b").expect("valid"),
                role: ChatRole::User,
                text: "second".to_string(),
            },
        ];
        let exchanges = group(items);
        assert_eq!(exchanges.len(), 2, "the second is a new question");
        assert_eq!(
            exchanges[1].question.as_ref().map(|q| q.text.as_str()),
            Some("second")
        );
    }

    #[test]
    fn an_answer_without_a_question_is_still_an_exchange() {
        let items = vec![Item {
            sequence: 1,
            branch: BranchId::new("b").expect("valid"),
            role: ChatRole::Assistant,
            text: "an answer first".to_string(),
        }];
        let exchanges = group(items);
        assert_eq!(exchanges.len(), 1);
        assert!(exchanges[0].question.is_none());
        assert_eq!(exchanges[0].answers.len(), 1);
    }

    /// An exchange, as the conversation holds it.
    fn exchange(sequence: u64, question: &str, answers: &[(&str, u64)]) -> Exchange {
        Exchange {
            question: Some(Item {
                sequence,
                branch: BranchId::new("b").expect("valid"),
                role: ChatRole::User,
                text: question.to_string(),
            }),
            answers: answers
                .iter()
                .map(|(text, sequence)| Item {
                    sequence: *sequence,
                    branch: BranchId::new("b").expect("valid"),
                    role: ChatRole::Assistant,
                    text: text.to_string(),
                })
                .collect(),
        }
    }

    /// The bound says what it could not hold.
    ///
    /// The dropped range is what the model is about to lose, and it is
    /// what the session hands to the compactor: the summary that
    /// stands for those turns is written about those turns, and not
    /// about a byte count.
    #[test]
    fn the_bound_reports_the_range_it_dropped() {
        let conversation = Conversation {
            exchanges: vec![
                exchange(1, "the first question", &[("the first answer", 2)]),
                exchange(3, "the second question", &[("the second answer", 4)]),
            ],
            account: None,
        };
        // A room that holds the newest exchange and not the older one.
        let second = conversation.exchanges[1].bytes();
        let bound = conversation.bounded(second);
        assert_eq!(
            bound.dropped,
            Some((1, 2)),
            "the oldest exchange is the one that goes, and it is named"
        );
        assert_eq!(
            bound.messages.len(),
            2,
            "the exchange that fit is still given, whole"
        );
    }

    /// A conversation that fits is not dropped, and nothing is named.
    #[test]
    fn a_conversation_that_fits_drops_nothing() {
        let conversation = Conversation {
            exchanges: vec![exchange(1, "the question", &[("the answer", 2)])],
            account: None,
        };
        let bound = conversation.bounded(1 << 20);
        assert_eq!(bound.dropped, None, "nothing was left out");
        assert_eq!(bound.messages.len(), 2);
    }
}
