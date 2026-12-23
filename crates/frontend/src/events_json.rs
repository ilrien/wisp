//! The session event stream's wire form.
//!
//! The frontend contract projects a session's journal into
//! [`FrontendEvent`]s; this projects one of those into one line of
//! JSON. The two are the same view at two altitudes: the contract says
//! *what* a consumer may read, this says *how* it reads it.
//!
//! The shape is deliberately boring, because a fleet supervisor is
//! going to read a hundred of these and reduce them into a table:
//!
//! ```json
//! {"schema":"eve/session-events-v0","sequence":12,"kind":"message","call":null,"payload":"aGk="}
//! ```
//!
//! `sequence` orders the stream, `kind` drives the state machine,
//! `call` correlates a call with its terminal, and `payload` is the
//! record's bytes in base64 — the same encoding the journal itself
//! uses, so a consumer that can read one can read the other.

use corelib::{b64_encode, write_json_string};

use crate::FrontendEvent;

/// Wire schema tag for the session event stream.
///
/// The tag travels in every line, so a consumer that meets a line it
/// does not understand can say *what* it did not understand rather
/// than guessing.
pub const SESSION_EVENT_SCHEMA: &str = "eve/session-events-v0";

/// One frontend event as one JSON object — no trailing newline.
pub fn event_to_json(event: &FrontendEvent) -> String {
    let mut out = String::with_capacity(160 + event.payload.len());
    out.push('{');
    let mut first = true;
    let member = |out: &mut String, name: &str, first: &mut bool| {
        if !*first {
            out.push(',');
        }
        *first = false;
        write_json_string(out, name);
        out.push(':');
    };
    member(&mut out, "schema", &mut first);
    write_json_string(&mut out, SESSION_EVENT_SCHEMA);
    member(&mut out, "sequence", &mut first);
    out.push_str(&event.sequence.to_string());
    member(&mut out, "kind", &mut first);
    write_json_string(&mut out, event.kind);
    member(&mut out, "call", &mut first);
    match &event.call {
        Some(call) => write_json_string(&mut out, call),
        None => out.push_str("null"),
    };
    member(&mut out, "payload", &mut first);
    write_json_string(&mut out, &b64_encode(&event.payload));
    out.push('}');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_event_projects_to_one_object_with_its_schema() {
        let event = FrontendEvent {
            sequence: 12,
            kind: "message",
            call: None,
            payload: b"hi".to_vec(),
        };
        assert_eq!(
            event_to_json(&event),
            "{\"schema\":\"eve/session-events-v0\",\"sequence\":12,\"kind\":\"message\",\
             \"call\":null,\"payload\":\"aGk=\"}"
        );
    }

    #[test]
    fn a_call_carries_its_name_and_a_binary_payload_stays_base64() {
        let event = FrontendEvent {
            sequence: 1,
            kind: "call-settled",
            call: Some("c-1".to_string()),
            payload: vec![0x00, 0xff, 0x10],
        };
        let line = event_to_json(&event);
        assert!(line.contains("\"call\":\"c-1\""), "{line}");
        assert!(line.contains("\"payload\":\"AP8Q\""), "{line}");
        assert!(
            !line.contains('\n'),
            "a projected line never breaks: {line}"
        );
    }
}
