//! Shared fixtures for the channels conformance suite: a recording sink,
//! a recording transport, and a scripted gateway stream.
//!
//! This file is `include!`d by each test binary rather than compiled as a
//! module of the crate, so the crate itself ships no test-only API and the
//! gate builds only what a test needs.
#![allow(dead_code)]

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use channels::gateway::{OpenStreamFn, Stream};
use channels::http::{Header, HttpResponse, HttpTransport};
use looplib::channel::{ChannelDecision, ChannelTurn, DeliveryState, SessionSink};

/// A sink that records what it was handed and answers a fixed state.
pub struct RecordingSink {
    pub turns: Mutex<Vec<ChannelTurn>>,
    pub decisions: Mutex<Vec<ChannelDecision>>,
    pub state: DeliveryState,
    pub failure: Option<String>,
}

impl core::fmt::Debug for RecordingSink {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RecordingSink").finish_non_exhaustive()
    }
}

impl RecordingSink {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            turns: Mutex::new(Vec::new()),
            decisions: Mutex::new(Vec::new()),
            state: DeliveryState::Started,
            failure: None,
        })
    }

    pub fn failing(reason: &str) -> Arc<Self> {
        Arc::new(Self {
            turns: Mutex::new(Vec::new()),
            decisions: Mutex::new(Vec::new()),
            state: DeliveryState::Started,
            failure: Some(reason.to_string()),
        })
    }

    pub fn recorded_turns(&self) -> Vec<ChannelTurn> {
        self.turns.lock().expect("sink turns lock").clone()
    }

    pub fn recorded_decisions(&self) -> Vec<ChannelDecision> {
        self.decisions.lock().expect("sink lock").clone()
    }
}

impl SessionSink for RecordingSink {
    fn deliver(&self, turn: &ChannelTurn) -> Result<DeliveryState, String> {
        if let Some(failure) = &self.failure {
            return Err(failure.clone());
        }
        self.turns.lock().expect("turn lock").push(turn.clone());
        Ok(self.state)
    }

    fn decide(&self, decision: &ChannelDecision) -> Result<(), String> {
        if let Some(failure) = &self.failure {
            return Err(failure.clone());
        }
        self.decisions
            .lock()
            .expect("decision lock")
            .push(decision.clone());
        Ok(())
    }
}

/// One request a transport was asked to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent {
    pub url: String,
    pub headers: Vec<Header>,
    pub body: String,
    pub content_type: String,
}

/// A transport that records every request and answers from a script.
pub struct RecordingTransport {
    pub sent: Mutex<Vec<Sent>>,
    responses: Mutex<VecDeque<Result<HttpResponse, String>>>,
}

impl core::fmt::Debug for RecordingTransport {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RecordingTransport").finish_non_exhaustive()
    }
}

impl RecordingTransport {
    /// A transport that answers every request with `status` and `body`.
    pub fn answering(status: u16, body: &str) -> Arc<Self> {
        Arc::new(Self {
            sent: Mutex::new(Vec::new()),
            responses: Mutex::new(
                std::iter::repeat_with(|| {
                    Ok(HttpResponse {
                        status,
                        body: body.to_string(),
                    })
                })
                .take(8)
                .collect(),
            ),
        })
    }

    /// A transport whose first request fails in transport and whose next
    /// one answers `200 {"ok":true}`.
    pub fn failing() -> Arc<Self> {
        Arc::new(Self {
            sent: Mutex::new(Vec::new()),
            responses: Mutex::new(
                std::iter::once(Err("connect refused".to_string()))
                    .chain(std::iter::repeat_with(|| {
                        Ok(HttpResponse {
                            status: 200,
                            body: "{\"ok\":true}".to_string(),
                        })
                    }))
                    .take(8)
                    .collect(),
            ),
        })
    }

    pub fn recorded(&self) -> Vec<Sent> {
        self.sent.lock().expect("sent lock").clone()
    }
}

impl RecordingTransport {
    fn record(
        &self,
        url: &str,
        headers: &[Header],
        body: &str,
        content_type: &str,
    ) -> Result<HttpResponse, String> {
        for header in headers {
            if !header.is_writable() {
                return Err(format!("header {:?} is not writable", header.name));
            }
        }
        self.sent.lock().expect("sent lock").push(Sent {
            url: url.to_string(),
            headers: headers.to_vec(),
            body: body.to_string(),
            content_type: content_type.to_string(),
        });
        self.responses
            .lock()
            .expect("response lock")
            .pop_front()
            .unwrap_or(Err("the script ran out of responses".to_string()))
    }
}

impl HttpTransport for RecordingTransport {
    fn post_json(&self, url: &str, headers: &[Header], body: &str) -> Result<HttpResponse, String> {
        self.record(url, headers, body, "application/json")
    }

    fn post_form(&self, url: &str, headers: &[Header], body: &str) -> Result<HttpResponse, String> {
        self.record(url, headers, body, "application/x-www-form-urlencoded")
    }
}

/// A gateway stream fed by one script: each `read_text` pops one frame,
/// then reports `Ok(None)` so the loop sees the close code and decides
/// whether to reconnect.
pub struct ScriptedStream {
    queue: VecDeque<String>,
    sent: Arc<Mutex<Vec<String>>>,
    close_code: Option<u16>,
    keepalive: bool,
}

impl Stream for ScriptedStream {
    fn send_text(&mut self, text: &str) -> Result<(), String> {
        self.sent.lock().expect("sent lock").push(text.to_string());
        Ok(())
    }

    fn read_text(&mut self) -> Result<Option<String>, String> {
        if let Some(frame) = self.queue.pop_front() {
            return Ok(Some(frame));
        }
        if self.keepalive {
            std::thread::sleep(std::time::Duration::from_millis(10));
            return Ok(Some(" ".to_string()));
        }
        Ok(None)
    }

    fn close(&mut self) {}

    fn close_code(&self) -> Option<u16> {
        self.close_code
    }
}

/// A scripted gateway: each connection attempt takes the next queued
/// script, records the frames the loop sends, and counts connects.
pub struct ScriptedGateway {
    pub sent: Arc<Mutex<Vec<String>>>,
    pub connects: AtomicUsize,
    scripts: Mutex<VecDeque<(Vec<String>, Option<u16>, bool)>>,
}

impl core::fmt::Debug for ScriptedGateway {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ScriptedGateway").finish_non_exhaustive()
    }
}

impl ScriptedGateway {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            sent: Arc::new(Mutex::new(Vec::new())),
            connects: AtomicUsize::new(0),
            scripts: Mutex::new(VecDeque::new()),
        })
    }

    /// Queues one connection's frames and the close code it ends with.
    pub fn push<S: AsRef<str>>(&self, frames: &[S], close_code: Option<u16>) {
        self.scripts.lock().expect("scripts lock").push_back((
            frames
                .iter()
                .map(|frame| frame.as_ref().to_string())
                .collect(),
            close_code,
            false,
        ));
    }

    /// Queues one connection that stays open after its frames: reads
    /// return a keepalive banner instead of ending the stream, so a test
    /// can observe timer-driven sends (heartbeats) before stopping it.
    pub fn push_live<S: AsRef<str>>(&self, frames: &[S]) {
        self.scripts.lock().expect("scripts lock").push_back((
            frames
                .iter()
                .map(|frame| frame.as_ref().to_string())
                .collect(),
            None,
            true,
        ));
    }

    pub fn opener(self: &Arc<Self>) -> OpenStreamFn {
        let gateway = Arc::clone(self);
        Arc::new(move |_url| {
            gateway.connects.fetch_add(1, Ordering::Relaxed);
            let (frames, close_code, keepalive) = gateway
                .scripts
                .lock()
                .expect("scripts lock")
                .pop_front()
                .unwrap_or_default();
            Ok(Box::new(ScriptedStream {
                queue: frames.into_iter().collect(),
                sent: Arc::clone(&gateway.sent),
                close_code,
                keepalive,
            }))
        })
    }

    pub fn sent_frames(&self) -> Vec<String> {
        self.sent.lock().expect("sent lock").clone()
    }

    pub fn connect_count(&self) -> usize {
        self.connects.load(Ordering::Relaxed)
    }
}

/// Polls `condition` for up to about a second; tests use it instead of a
/// fixed sleep so a slow runner does not turn a race into a flake.
pub fn wait_until(mut condition: impl FnMut() -> bool) -> bool {
    for _ in 0..100 {
        if condition() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    false
}

/// A temporary environment variable guard: sets the variable for the
/// test and removes it on drop, with a unique name per test so parallel
/// runs cannot see each other's value.
pub struct EnvGuard {
    name: String,
}

impl EnvGuard {
    pub fn set(name: &str, value: &str) -> Self {
        std::env::set_var(name, value);
        Self {
            name: name.to_string(),
        }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        std::env::remove_var(&self.name);
    }
}
