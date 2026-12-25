//! A contributed provider: the plugin the session's turns go to.
//!
//! The provider wire is **pull-based** — the host asks the plugin for
//! one event at a time — while the session's turn path is **push-based**:
//! it wants a stream of events it can hand to the surface as they
//! arrive. This module is the bridge between the two.
//!
//! The request goes to the plugin in the plugin's own shape: the
//! neutral request says what the model is asked, and the plugin
//! renders it however its endpoint wants it. The plugin's events come
//! back in the provider crate's vocabulary, so the turn path does not
//! know which kind of provider answered it — only that something
//! answered.
//!
//! Nothing here is sandboxed. A contributed provider is a subprocess
//! with the operator's authority, like every other plugin
//! (`docs/design/safety-yolo-v0.md`).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use corelib::ids::PluginId;
use looplib::{Provider, ProviderEvent as LoopEvent};
use provider::{CancelFlag, ChatRequest, Chunk, FinishReason, ProviderError, ProviderEvent, Usage};
use providerhost::{wire, PollConfig, SubprocessProvider};
use supervise::Supervisor;

use crate::turn::TurnSource;

/// How long one poll waits for the plugin's next event.
///
/// Short, because the session reads the keyboard between events: a
/// long wait would hold the operator's stop key behind the plugin.
pub(crate) const POLL_DEADLINE: Duration = Duration::from_millis(250);

/// How long the provider may stay quiet before the turn is over.
///
/// The endpoint path has the same patience — a 30-second idle read —
/// so a contributed provider is not held to a different standard than
/// the provider it replaces.
pub(crate) const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// A provider plugin the session's turns go to.
///
/// Cheap to clone and cheap to keep: the plugin's identity and the
/// supervisor that owns it are all a turn needs, so the session can
/// hold one across a provider switch without holding a child process
/// hostage.
#[derive(Clone, Debug)]
pub(crate) struct PluginProvider {
    supervisor: Arc<Mutex<Supervisor>>,
    plugin: PluginId,
    name: String,
}

impl PluginProvider {
    /// Binds to a plugin that already contributes a provider.
    pub(crate) fn new(supervisor: Arc<Mutex<Supervisor>>, plugin: PluginId, name: String) -> Self {
        PluginProvider {
            supervisor,
            plugin,
            name,
        }
    }

    /// The provider's name, as the operator named it.
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// The neutral request the plugin is handed.
    ///
    /// The shape says what the model is asked and nothing about how
    /// the request is written down: the model, the turns, and the
    /// tools. A plugin renders it in its own shape — that is the
    /// whole point of contributing one.
    pub(crate) fn request_for(request: &ChatRequest) -> wire::Request {
        wire::Request {
            model: request.model.clone(),
            messages: request
                .messages
                .iter()
                .map(|message| wire::RequestMessage {
                    role: message.role.as_str().to_string(),
                    content: message.content.clone(),
                    tool_call_id: message.tool_call_id.clone(),
                })
                .collect(),
            tools: request
                .tools
                .iter()
                .map(|tool| wire::RequestTool {
                    name: tool.name.clone(),
                    description: tool.description.clone(),
                    schema: tool.parameters_json.clone(),
                })
                .collect(),
        }
    }
}

/// The plugin's own verdict, as the provider crate's error.
///
/// The provider's name travels with the verdict: a refusal is the
/// operator's answer about *their* provider, and a name makes the
/// difference between "refused" and "refused by my-provider". A
/// transport failure also names the plugin member and the call stage,
/// because a contributed provider crash is a local-plugin lifecycle
/// failure.
fn plugin_error(member: &str, name: &str, error: providerhost::DriverError) -> ProviderError {
    use providerhost::{DriverError, REQUEST_REFUSED_CODE};
    match error {
        DriverError::Transport(head) => {
            ProviderError::Transport(crate::plugin_lifecycle::diagnostic(
                member,
                crate::plugin_lifecycle::LifecycleStage::Call,
                &format!("provider {name}: {head}"),
            ))
        }
        // A refusal is a refusal: the plugin will not take the
        // request, and asking again gets the same answer. It is not a
        // transport fault, so it is not retried.
        DriverError::Plugin { code, message } if code == REQUEST_REFUSED_CODE => {
            ProviderError::Refused {
                reason: format!("{name}: {message}"),
                // A plugin refusal carries no provider usage: the
                // plugin is the provider here and reports none.
                usage: None,
            }
        }
        DriverError::Plugin { code, message } => {
            ProviderError::Protocol(format!("{name}: provider plugin error {code}: {message}"))
        }
        DriverError::Stalled => ProviderError::Timeout,
    }
}

/// The finish the plugin reported, as the provider crate's.
fn plugin_finish(
    last: Option<wire::FinishReason>,
    outcome: providerhost::TurnOutcome,
) -> Result<FinishReason, ProviderError> {
    match last {
        Some(wire::FinishReason::Stop) => Ok(FinishReason::Stop),
        Some(wire::FinishReason::Length) => Ok(FinishReason::Length),
        Some(wire::FinishReason::ToolCalls) => Ok(FinishReason::ToolCalls),
        Some(wire::FinishReason::Cancelled) => Err(ProviderError::Cancelled),
        // A run that ended without a finish still ended the turn: the
        // plugin said it was done.
        None if outcome == providerhost::TurnOutcome::Complete => Ok(FinishReason::Stop),
        None if outcome == providerhost::TurnOutcome::Cancelled => Err(ProviderError::Cancelled),
        None => Err(ProviderError::Protocol(
            "the provider ended the turn without a finish".to_string(),
        )),
    }
}

impl TurnSource for PluginProvider {
    /// Hands the plugin the request, then streams its events.
    ///
    /// The plugin answers in its own shape and on its own wire; what
    /// comes back is the provider crate's vocabulary, so the turn path
    /// above is the same turn path an endpoint drives.
    fn stream(
        &mut self,
        request: &ChatRequest,
        cancel: &CancelFlag,
        on_event: &mut dyn FnMut(ProviderEvent),
    ) -> Result<FinishReason, ProviderError> {
        let wire_request = PluginProvider::request_for(request);
        let mut supervisor = self.supervisor.lock().map_err(|_| {
            ProviderError::Transport(crate::plugin_lifecycle::diagnostic(
                self.plugin.as_str(),
                crate::plugin_lifecycle::LifecycleStage::Call,
                &format!(
                    "provider {}: the provider supervisor lock is poisoned",
                    self.name()
                ),
            ))
        })?;
        let mut driver = SubprocessProvider::for_plugin(
            &mut supervisor,
            self.plugin.clone(),
            PollConfig {
                poll_deadline: POLL_DEADLINE,
                cancel_deadline: providerhost::DEFAULT_CANCEL_DEADLINE,
                // The session drives the polls and holds its own
                // patience, so the driver's own budget stays the
                // host's standard rather than a trap for a caller
                // that never spins here.
                max_idle_polls: providerhost::DEFAULT_MAX_IDLE_POLLS,
                max_idle_wall: IDLE_TIMEOUT,
            },
        );
        // A refused request is refused before the turn starts, not
        // after it produced nothing.
        driver
            .send_request(&wire_request)
            .map_err(|error| plugin_error(self.plugin.as_str(), self.name(), error))?;
        let mut index = 0u32;
        let mut quiet = Instant::now();
        loop {
            if cancel.is_cancelled() {
                driver.cancel();
                return Err(ProviderError::Cancelled);
            }
            let before = driver.usage();
            match driver.poll_event(crate::session::now_ms()) {
                Ok(Some(LoopEvent::TextChunk(bytes))) => {
                    quiet = Instant::now();
                    on_event(ProviderEvent::Chunk(Chunk::Text(
                        String::from_utf8_lossy(&bytes).into_owned(),
                    )));
                }
                Ok(Some(LoopEvent::ToolCall { id, name, args })) => {
                    quiet = Instant::now();
                    // The plugin's call is whole where the endpoint's
                    // is a delta; the turn path assembles both the
                    // same way, so the difference stops here.
                    on_event(ProviderEvent::Chunk(Chunk::ToolCallDelta {
                        index,
                        id,
                        name,
                        arguments: String::from_utf8_lossy(&args).into_owned(),
                    }));
                    index += 1;
                }
                Ok(Some(LoopEvent::TurnFailed(reason))) => {
                    // A failed driver turn reached `poll_event` as an
                    // event (the transport died and `fail()` produced it):
                    // it is a failed turn, not a completed one.
                    return Err(ProviderError::Protocol(
                        crate::plugin_lifecycle::diagnostic(
                            self.plugin.as_str(),
                            crate::plugin_lifecycle::LifecycleStage::Call,
                            &format!("provider {}: {reason}", self.name()),
                        ),
                    ));
                }
                Ok(Some(LoopEvent::TurnEnd)) | Ok(Some(LoopEvent::RunEnd)) => {
                    let usage = driver.usage();
                    on_event(ProviderEvent::Chunk(Chunk::Usage(Usage {
                        prompt_tokens: usage.prompt,
                        completion_tokens: usage.completion,
                        total_tokens: usage.total,
                        cache_read_tokens: usage.cache_read,
                        cache_write_tokens: usage.cache_write,
                    })));
                    return plugin_finish(driver.last_finish(), driver.turn_outcome());
                }
                Ok(Some(LoopEvent::Usage(_))) | Ok(None) => {
                    // A usage frame is progress, not silence: the
                    // driver's own rule is that usage resets the idle
                    // budget, and this timer is the same fact.
                    if driver.usage() != before {
                        quiet = Instant::now();
                    }
                    // Nothing to show and nothing to end: the turn is
                    // still live, so the surface repaints and the
                    // keyboard is read.
                    if quiet.elapsed() >= IDLE_TIMEOUT {
                        return Err(ProviderError::Timeout);
                    }
                    on_event(ProviderEvent::Heartbeat);
                }
                Err(error) => {
                    return Err(plugin_error(self.plugin.as_str(), self.name(), error));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use provider::{ChatMessage, ChatRole, ToolDef};
    use std::io::Read as _;
    use std::net::TcpListener;
    use std::path::PathBuf;

    /// The request the plugin is handed says what the model is asked.
    ///
    /// The turn, the tool, and the tool's schema all travel; the
    /// shape of the request is the plugin's business, not the host's.
    #[test]
    fn the_neutral_request_carries_the_model_the_turns_and_the_tools() {
        let request = ChatRequest {
            thinking: provider::ThinkingLevel::Off,
            model: "fixture-model".to_string(),
            messages: vec![
                ChatMessage {
                    role: ChatRole::System,
                    content: "the account".to_string(),
                    tool_call_id: None,
                    tool_calls: Vec::new(),
                    images: Vec::new(),
                },
                ChatMessage {
                    role: ChatRole::User,
                    content: "the question".to_string(),
                    tool_call_id: None,
                    tool_calls: Vec::new(),
                    images: Vec::new(),
                },
                ChatMessage {
                    role: ChatRole::Tool,
                    content: "the output".to_string(),
                    tool_call_id: Some("call-1".to_string()),
                    tool_calls: Vec::new(),
                    images: Vec::new(),
                },
            ],
            tools: vec![ToolDef {
                name: "fs/read".to_string(),
                description: "read a file".to_string(),
                parameters_json: "{\"type\":\"object\"}".to_string(),
            }],
        };
        let wire_request = PluginProvider::request_for(&request);
        assert_eq!(wire_request.model, "fixture-model");
        assert_eq!(wire_request.messages.len(), 3);
        assert_eq!(wire_request.messages[0].role, "system");
        assert_eq!(wire_request.messages[1].content, "the question");
        assert_eq!(wire_request.messages[2].role, "tool");
        assert_eq!(
            wire_request.messages[2].tool_call_id.as_deref(),
            Some("call-1"),
            "a tool result keeps the call it answers"
        );
        assert_eq!(wire_request.tools.len(), 1);
        assert_eq!(wire_request.tools[0].name, "fs/read");
        assert_eq!(
            wire_request.tools[0].schema, "{\"type\":\"object\"}",
            "the schema travels as the tool wrote it"
        );
    }

    /// A message without a call says so with nothing, not with a
    /// stand-in id.
    #[test]
    fn a_message_that_answers_no_call_carries_no_call() {
        let request = ChatRequest {
            thinking: provider::ThinkingLevel::Off,
            model: "m".to_string(),
            messages: vec![ChatMessage {
                role: ChatRole::Assistant,
                content: "the answer".to_string(),
                tool_call_id: None,
                tool_calls: Vec::new(),
                images: Vec::new(),
            }],
            tools: Vec::new(),
        };
        let wire_request = PluginProvider::request_for(&request);
        assert_eq!(wire_request.messages[0].tool_call_id, None);
    }

    /// A refusal is a refusal, and it is not a transport fault: the
    /// turn path does not retry a plugin that will not take the
    /// request.
    /// A scripted plugin turn that reports a cache split reaches the
    /// caller's usage report.
    ///
    /// The plugin protocol carries `cache_read`/`cache_write` on its
    /// usage frame, so a plugin turn's billed usage names the cached
    /// input it actually consumed instead of reading as zero-cache
    /// (which priced every cached turn as uncached input the plugin
    /// had never reported).
    #[test]
    fn a_plugin_turn_reports_its_cache_split_to_the_turn() {
        use std::sync::{Arc, Mutex};
        let dir = std::env::temp_dir().join(format!(
            "wisp-plugin-cache-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("time")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("scratch");
        let script = dir.join("script.jsonl");
        std::fs::write(
            &script,
            "{\"event\":\"usage\",\"prompt\":1000000,\"completion\":0,\"total\":1000000,\"cache_read\":500000,\"cache_write\":250000}\n{\"event\":\"text\",\"data\":\"the answer\"}\n{\"event\":\"finish\",\"reason\":\"stop\"}\n",
        )
        .expect("the script is written");
        // The fixture writes the request to its endpoint and the
        // endpoint only drains it: the request handshake succeeds
        // without a backend behind it.
        let sink = TcpListener::bind("127.0.0.1:0").expect("the sink binds");
        let endpoint = sink.local_addr().expect("the sink's addr");
        let _drain = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = sink.accept() {
                let mut buf = [0u8; 4096];
                while stream.read(&mut buf).map(|read| read > 0).unwrap_or(false) {}
            }
        });
        let binary = testsupport::binaries::sibling_bin("fixture-provider");
        let mut supervisor = Supervisor::new(supervise::SuperviseConfig {
            handshake_deadline: Duration::from_secs(5),
            shutdown_grace: Duration::from_millis(200),
            stderr_cap_bytes: 4096,
            max_restarts: 0,
            restart_base: Duration::from_millis(10),
            restart_max: Duration::from_millis(50),
        });
        let plugin = corelib::ids::PluginId::new("fixture-provider").expect("a valid plugin id");
        supervisor
            .spawn_supervised(
                plugin.clone(),
                &binary,
                &[
                    script.to_string_lossy().to_string(),
                    format!("endpoint={endpoint}"),
                ],
            )
            .expect("the provider spawns");
        let mut provider = PluginProvider::new(
            Arc::new(Mutex::new(supervisor)),
            plugin,
            "fixture-provider".to_string(),
        );
        let request = ChatRequest {
            thinking: provider::ThinkingLevel::Off,
            model: "fixture-model".to_string(),
            messages: vec![ChatMessage {
                role: ChatRole::User,
                content: "the question".to_string(),
                tool_call_id: None,
                tool_calls: Vec::new(),
                images: Vec::new(),
            }],
            tools: Vec::new(),
        };
        let mut usages = Vec::new();
        let mut texts = Vec::new();
        let finish = provider
            .stream(
                &request,
                &provider::CancelFlag::new(),
                &mut |event| match event {
                    ProviderEvent::Chunk(Chunk::Usage(usage)) => usages.push(usage),
                    ProviderEvent::Chunk(Chunk::Text(text)) => texts.push(text),
                    _ => {}
                },
            )
            .expect("the scripted turn runs");
        assert_eq!(finish, FinishReason::Stop);
        assert!(texts.iter().any(|text| text.contains("the answer")));
        assert_eq!(usages.len(), 1, "one turn ends with one usage report");
        assert_eq!(usages[0].prompt_tokens, 1_000_000);
        assert_eq!(usages[0].cache_read_tokens, 500_000);
        assert_eq!(usages[0].cache_write_tokens, 250_000);
    }

    #[test]
    fn a_refused_request_is_a_refusal_not_a_transport_fault() {
        let error = plugin_error(
            "fixture-provider",
            "fixture-provider",
            providerhost::DriverError::Plugin {
                code: providerhost::REQUEST_REFUSED_CODE,
                message: "the provider refused the request".to_string(),
            },
        );
        assert!(
            matches!(error, ProviderError::Refused { .. }),
            "a refusal is its own verdict: {error:?}"
        );
    }

    /// A plugin that failed is a protocol fault, not a refusal: the
    /// two are different facts about the turn.
    #[test]
    fn a_failed_plugin_is_not_a_refusal() {
        let error = plugin_error(
            "fixture-provider",
            "fixture-provider",
            providerhost::DriverError::Plugin {
                code: -32603,
                message: "the plugin fell over".to_string(),
            },
        );
        assert!(
            matches!(error, ProviderError::Protocol(_)),
            "a failed plugin is a protocol fault: {error:?}"
        );
    }

    /// A provider transport failure names the plugin member and the
    /// call stage before the driver's bounded head.
    #[test]
    fn a_transport_failure_names_member_and_stage() {
        let error = plugin_error(
            "atlas",
            "atlas_provider",
            providerhost::DriverError::Transport(
                "plugin atlas: call \"c-1\" lost its child: exit code 9".to_string(),
            ),
        );
        let ProviderError::Transport(head) = error else {
            panic!("transport failure stays transport: {error:?}");
        };
        assert!(
            head.starts_with("local plugin \"atlas\" stage=call: provider atlas_provider: "),
            "{head}"
        );
    }

    /// A scratch directory for one fixture.
    fn scratch(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "wisp-cli-plugin-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("the clock is after the epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).expect("the scratch directory is created");
        root
    }

    /// The session's turn path drives a contributed provider.
    ///
    /// A real plugin is spawned and the request reaches it: the
    /// provider writes the request in its own shape and puts it on its
    /// own endpoint, and what comes back — text and a tool call — is
    /// the same turn an endpoint would have produced. The turn path
    /// above does not know a plugin answered.
    #[test]
    fn the_turn_path_drives_a_contributed_provider() {
        let dir = scratch("turn");
        // The provider's own endpoint: the request it renders is put
        // here, in the shape the plugin writes.
        let listener = TcpListener::bind("127.0.0.1:0").expect("the endpoint binds");
        let endpoint = listener.local_addr().expect("the endpoint has an address");
        // The plugin's script: what it says, in order.
        let script = dir.join("script.jsonl");
        std::fs::write(
            &script,
            concat!(
                "{\"event\":\"text\",\"data\":\"the answer\"}\n",
                "{\"event\":\"tool_call\",\"id\":\"call-1\",\"name\":\"fs/read\",\"args\":\"{\\\"path\\\":\\\"a.txt\\\"}\"}\n",
                "{\"event\":\"finish\",\"reason\":\"tool_calls\"}\n",
            ),
        )
        .expect("the script is written");
        let binary = testsupport::binaries::sibling_bin("fixture-provider");
        let mut supervisor = Supervisor::new(supervise::SuperviseConfig {
            handshake_deadline: Duration::from_secs(5),
            shutdown_grace: Duration::from_millis(200),
            stderr_cap_bytes: 4096,
            max_restarts: 0,
            restart_base: Duration::from_millis(10),
            restart_max: Duration::from_millis(50),
        });
        let plugin = corelib::ids::PluginId::new("fixture-provider").expect("a valid plugin id");
        supervisor
            .spawn_supervised(
                plugin.clone(),
                &binary,
                &[
                    script.to_string_lossy().to_string(),
                    format!("endpoint={endpoint}"),
                ],
            )
            .expect("the provider spawns");
        let mut provider = PluginProvider::new(
            Arc::new(Mutex::new(supervisor)),
            plugin,
            "fixture-provider".to_string(),
        );
        let request = ChatRequest {
            thinking: provider::ThinkingLevel::Off,
            model: "fixture-model".to_string(),
            messages: vec![ChatMessage {
                role: ChatRole::User,
                content: "the question".to_string(),
                tool_call_id: None,
                tool_calls: Vec::new(),
                images: Vec::new(),
            }],
            tools: vec![ToolDef {
                name: "fs/read".to_string(),
                description: "read a file".to_string(),
                parameters_json: "{\"type\":\"object\"}".to_string(),
            }],
        };
        let cancel = CancelFlag::new();
        let outcome = crate::turn::stream_turn_with_history(
            &mut provider,
            "fixture-model",
            request.messages,
            1 << 20,
            &request.tools,
            provider::ThinkingLevel::Off,
            crate::turn::MAX_ATTEMPTS,
            &cancel,
            &mut |_| {},
        )
        .expect("the turn runs");
        assert_eq!(
            outcome.text, "the answer",
            "the plugin's text is the turn's text"
        );
        assert_eq!(
            outcome.tool_calls.len(),
            1,
            "the plugin's call is the turn's call"
        );
        assert_eq!(outcome.tool_calls[0].name, "fs/read");
        assert_eq!(outcome.tool_calls[0].id, "call-1");
        assert_eq!(
            String::from_utf8_lossy(&outcome.tool_calls[0].args),
            "{\"path\":\"a.txt\"}",
            "the call's arguments survive the wire whole"
        );
        // And the request reached the plugin, in the plugin's own
        // shape: the host's `messages` is the plugin's `turns`.
        let (mut stream, _) = listener.accept().expect("the provider connects");
        let mut body = Vec::new();
        stream.read_to_end(&mut body).expect("the request reads");
        let body = String::from_utf8_lossy(&body);
        assert!(
            body.contains("fixture-v1"),
            "the plugin wrote the request in its own shape: {body}"
        );
        assert!(
            body.contains("turns"),
            "the plugin's own vocabulary: {body}"
        );
        assert!(
            body.contains("the question"),
            "and the question travelled: {body}"
        );
    }
}
