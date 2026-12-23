//! Minimal Wisp tool/provider subprocess plugin (EVE-68 starter template).
//!
//! Built on the vendored `sdk` module (same crate, standard library
//! only, zero dependencies): the SDK owns framing, handshake,
//! dispatch, and fail-fast exits; this file implements the example
//! methods.
//!
//! Methods:
//!   `tool/echo`       -> success with the exact request params bytes
//!   `tool/wait`       -> blocks until cancelled, then error -32000
//!                        (an early `eve/cancel` settles the next wait
//!                        at once; the child always stays alive)
//!   `provider/poll`   -> scripted poll events (text, finish/stop,
//!                        run_end; finish/cancelled once
//!                        `provider/cancel` arrives)
//!   `provider/cancel` -> arms the cancelled finish, acks
//!                        `{"cancelled":true}`

mod sdk;

use std::io::Write;

use sdk::{
    Action, CANCELLED_CODE, Call, Handler, Plugin, UNKNOWN_METHOD_CODE, contains,
};

struct Echo {
    polls: u64,
    provider_cancelled: bool,
    wait_ids: Vec<String>,
    wait_armed: bool,
}

fn main() {
    let code = sdk::run(&mut Echo {
        polls: 0,
        provider_cancelled: false,
        wait_ids: Vec::new(),
        wait_armed: false,
    });
    std::process::exit(code);
}

impl<W: Write> Handler<W> for Echo {
    fn on_call(&mut self, _plug: &mut Plugin<W>, call: &Call) -> Action {
        match call.method.as_str() {
            "tool/echo" => match call.data() {
                Some(raw) => Action::Reply(raw),
                None => Action::Abort(64),
            },
            "tool/wait" => {
                if self.wait_armed {
                    self.wait_armed = false;
                    Action::Error(CANCELLED_CODE, "cancelled".to_string())
                } else {
                    self.wait_ids.push(call.id.clone());
                    Action::Deferred
                }
            }
            "provider/poll" => {
                let Some(raw) = call.data() else {
                    return Action::Abort(64);
                };
                if !contains(&raw, b"\"now_ms\"") {
                    return Action::Error(-32602, "missing now_ms".to_string());
                }
                self.polls += 1;
                let body: &[u8] = if self.provider_cancelled {
                    self.provider_cancelled = false;
                    b"{\"event\":\"finish\",\"reason\":\"cancelled\"}"
                } else if self.polls == 1 {
                    b"{\"event\":\"text\",\"data\":\"hello\"}"
                } else if self.polls == 2 {
                    b"{\"event\":\"finish\",\"reason\":\"stop\"}"
                } else {
                    b"{\"event\":\"run_end\"}"
                };
                Action::Reply(body.to_vec())
            }
            "provider/cancel" => {
                self.provider_cancelled = true;
                Action::Reply(b"{\"cancelled\":true}".to_vec())
            }
            _ => Action::Error(UNKNOWN_METHOD_CODE, "unknown_method".to_string()),
        }
    }

    fn on_notify(&mut self, plug: &mut Plugin<W>, method: &str) {
        // Only `eve/cancel` is advisory to this plugin; anything
        // else is ignored with no reply.
        if method != "eve/cancel" {
            return;
        }
        if self.wait_ids.is_empty() {
            // No open wait: arm, so an early cancel settles the
            // following wait at once (either pipe interleaving
            // settles cooperatively).
            self.wait_armed = true;
        } else {
            for id in self.wait_ids.drain(..) {
                plug.reply_error(&id, CANCELLED_CODE, "cancelled");
            }
        }
    }
}
