# EVE-06 verification checklist

## Objective mapped to current artifacts

| Requirement | Implementation | Direct conformance evidence |
|---|---|---|
| Specify protocol v0 | `docs/design/plugin-protocol-v0.md` | JSON-RPC 2.0 profile with exact Wisp version 0.1.0, examples, error/teardown semantics |
| Handshake | `HostHandshake`, `PluginProtocol` in `src/transport.rs` | `handshake_version_order_and_correlation`: exact version, pre-handshake rejection, duplicate opening, wrong reply id, sticky failure |
| Requests/responses/notifications | `Frame`, `Payload`, encode/decode in `src/framing.rs` | `canonical_json_rpc_roundtrip_all_kinds_and_base64_lengths`: all kinds, empty bytes, lengths 0..259, literal wire assertion |
| Fragmentation | production `FrameDecoder::feed` | `real_incremental_decoder_at_every_split_and_coalesced`: all two-part splits, bytewise feeding, coalesced frames, caller consumes suffix |
| Malformed frames/unknown fields | bounded JSON reader `src/json.rs` and typed decoder | `malformed_and_unknown_fields_use_production_decoder`: UTF-8, JSON, base64, Unicode, duplicate nested members, nesting, extension skip, EOF and poisoned decoder |
| Unsupported methods never silently hang | production `PluginProtocol::receive` | `real_dispatch_returns_unknown_error_with_exact_id`: -32601 reply, exact id, handler must not run, wire round trip, no notification response |
| Maximum frame bytes | 1,048,576 including LF | `exact_cap_and_oversize_are_fail_closed`: exact cap succeeds, cap+1 fails, unterminated cap fails, poisoned decoder cannot recover, oversized encode fails |
| Per-call output limit | 65,536 decoded bytes; `CallOutputBudget` and production dispatch | `output_limit_boundary_cumulative_overflow_and_dispatch`: cumulative exact cap, +1, sticky overflow, usize::MAX, handler result cap, invalid error-marker settlement |
| Validation cannot be bypassed | constructor and encoder validation | `public_fields_cannot_bypass_encoder_validation`: mismatched kind, invalid ids, error-marker bound |

All implementation paths above are under `crates/pluginapi/`; tests are
in `crates/pluginapi/tests/framing.rs`. Test names identify actual production
API coverage, not a fake dispatcher or test-only reassembly implementation.

## Local gate evidence

`timeout --kill-after=5s 660s bash scripts/verify.sh` passed all five gates:
fmt, check, clippy, test, and MSRV 1.75.0. The test gate reported 46 passed,
0 failed across the workspace, including 8 plugin integration tests and 2
plugin unit tests. A separate bounded focused run of `cargo test --locked
--offline -p wisp-plugin-api --test framing` also passed 8/8.

Full gate output is retained in `eve06-evidence/gates.log`. A second run using
`timeout --kill-after=5s 660s bash -x scripts/verify.sh` is retained in
`eve06-evidence/gates-traced.log`: it includes exact timeout/Cargo flags and
MSRV toolchain invocation, all five PASS results, and runner exit 0. The adjacent
`sha256.txt` identifies the unchanged implementation/tests/spec/testing-doc
bytes for both runs; these are current-state provenance, not historical
preservation proof. Hashes were rechecked after session compaction and matched
all files.

## Authority and limitations

No `.git` directory exists in this workspace, so no Git commit, branch, or
identity change is claimed. No push, registry, paid API, remote CI run, user
profile install, or real-session export/deletion was performed for EVE-06.

Verification is local Linux in-process protocol conformance. Process I/O,
watchdogs, host pending-call ownership/settlement and preempting hung handlers
are EVE-16 work; the codec does not claim a sandbox. The output cap bounds
accepted call output, not memory already allocated by plugin application code.

The initial custom envelope and test-only simulations were superseded before
this evidence snapshot by the documented production JSON-RPC APIs. Earlier
failed checks are not represented as passing evidence.

Independent read-only review was requested; its result will be archived
separately before completion is submitted.
