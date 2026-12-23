use pluginapi::*;
fn call(method: &str, bytes: Vec<u8>) -> Frame {
    Frame::new(
        FrameKind::Request,
        Payload::Call {
            id: "c1".into(),
            method: method.into(),
            params: bytes,
        },
    )
    .unwrap()
}
fn result(bytes: Vec<u8>) -> Frame {
    Frame::new(
        FrameKind::Response,
        Payload::Result {
            id: "c1".into(),
            outcome: Ok(bytes),
        },
    )
    .unwrap()
}
fn open() -> PluginProtocol {
    let mut plugin = PluginProtocol::default();
    let (mut host, request) = HostHandshake::begin("h1").unwrap();
    let reply = plugin
        .receive(&request, &[], |_, _| panic!("handshake isn't a call"))
        .unwrap()
        .unwrap();
    host.accept(&reply).unwrap();
    assert!(host.ready());
    plugin
}
/// A response carries exactly one outcome, and the ABI proves it from
/// both sides.
///
/// The profile says "responses cannot contain method/params and require
/// exactly one of result/error" — and the existing malformed-frame sweep
/// only ever added `result` to a *request*, so the response-side rule
/// was implemented and untested.
///
/// A response carrying **both** is the shape that makes a call's outcome
/// ambiguous: a reader that checks `error` first reports failure, one
/// that checks `result` first reports success and hands back fabricated
/// data for a call that failed. For a protocol whose whole point is that
/// a terminal outcome is unambiguous, "be liberal in what you accept" on
/// this one field is not harmless — and the fix is a single clause, which
/// is exactly what makes it plausible.
#[test]
fn a_response_carries_exactly_one_outcome_and_no_request_fields() {
    // A well-formed success and error response, as the baseline the
    // refusals below are measured against.
    let ok = encode_frame(&result(vec![7])).unwrap();
    assert!(
        decode_frame(ok.as_bytes()).is_ok(),
        "the good response still decodes"
    );
    let err = encode_frame(
        &Frame::new(
            FrameKind::Response,
            Payload::Result {
                id: "c1".into(),
                outcome: Err(RpcError {
                    code: -32_000,
                    message: "refused".into(),
                }),
            },
        )
        .unwrap(),
    )
    .unwrap();
    assert!(
        decode_frame(err.as_bytes()).is_ok(),
        "a plain error response decodes"
    );

    let marker = "\"id\":\"c1\",\"jsonrpc\":\"2.0\"";
    for ambiguous in [
        // Both outcomes: a success and a failure, side by side.
        format!("{{{marker},\"result\":{{\"data\":\"\"}},\"error\":{{\"code\":-1,\"message\":\"no\"}}}}\n"),
        // Neither outcome: a terminal with no terminal claim at all.
        format!("{{{marker}}}\n"),
        // A response carrying request-shaped fields.
        format!("{{{marker},\"result\":{{\"data\":\"\"}},\"method\":\"tool/echo\"}}\n"),
        format!("{{{marker},\"result\":{{\"data\":\"\"}},\"params\":{{\"data\":\"\"}}}}\n"),
        // And the reverse: a request carrying a response field, which the
        // request side already refuses and must keep refusing.
        format!("{{{marker},\"method\":\"tool/echo\",\"params\":{{\"data\":\"\"}},\"result\":{{\"data\":\"\"}}}}\n"),
    ] {
        assert!(
            decode_frame(ambiguous.as_bytes()).is_err(),
            "an ambiguous outcome was accepted: {ambiguous:?}"
        );
    }
}

#[test]
fn canonical_json_rpc_roundtrip_all_kinds_and_base64_lengths() {
    let mut plugin = PluginProtocol::default();
    let (_, request) = HostHandshake::begin("h1").unwrap();
    let reply = plugin
        .receive(&request, &[], |_, _| unreachable!())
        .unwrap()
        .unwrap();
    let error = Frame::new(
        FrameKind::Response,
        Payload::Result {
            id: "c1".into(),
            outcome: Err(RpcError::unknown_method()),
        },
    )
    .unwrap();
    let mut frames = vec![request, reply, error];
    for len in 0..260 {
        let bytes: Vec<u8> = (0..len).map(|n| n as u8).collect();
        frames.push(call("tool/x", bytes.clone()));
        frames.push(result(bytes.clone()));
        frames.push(
            Frame::new(
                FrameKind::Notification,
                Payload::Event {
                    name: "tick".into(),
                    body: bytes,
                },
            )
            .unwrap(),
        );
    }
    for f in frames {
        let wire = encode_frame(&f).unwrap();
        assert_eq!(decode_frame(wire.as_bytes()).unwrap(), f);
        assert_eq!(
            encode_frame(&decode_frame(wire.as_bytes()).unwrap()).unwrap(),
            wire
        );
    }
    assert_eq!(encode_frame(&call("tool/x", vec![0,255])).unwrap(), "{\"id\":\"c1\",\"jsonrpc\":\"2.0\",\"method\":\"tool/x\",\"params\":{\"data\":\"AP8=\"}}\n");
}
#[test]
fn real_incremental_decoder_at_every_split_and_coalesced() {
    let frames = vec![
        HostHandshake::begin("h1").unwrap().1,
        call("m", vec![255; 17]),
        result(vec![]),
    ];
    let wire = frames
        .iter()
        .map(|f| encode_frame(f).unwrap())
        .collect::<String>()
        .into_bytes();
    for split in 0..=wire.len() {
        let mut decoder = FrameDecoder::default();
        let mut actual = vec![];
        for mut part in [&wire[..split], &wire[split..]] {
            while !part.is_empty() {
                let (used, frame) = decoder.feed(part).unwrap();
                assert!(used > 0);
                part = &part[used..];
                if let Some(frame) = frame {
                    actual.push(frame);
                }
            }
        }
        assert_eq!(actual, frames);
        assert_eq!(decoder.buffered_bytes(), 0);
        decoder.finish().unwrap();
        assert_eq!(decoder.feed(b""), Err(FrameError::Closed));
    }
    let mut decoder = FrameDecoder::default();
    let mut actual = vec![];
    for byte in &wire {
        if let Some(frame) = decoder.feed(&[*byte]).unwrap().1 {
            actual.push(frame);
        }
    }
    assert_eq!(actual, frames);
}
#[test]
fn malformed_and_unknown_fields_use_production_decoder() {
    let good = encode_frame(&call("m", vec![])).unwrap();
    for bad in [
        "[]\n".to_owned(),
        "{}\n".into(),
        good.trim_end().into(),
        good.replace("\"c1\"", "null"),
        good.replace("\"data\":\"\"", "\"data\":false"),
        good.replace("\"data\":\"\"", "\"data\":\"AR==\""),
        good.replace("\"data\":\"\"", "\"data\":\"AA==AAAA\""),
        good.replace("\"c1\"", "\"\\u+061\""),
        good.replace("\"jsonrpc\":\"2.0\"", "\"jsonrpc\":\"1.0\""),
        good.replace("\"id\":\"c1\"", "\"id\":\"c1\",\"id\":\"c2\""),
        good.replace("\"id\":\"c1\"", "\"id\":\"c1\",\"result\":{}"),
        good.replace("\"id\":\"c1\"", "\"id\":\"c1\",\"future\":01"),
        good.replace(
            "\"id\":\"c1\"",
            "\"id\":\"c1\",\"future\":{\"x\":1,\"x\":2}",
        ),
        good.replace("\"id\":\"c1\"", "\"id\":\"c1\",\"future\":[1,]"),
        good.replace("\"id\":\"c1\"", "\"id\":\"c1\",\"future\":\"\\ud800\""),
        good.replace(
            "\"id\":\"c1\"",
            &format!(
                "\"id\":\"c1\",\"future\":{}0{}",
                "[".repeat(33),
                "]".repeat(33)
            ),
        ),
        good.replace(",", ",\n"),
        format!("{good}{good}"),
    ] {
        assert!(decode_frame(bad.as_bytes()).is_err(), "accepted {bad:?}");
    }
    assert_eq!(decode_frame(b"\xff\n"), Err(FrameError::NotUtf8));
    let extended = good.replace(
        "\"id\":\"c1\"",
        "\"id\":\"c1\",\"future\":{\"items\":[true,false,null,-1.2e+3,\"\\ud83d\\ude00\"]}",
    );
    assert_eq!(
        decode_frame(extended.as_bytes()).unwrap(),
        call("m", vec![])
    );
    let mut decoder = FrameDecoder::default();
    assert!(decoder.feed(b"{}\n").is_err());
    assert_eq!(decoder.feed(good.as_bytes()), Err(FrameError::Closed));
    let mut decoder = FrameDecoder::default();
    decoder.feed(b"{").unwrap();
    assert_eq!(decoder.finish(), Err(FrameError::Malformed));
}
#[test]
fn exact_cap_and_oversize_are_fail_closed() {
    let good = encode_frame(&call("m", vec![])).unwrap();
    let mut exact = vec![b' '; MAX_FRAME_BYTES as usize - good.len()];
    exact.extend_from_slice(good.as_bytes());
    assert!(decode_frame(&exact).is_ok());
    assert!(FrameDecoder::default().feed(&exact).unwrap().1.is_some());
    exact.insert(0, b' ');
    assert!(matches!(decode_frame(&exact), Err(FrameError::Oversize(_))));
    let mut decoder = FrameDecoder::default();
    assert!(matches!(
        decoder.feed(&vec![b' '; MAX_FRAME_BYTES as usize]),
        Err(FrameError::Oversize(_))
    ));
    assert_eq!(decoder.buffered_bytes(), 0);
    assert_eq!(decoder.feed(good.as_bytes()), Err(FrameError::Closed));
    assert!(matches!(
        encode_frame(&call("m", vec![0; MAX_FRAME_BYTES as usize])),
        Err(FrameError::Oversize(_))
    ));
}
#[test]
fn real_dispatch_returns_unknown_error_with_exact_id() {
    let mut plugin = open();
    let request = call("unregistered/future", vec![]);
    let request = decode_frame(encode_frame(&request).unwrap().as_bytes()).unwrap();
    let reply = plugin
        .receive(&request, &["known"], |_, _| {
            panic!("unknown invoked handler")
        })
        .unwrap()
        .unwrap();
    assert_eq!(
        reply.payload,
        Payload::Result {
            id: "c1".into(),
            outcome: Err(RpcError::unknown_method())
        }
    );
    assert_eq!(
        decode_frame(encode_frame(&reply).unwrap().as_bytes()).unwrap(),
        reply
    );
    let notification = Frame::new(
        FrameKind::Notification,
        Payload::Event {
            name: "future".into(),
            body: vec![],
        },
    )
    .unwrap();
    assert_eq!(
        plugin
            .receive(&notification, &[], |_, _| unreachable!())
            .unwrap(),
        None
    );
}
#[test]
fn output_limit_boundary_cumulative_overflow_and_dispatch() {
    let mut budget = CallOutputBudget::default();
    budget.charge(MAX_CALL_OUTPUT_BYTES - 1).unwrap();
    budget.charge(1).unwrap();
    assert!(budget.charge(1).is_err());
    assert!(budget.charge(0).is_err());
    assert_eq!(budget.used(), MAX_CALL_OUTPUT_BYTES);
    assert!(CallOutputBudget::default().charge(usize::MAX).is_err());
    for size in [0, MAX_CALL_OUTPUT_BYTES, MAX_CALL_OUTPUT_BYTES + 1] {
        let reply = open()
            .receive(&call("m", vec![]), &["m"], |_, _| Ok(vec![0; size]))
            .unwrap()
            .unwrap();
        let Payload::Result { outcome, .. } = reply.payload else {
            panic!()
        };
        assert_eq!(outcome.is_ok(), size <= MAX_CALL_OUTPUT_BYTES);
        if let Err(error) = outcome {
            assert_eq!(error.message, "call_output_limit");
        }
    }
    let reply = open()
        .receive(&call("m", vec![]), &["m"], |_, _| {
            Err(RpcError {
                code: 1,
                message: "x".repeat(1025),
            })
        })
        .unwrap()
        .unwrap();
    assert!(matches!(
        reply.payload,
        Payload::Result {
            outcome: Err(RpcError { code: -32603, .. }),
            ..
        }
    ));
}
/// A handshake echo with an unknown protocol must not leave the
/// connection marked ready: `Frame::new` refuses the response with
/// `VersionMismatch`, and readiness follows the successful response,
/// not the order the state was set in.
#[test]
fn a_failed_handshake_response_does_not_mark_the_connection_ready() {
    let mut plugin = PluginProtocol::default();
    let request = Frame {
        kind: FrameKind::HandshakeRequest,
        payload: Payload::Handshake {
            id: "h1".into(),
            protocol: "future".into(),
        },
    };
    assert_eq!(
        plugin.receive(&request, &[], |_, _| panic!("handshake isn't a call")),
        Err(FrameError::VersionMismatch("future".into()))
    );
    // Not ready: calls are refused until a handshake completes.
    assert!(plugin
        .receive(&call("m", vec![]), &[], |_, _| unreachable!())
        .is_err());
}

#[test]
fn handshake_version_order_and_correlation() {
    let (_, request) = HostHandshake::begin("h").unwrap();
    let wire = encode_frame(&request).unwrap();
    for version in ["0.2.0", "2.0.0", "0.1", "", "+0.1.0"] {
        assert_eq!(
            decode_frame(wire.replace(PROTOCOL_VERSION, version).as_bytes()),
            Err(FrameError::VersionMismatch(version.into()))
        );
    }
    // v0 and v1 labels both decode: same framing, stabilized
    // (see `docs/design/compat-matrix-v0.md`).
    for version in [PROTOCOL_V0, PROTOCOL_V1] {
        decode_frame(wire.replace(PROTOCOL_VERSION, version).as_bytes())
            .expect("v0/v1 handshake decodes");
    }
    let mut plugin = PluginProtocol::default();
    assert!(plugin
        .receive(&call("m", vec![]), &[], |_, _| unreachable!())
        .is_err());
    assert_eq!(
        plugin.receive(&request, &[], |_, _| unreachable!()),
        Err(FrameError::Closed)
    );
    let mut plugin = open();
    assert!(plugin
        .receive(&request, &[], |_, _| unreachable!())
        .is_err());
    let (mut host, _) = HostHandshake::begin("expected").unwrap();
    let reply = Frame::new(
        FrameKind::HandshakeResponse,
        Payload::Handshake {
            id: "wrong".into(),
            protocol: PROTOCOL_VERSION.into(),
        },
    )
    .unwrap();
    assert!(host.accept(&reply).is_err());
    assert!(!host.ready());
    assert_eq!(host.accept(&reply), Err(FrameError::Closed));
}
#[test]
fn public_fields_cannot_bypass_encoder_validation() {
    let mut frame = call("m", vec![]);
    frame.kind = FrameKind::Notification;
    assert_eq!(encode_frame(&frame), Err(FrameError::KindMismatch));
    for id in ["", "bad\n", "bad\"", "bad\\"] {
        assert!(Frame::new(
            FrameKind::Response,
            Payload::Result {
                id: id.into(),
                outcome: Ok(vec![])
            }
        )
        .is_err());
    }
    assert!(Frame::new(
        FrameKind::Response,
        Payload::Result {
            id: "ok".into(),
            outcome: Err(RpcError {
                code: 1,
                message: "e".repeat(1024)
            })
        }
    )
    .is_ok());
}

/// The host offers v0 and accepts either label
/// (`docs/design/plugin-abi-stability-v0.md`).
///
/// The existing sweep proves `decode_frame` rejects unknown labels and
/// that v0/v1 both decode, but the *host's* acceptance path had no
/// coverage: `HostHandshake::accept` matches on `id` only, so nothing
/// pinned which labels reach `ready()`.
///
/// The refusal happens at frame construction, which is where the
/// label is validated — that is the load-bearing half: a label outside
/// {v0, v1} must never become a handshake response at all.
#[test]
fn the_host_handshake_accepts_both_labels_and_no_others() {
    // The host offers v0.
    let (_host, request) = HostHandshake::begin("h1").unwrap();
    match &request.payload {
        Payload::Handshake { protocol, .. } => assert_eq!(protocol, PROTOCOL_VERSION),
        other => panic!("expected a handshake request, got {other:?}"),
    }
    assert_eq!(PROTOCOL_VERSION, PROTOCOL_V0, "the host offers v0");

    // It accepts either label as a reply.
    for label in [PROTOCOL_V0, PROTOCOL_V1] {
        let (mut host, _) = HostHandshake::begin("h1").unwrap();
        let reply = Frame::new(
            FrameKind::HandshakeResponse,
            Payload::Handshake {
                id: "h1".into(),
                protocol: label.into(),
            },
        )
        .unwrap_or_else(|e| panic!("{label} must construct: {e:?}"));
        assert_eq!(host.accept(&reply), Ok(()), "{label} accepted");
        assert!(host.ready(), "{label} completes the handshake");
    }

    // Anything else is refused before it can be a response at all.
    for label in ["9.9.9", "", "garbage", "+0.1.0", "0.1"] {
        assert_eq!(
            Frame::new(
                FrameKind::HandshakeResponse,
                Payload::Handshake {
                    id: "h1".into(),
                    protocol: label.into(),
                },
            ),
            Err(FrameError::VersionMismatch(label.into())),
            "{label:?} must not become a handshake response"
        );
    }

    // A valid label with the wrong id is still refused: label is not
    // what identifies the reply.
    let (mut host, _) = HostHandshake::begin("h1").unwrap();
    let wrong_id = Frame::new(
        FrameKind::HandshakeResponse,
        Payload::Handshake {
            id: "other".into(),
            protocol: PROTOCOL_V0.into(),
        },
    )
    .unwrap();
    assert_eq!(
        host.accept(&wrong_id),
        Err(FrameError::InvalidValue("handshake_response"))
    );
    assert!(!host.ready(), "a wrong id never completes the handshake");
}

/// Additive host capabilities are allowed "only when old plugins
/// ignore them safely" (`docs/design/plugin-abi-stability-v0.md`).
///
/// Existing fixtures prove an unknown method answers `-32601` and an
/// unknown notification is ignored, but each ends there. The load-
/// bearing half of forward compatibility is what happens *after*:
/// the v0 peer must still serve an old method, or "additive" is not
/// additive. The handler is the witness — it must never run for a
/// method or notification the peer does not declare.
#[test]
fn an_unknown_method_or_notification_leaves_the_peer_usable() {
    let mut peer = PluginProtocol::default();
    let (_, request) = HostHandshake::begin("h1").unwrap();
    peer.receive(&request, &[], |_, _| unreachable!()).unwrap();

    // `known` is everything this v0 peer implements.
    let serves = |m: &str, _: &[u8]| Ok(m.as_bytes().to_vec());
    let old = |id: &str| {
        Frame::new(
            FrameKind::Request,
            Payload::Call {
                id: id.into(),
                method: "known".into(),
                params: b"{}".to_vec(),
            },
        )
        .unwrap()
    };

    // A method the peer does not know: correlated -32601, handler not
    // invoked, and the connection stays open.
    let future = Frame::new(
        FrameKind::Request,
        Payload::Call {
            id: "c1".into(),
            method: "eve/future".into(),
            params: b"{}".to_vec(),
        },
    )
    .unwrap();
    let reply = peer
        .receive(&future, &["known"], |_, _| {
            panic!("unknown method ran the handler")
        })
        .unwrap()
        .expect("unknown method still gets a correlated reply");
    assert_eq!(
        reply.payload,
        Payload::Result {
            id: "c1".into(),
            outcome: Err(RpcError::unknown_method())
        }
    );

    // An old method still works: the refusal did not close the peer.
    assert_eq!(
        peer.receive(&old("c2"), &["known"], serves)
            .unwrap()
            .expect("old method still answered")
            .payload,
        Payload::Result {
            id: "c2".into(),
            outcome: Ok(b"known".to_vec())
        }
    );

    // A notification the peer does not know: ignored, no reply at all,
    // handler not invoked.
    let future_note = Frame::new(
        FrameKind::Notification,
        Payload::Event {
            name: "eve/future".into(),
            body: vec![],
        },
    )
    .unwrap();
    assert_eq!(
        peer.receive(&future_note, &["known"], |_, _| {
            panic!("unknown notification ran the handler")
        }),
        Ok(None),
        "an unknown notification gets no reply at all"
    );

    // Still usable afterwards.
    assert_eq!(
        peer.receive(&old("c3"), &["known"], serves)
            .unwrap()
            .expect("old method still answered")
            .payload,
        Payload::Result {
            id: "c3".into(),
            outcome: Ok(b"known".to_vec())
        }
    );
}

/// Every frame shape the frozen v0 profile can produce, with its exact
/// canonical encoding. Byte-for-byte, so these tests are a pin on the
/// whole wire shape and not a model of it.
fn every_shape() -> Vec<(&'static str, Frame, &'static str)> {
    let shapes = vec![
        (
            "handshake-request",
            Frame::new(
                FrameKind::HandshakeRequest,
                Payload::Handshake {
                    id: "h1".into(),
                    protocol: PROTOCOL_V0.into(),
                },
            )
            .unwrap(),
            "{\"id\":\"h1\",\"jsonrpc\":\"2.0\",\"method\":\"eve/handshake\",\"params\":{\"protocol\":\"0.1.0\"}}\n",
        ),
        (
            "handshake-response",
            Frame::new(
                FrameKind::HandshakeResponse,
                Payload::Handshake {
                    id: "h1".into(),
                    protocol: PROTOCOL_V0.into(),
                },
            )
            .unwrap(),
            "{\"id\":\"h1\",\"jsonrpc\":\"2.0\",\"result\":{\"protocol\":\"0.1.0\"}}\n",
        ),
        (
            "call",
            Frame::new(
                FrameKind::Request,
                Payload::Call {
                    id: "c1".into(),
                    method: "m".into(),
                    params: b"hi".to_vec(),
                },
            )
            .unwrap(),
            "{\"id\":\"c1\",\"jsonrpc\":\"2.0\",\"method\":\"m\",\"params\":{\"data\":\"aGk=\"}}\n",
        ),
        (
            "result-ok",
            Frame::new(
                FrameKind::Response,
                Payload::Result {
                    id: "c1".into(),
                    outcome: Ok(b"hi".to_vec()),
                },
            )
            .unwrap(),
            "{\"id\":\"c1\",\"jsonrpc\":\"2.0\",\"result\":{\"data\":\"aGk=\"}}\n",
        ),
        (
            "result-error",
            Frame::new(
                FrameKind::Response,
                Payload::Result {
                    id: "c1".into(),
                    outcome: Err(RpcError {
                        code: -32601,
                        message: "unknown_method".into(),
                    }),
                },
            )
            .unwrap(),
            "{\"error\":{\"code\":-32601,\"message\":\"unknown_method\"},\"id\":\"c1\",\"jsonrpc\":\"2.0\"}\n",
        ),
        (
            "notification",
            Frame::new(
                FrameKind::Notification,
                Payload::Event {
                    name: "n".into(),
                    body: b"hi".to_vec(),
                },
            )
            .unwrap(),
            "{\"jsonrpc\":\"2.0\",\"method\":\"n\",\"params\":{\"data\":\"aGk=\"}}\n",
        ),
    ];
    shapes
}

/// The wire tags `FrontendKind` spells on the frontend contract. Spelled
/// as literals on purpose: this crate does not depend on `frontend`,
/// and the next test proves that it cannot.
const FRONTEND_KIND_TAGS: [&str; 3] = ["rpc", "headless", "tui"];

/// The frontend kind is structurally unreachable from a plugin frame.
///
/// `FrontendKind` grew a terminal variant and the host contract version
/// moved with it. The plugin protocol v0 ABI is frozen, and the tempting
/// mistake is to help the host across by carrying the kind — a `kind`
/// member on the handshake, a kind-shaped param. That welds a value whose
/// set changes with the *host* contract version onto a wire whose ABI is
/// pinned, so the two would drift together and a frozen ABI would move
/// without anyone deciding to move it.
///
/// This is the strongest of the three guarantees, because it needs no
/// cooperation from the code under test: if neither crate names the other,
/// a `FrontendKind` value cannot appear in a frame type at all. Read from
/// the manifests rather than from memory, so a dependency added later is
/// caught here instead of by review.
#[test]
fn a_frontend_kind_cannot_be_named_in_a_plugin_frame() {
    let api_manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("this crate's own manifest is readable");
    let frontend_manifest = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../frontend/Cargo.toml"
    ))
    .expect("the sibling frontend manifest is readable");

    assert!(
        !api_manifest.contains("frontend"),
        "pluginapi must not depend on frontend: that is the only \
         way a FrontendKind could reach a frame type"
    );
    assert!(
        !frontend_manifest.contains("pluginapi"),
        "frontend must not depend on pluginapi either: a \
         dependency could carry a kind across in the other direction"
    );
}

/// No frame shape has a member a frontend kind could occupy.
///
/// Every encoding is pinned byte-for-byte against the production
/// encoder, so this is not a list of member names someone remembered to
/// write down — add a `kind` member to any payload and the exact string
/// moves, so the test fails. There is deliberately no substring scan for
/// the tags: `"jsonrpc"` contains `rpc`, and a scan that matched it would
/// either be permanently red or be quietly widened until it proved
/// nothing. The exact bytes are the assertion.
#[test]
fn no_frame_shape_carries_a_frontend_kind() {
    for (name, frame, exact) in every_shape() {
        let encoded = encode_frame(&frame).expect("a valid frame encodes");
        assert_eq!(
            encoded, exact,
            "the {name} wire shape moved; if it grew a member, say why here — \
             a frontend kind in this frame is exactly what these tests forbid"
        );
        assert!(
            !encoded.contains("\"kind\""),
            "{name} carries a `kind` member: {encoded:?}"
        );
    }
    // The tag list is the sweep's reach: a blank or duplicated tag would
    // quietly test nothing. (Its length is deliberately *not* asserted —
    // it is a const, so any comparison against a literal is a tautology
    // that can never fail and would only look like coverage.)
    let mut sorted = FRONTEND_KIND_TAGS.to_vec();
    sorted.sort_unstable();
    let total = sorted.len();
    sorted.dedup();
    assert_eq!(
        sorted.len(),
        total,
        "every frontend kind tag is distinct, or this sweep tests a kind twice"
    );
    assert!(
        FRONTEND_KIND_TAGS.iter().all(|t| !t.is_empty()),
        "a blank tag would splice nothing and pass vacuously"
    );
}

/// A peer that sends a frontend kind anyway changes nothing.
///
/// The frozen profile already decides this half: "Unknown well-formed
/// members/values are ignored" (docs/design/plugin-protocol-v0.md). So a
/// smuggled member is dropped by the decoder, and the plugin sees exactly
/// the frame it would have seen without it. That is what makes the
/// guarantee real rather than advisory — there is no path by which the
/// kind influences anything, and these assertions hold that line.
///
/// The kind is spliced into **every** object in the frame, not just the
/// outermost one, and that breadth is the whole test. An earlier version
/// spliced only at the top level and passed against a real leak: the ABI
/// had started reading `params.kind` while the test was still writing
/// `kind` beside `jsonrpc`. Different objects, so the guard never met
/// the thing it was guarding. Enumerating the `{` positions covers top
/// level and every nesting level at once, so where a leak would be read
/// from is no longer a decision the test has to get right.
///
/// The re-encode assertion is the load-bearing one. Decoding and
/// comparing catches a kind reaching `Frame`, but a kind quietly wired
/// into a payload round-trips *identically* and only betrays itself on
/// the way back out.
#[test]
fn a_smuggled_frontend_kind_reaches_nothing() {
    for tag in FRONTEND_KIND_TAGS {
        for (name, frame, _) in every_shape() {
            let clean = encode_frame(&frame).expect("a valid frame encodes");
            let splices = clean
                .match_indices('{')
                .map(|(at, _)| {
                    let (head, tail) = clean.split_at(at + 1);
                    format!("{head}\"kind\":\"{tag}\",{tail}")
                })
                .collect::<Vec<_>>();
            assert!(
                !splices.is_empty(),
                "the {name} shape has no object to splice a kind into, so this \
                 tag is not being tested against it"
            );

            let plain = decode_frame(clean.as_bytes()).expect("the clean shape decodes");
            for smuggled in splices {
                let smuggled_frame = decode_frame(smuggled.as_bytes()).unwrap_or_else(|e| {
                    panic!("the {name} shape must decode, not fail: {e}\nin {smuggled:?}")
                });

                assert_eq!(
                    plain, smuggled_frame,
                    "a peer sending kind={tag} changed the decoded {name} frame; \
                     the frontend kind has reached the frozen ABI\nin {smuggled:?}"
                );
                assert_eq!(
                    encode_frame(&smuggled_frame).expect("re-encodes"),
                    clean,
                    "kind={tag} survived a decode/encode round trip on {name}; the \
                     payload can carry it, so a receiver could observe it\nin {smuggled:?}"
                );
            }
        }
    }
}
