# Plugin protocol v0 — framing and negotiation (EVE-06)

Normative profile of JSON-RPC 2.0 for subprocess stdin/stdout. Implementation:
`crates/pluginapi/src/{framing,json,transport}.rs`. This preserves the
JSON-RPC boundary chosen in `wisp-architecture.md` and `implementation-plan.md`.
The earlier EVE-06 draft's `kind`/`type` envelope was an unshipped inconsistency,
not an alternate supported protocol. There is no legacy-wire compatibility.

## Wire contract

Exactly one UTF-8 JSON object per LF-terminated line. CRLF and horizontal JSON
whitespace are accepted. Interior raw LF, unterminated EOF, batches, duplicate
members (including nested unknown members), malformed JSON, trailing values,
and nesting of 32 or more parser levels are rejected
(`malformed_and_unknown_fields_use_production_decoder`, which covers each
shape against the production decoder rather than a model of it). Unknown
well-formed members/values are ignored. Numbers obey JSON grammar (no leading zeroes or
plus sign); escaped surrogate pairs are supported and lone surrogates fail
(`public_fields_cannot_bypass_encoder_validation` covers the encoder's
own revalidation, so a hand-built `Frame` cannot smuggle a shape past it).

`MAX_FRAME_BYTES = 1,048,576` includes LF. Decode checks the cap before parsing
(`exact_cap_and_oversize_are_fail_closed`).
`FrameDecoder::feed` buffers at most one line, returns consumed bytes and at most
one frame, and never queues frames
(`real_incremental_decoder_at_every_split_and_coalesced`). The caller must resubmit the unconsumed
suffix. An unterminated prefix of cap bytes cannot become valid and is rejected
immediately. Framing failure poisons the decoder; EOF closes it. No resync via
silently discarded/truncated lines. JSON parse storage is O(frame bytes) with
bounded depth; the cap is not a promise that total allocator usage is 1 MiB.

Canonical encoding uses alphabetical member order, no optional whitespace,
standard padded base64 for opaque bytes (including empty string for empty
bytes), and one LF
(`canonical_json_rpc_roundtrip_all_kinds_and_base64_lengths`). Nonzero base64 padding bits or misplaced padding fail.
Every encode revalidates public Frame fields and the wire cap.

### Message shapes

All top-level messages contain `"jsonrpc":"2.0"`. Examples are complete JSON
objects; append LF on the wire. FrameKind is internal and adds no wire field.

- Handshake request:
  `{"id":"h1","jsonrpc":"2.0","method":"eve/handshake","params":{"protocol":"0.1.0"}}`
- Handshake response:
  `{"id":"h1","jsonrpc":"2.0","result":{"protocol":"0.1.0"}}`
- Application request:
  `{"id":"c1","jsonrpc":"2.0","method":"tool/example","params":{"data":"AA=="}}`
- Success response:
  `{"id":"c1","jsonrpc":"2.0","result":{"data":"AA=="}}`
- Error response:
  `{"error":{"code":-32601,"message":"unknown_method"},"id":"c1","jsonrpc":"2.0"}`
- Notification (no id, no response):
  `{"jsonrpc":"2.0","method":"progress","params":{"data":"AA=="}}`

This deliberately narrower profile requires string ids (1–128 bytes), method
names (1–128 bytes), and error messages (1–1024 bytes) in printable ASCII minus
quote/backslash. Error codes are signed i32 JSON integers. Null/numeric ids,
missing params, positional params, and generic arbitrary application JSON are
not supported in v0; application schemas are opaque bytes inside `data`.
`eve/handshake` is reserved. Requests cannot contain result/error; responses
cannot contain method/params and require exactly one of result/error — a
response claiming both a success and a failure is refused, because the
outcome a caller reads would otherwise depend on which field it checked
first, and a response claiming neither is refused for the same reason
(`a_response_carries_exactly_one_outcome_and_no_request_fields`, which
pins the response side; the request side is pinned by
`malformed_and_unknown_fields_use_production_decoder`). Handshake
and data payloads cannot mix `protocol` and `data`. Unknown extensions remain
ignored, but do not excuse malformed JSON or duplicate keys.

## Handshake and dispatch

1. Host uses `HostHandshake::begin(id)` to create its opening request.
2. Plugin's `PluginProtocol::receive` accepts exactly one opening and echoes its
   id and exact version. Two labels are accepted: `"0.1.0"` (v0) and `"1.0.0"`
   (v1, the same framing declared stable), so a v1 plugin is not a mismatch.
   Any other version is `VersionMismatch`, not silently downgraded — a v0
   reader accepts v0 only. Handshake failures require closing the connection
   (`handshake_version_order_and_correlation`). The negotiated version is
   recorded; `docs/design/compat-matrix-v0.md` is the contract table.
3. Host accepts only the matching handshake-response id/version; `ready()`
   remains false after failure. Caller must gate admissions on this result.
4. Plugin rejects pre-handshake requests and repeated/out-of-order handshakes,
   then remains closed. Transport/version errors likewise require teardown.
5. For a syntactically valid request with an unsupported method,
   `PluginProtocol::receive` returns an immediate correlated -32601
   `unknown_method` response without invoking application code
   (`real_dispatch_returns_unknown_error_with_exact_id`). Valid unknown
   notifications are ignored without a response (JSON-RPC notification rules).

Malformed/profile-invalid wire input is a typed local error and terminal
connection failure, not a recoverable JSON-RPC null-id reply. The host must
settle open calls on connection failure, never wait for a reply that cannot
arrive. Host pending-call maps, duplicate response-id handling, I/O scheduling,
deadlines, and process teardown are EVE-16 responsibilities. This pure API
cannot preempt a hung handler and makes no sandbox claim.

## Per-call output limit

`MAX_CALL_OUTPUT_BYTES = 65,536` decoded success bytes per call; error markers
have the separate 1,024-byte bound above. There is one terminal response per
call in v0, not streaming responses or negotiated output limits. Notifications
are advisory and must not carry correlated call output to evade accounting.

`CallOutputBudget::charge` checks cumulative addition without overflow; on
exhaustion it remains failed and preserves prior usage
(`output_limit_boundary_cumulative_overflow_and_dispatch`). Production plugin
 dispatch checks handler success bytes before constructing the reply and
returns -32002 `call_output_limit` instead of truncating. Invalid error markers
from handlers yield -32603 `invalid_handler_output` with the original id.

Framing and call admission are separate: the codec accepts a frame below the
wire cap even if its application output exceeds the call cap. Host supervision
must charge decoded result bytes with CallOutputBudget before publishing them
and terminate output on failure. The handler API returns an owned Vec; this
bounds accepted output, not memory allocated inside plugin code. Process-side
memory/deadline controls are not implemented or claimed here.

## Evidence and scope

`crates/pluginapi/tests/framing.rs` exercises production codecs, incremental
buffering at every split (including bytewise/coalesced), canonical round trips
across all kinds and base64 lengths, invalid JSON/base64/Unicode/duplicates,
unknown extensions, exact frame cap and oversize, unknown-method dispatch,
output accounting/overflow, version/order/correlation, and public-field bypass.
These are deterministic in-process protocol conformance tests, not subprocess
supervision tests. EVE-05's fixture child remains unrelated to this protocol;
EVE-16 adds process/pipe conformance, deadlines, and lifecycle handling.

The frontend contract's kind does not travel here, and that is pinned rather
than merely intended. `FrontendKind` changes with the *frontend* host contract
(it gained `tui`, and `CONTRACT_VERSION` moved with it), so carrying it across
would weld a versioned value onto a frozen ABI and let the two drift without a
decision. Three guards, weakest link last: the crates do not name each other,
so a kind cannot appear in a frame type at all
(`a_frontend_kind_cannot_be_named_in_a_plugin_frame`, read from the manifests);
every frame shape is pinned byte-for-byte, leaving no member for a kind to
occupy (`no_frame_shape_carries_a_frontend_kind`); and a peer that splices a
kind into any object of any frame is ignored exactly as the wire contract
above says unknown well-formed members are — the decoded frame and its
re-encoding are unchanged (`a_smuggled_frontend_kind_reaches_nothing`). The
splice is enumerated across every nesting level on purpose: a version that
spliced only at the top level passed against a real `params.kind` leak.

No compression, batching, encryption/auth, discovery, streaming call output,
or version fallback is implemented in v0. Remote CI is not authorized by this
spec; local locked/offline quality gates remain the verification path.
