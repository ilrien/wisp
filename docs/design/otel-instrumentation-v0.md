# OTel instrumentation v0 — opt-in OTLP/HTTP JSON traces

Status: implemented contract (new surface; additive over
[`hooks-v1.md`](hooks-v1.md) and the local resource snapshots in
`crates/observe`). Phase 4.1 of the Eve.dev parity roadmap
(`reports/WISP-27.md`). Sources read while designing:
[`https://eve.dev/docs/observability/otel`](https://eve.dev/docs/observability/otel)
(`otel()` process-wide policy, `otelIntegration()` per-destination
exporters, OTLP environment-variable fallback),
[`https://eve.dev/docs/observability/instrumentation`](https://eve.dev/docs/observability/instrumentation)
(lifecycle event pairs and outcomes), and
[`https://opentelemetry.io/docs/specs/otlp/`](https://opentelemetry.io/docs/specs/otlp/)
(OTLP/HTTP and the JSON Protobuf encoding).

## Claim

Wisp can turn its existing lifecycle facts into OpenTelemetry spans
and POST them to an operator-configured OTLP/HTTP endpoint as OTLP
JSON. The instrumentation is **off by default** and activates only when
the operator sets an OTLP endpoint environment variable. Wisp ships no
analytics, no implicit destination, and no default local trace store:
without the environment variable, nothing is recorded, no socket is
opened, and no telemetry leaves the process.

## Honesty bounds

- **Opt-in only.** Export requires `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`
  or `OTEL_EXPORTER_OTLP_ENDPOINT` in the process environment. Unset
  or empty means disabled.
- **No new dependency stack.** The exporter is the repository's own
  std + rustls HTTP client (`crates/cli/src/channel_http.rs`'s
  transport) and the repository's JSON escaping, not an OpenTelemetry
  SDK, collector, or new crate.
- **No content capture.** Attributes carry bounded metadata only:
  session ids, turn numbers, tool names, call ids, outcomes, durations,
  slot names, conversation keys. Prompts, model messages, tool
  arguments, tool output, and hook text are never attached. There is no
  `recordInputs`/`recordOutputs` policy and no per-audience filtering
  (eve's `otel({ tracePolicy })` and `otelIntegration({ exportPolicy })`
  are not shipped).
- **Failures never fail the turn.** A DNS, connection, TLS, timeout, or
  non-2xx export failure is counted and dropped; the session, turn,
  tool call, and process exit status are unchanged.
- **What is not shipped.** No OpenTelemetry SDK or resource detectors,
  no OTLP/gRPC, no OTLP protobuf body (`http/protobuf`), no log or
  metric pipelines, no local trace UI or `eve dev` equivalent trace
  viewer, no W3C `traceparent` propagation, no span events or links,
  no span processor chains. The `eve`-style `defineInstrumentation()`
  authored-file API is not shipped; the seam below takes the hooks-v1
  fact vocabulary instead.

## Activation and configuration

All configuration comes from environment variables; there is no
config file and no command-line flag.

| variable | rule |
| --- | --- |
| `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` | trace endpoint, used verbatim (trailing `/` trimmed only for the base-endpoint join) |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | base endpoint; `/v1/traces` is appended (a trailing `/` on the base is trimmed first) |
| `OTEL_EXPORTER_OTLP_TRACES_HEADERS` | `key=value,key=value`; trace-specific headers win over `OTEL_EXPORTER_OTLP_HEADERS` |
| `OTEL_EXPORTER_OTLP_HEADERS` | fallback header list |
| `OTEL_TRACES_SAMPLER` | `always_on` (default), `always_off`, `traceidratio` |
| `OTEL_EXPORTER_OTLP_TRACES_PROTOCOL` / `OTEL_EXPORTER_OTLP_PROTOCOL` | when set to `grpc` or `http/protobuf`, the exporter stays off (it never silently sends JSON to an endpoint that expects protobuf); default is this exporter's `http/json` |

Resolution order: if `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` is non-empty
it is the endpoint; otherwise a non-empty `OTEL_EXPORTER_OTLP_ENDPOINT`
yields `<base>/v1/traces`; otherwise instrumentation is off. An empty
endpoint value is treated as unset.

Headers parse as comma-separated `key=value` pairs with surrounding
whitespace trimmed. An entry without `=` or with an empty key is
ignored; a header whose value lands across `\r`/`\n` is refused by the
HTTP transport and that export fails without affecting the turn.

Head sampling happens when a root span (a session span) is created.
`always_on` keeps every trace; `always_off` records nothing;
`traceidratio` keeps a trace when the trace id's low 64 bits divided by
`u64::MAX` is below `OTEL_TRACES_SAMPLER_ARG` (clamped to `0..=1`,
default `1` when missing or unparsable). An unknown sampler name uses
`always_on`. Child spans inherit their trace's sampling decision.

## Spans

All spans are `SPAN_KIND_INTERNAL` (`kind: 1`), carry
`service.name = "wisp"`, `service.version = <crate version>`,
`telemetry.sdk.name = "wisp"`, and `telemetry.sdk.language = "rust"`
as resource attributes, and use scope `wisp` with the crate version.
Trace ids are 32 lowercase hex characters, span ids 16 lowercase hex
characters, and `parentSpanId` is absent on roots (OTLP JSON
lowerCamelCase field names; 64-bit times are decimal strings; enums are
integers, per the OTLP JSON Protobuf encoding).

| span name | opened by | closed by | attributes |
| --- | --- | --- | --- |
| `wisp.session` | `session_started` | `session_finished` | `session.id`; `outcome` on close |
| `wisp.turn` | `turn_started` | `turn_completed` | `session.id`, `turn.number`; `outcome` on close |
| `wisp.tool_call` | `call_admitted` | `call_settled` (or `tool_completed`) | `session.id`, `tool.name`, `tool.call_id`; `outcome`, `duration_ms`, `ok` on close |
| `wisp.approval` | `run_fact_approval` (point) | — | `session.id`, `approval.kind`, `tool.name`, `approval.decision`, `approval.scope` |
| `wisp.memory` | memory receipt operation (point) | — | `session.id`, `memory.phase`, `memory.slot`, `outcome` |
| `wisp.channel` | `channel_turn` | `channel_reply` | `session.id`, `channel.conversation`, `channel.receipt`; `channel.route` on close |
| `wisp.channel_decision` | `channel_decision` (point) | — | `session.id`, `channel.conversation`, `channel.qid`, `channel.allow`, `channel.receipt` |

Parent rules: a turn span's parent is the session's open span; a tool
call's parent is the turn span for the call's turn (or the session span
outside a turn); point spans attach to the current turn span when one
is open, otherwise the session span. A session opens one trace; every
span in that session carries the session's trace id, so all turns of a
session share a trace and each turn has its own span id.

Attribute names and values:

- `session.id` is the wisp session id.
- `turn.number` is the decimal turn marker number from the
  `turn_started`/`turn_completed` fields (`turn`).
- `tool.name` and `tool.call_id` come from the `call_admitted` fields
  `tool` and `call` (a settlement that carries no id matches the oldest
  open call for that tool in the session).
- `outcome` is the closed outcome word: settlement `status` (`done`
  maps to `settled`, `failed` to `failed`; a settlement `outcome` field
  wins when present), `denied` when a denial field is present, or the
  session/turn outcome word verbatim (bounded to 64 bytes).
- `duration_ms` is measured between the admission and settlement
  instants when the fact does not supply one; a supplied numeric field
  is used as-is.
- `ok` is `true`/`false` from the settlement `ok` field or the mapped
  outcome.
- `approval.kind` is one of `tool-approval`, `question`, `budget`,
  `sign-in` (default `tool-approval` when the fact does not name a
  kind). A duration is **not** claimed for an approval: the run-fact
  journal does not record when a park began, so the span is a point
  span at the decision instant.
- `memory.phase` is `recall`, `capture`, or `tool`; `memory.slot` is
  the bounded slot name when present.
- `channel.conversation` is the hooks-v1 conversation key
  (`<adapter>:<scope>:<id>`) from the fact's `channel` field;
  `channel.route` and `channel.receipt` are the bounded metadata
  fields the channel seam already carries.

Attribute keys are clamped to 64 bytes and values to 256 bytes at a
UTF-8 boundary; a span holds at most 64 attributes. The bounded facts
the hooks contract already enforces are the input bound; a fact that
would exceed these limits is truncated, never expanded.

## The seam

The instrumentation consumes the closed hooks-v1 fact vocabulary
rather than inventing a parallel event list
(`crates/hooks/src/fact.rs`). The recording entry point is:

```rust
pub struct Fact<'a> {
    pub name: &'a str,              // a hooks-v1 FactName wire name
    pub session: &'a str,           // session id
    pub channel: Option<&'a str>,   // conversation key when present
    pub fields: &'a [(String, String)],
}
```

`observe::otel::Recorder::on_fact(&Fact, now_ns)` opens and closes
spans by fact name. Recognised hook facts are `session_started`,
`session_finished`, `turn_started`, `turn_completed`, `call_admitted`,
`call_settled`, `tool_completed`, `run_fact_approval`, `channel_turn`,
`channel_decision`, and `channel_reply`; every other fact is ignored
without error. Memory receipts have no hooks-v1 fact name, so the
memory entry point is the explicit `on_memory(&MemoryOp, now_ns)`
method (phases `recall`, `capture`, `tool`, mirroring
`eve/memory-receipt-v0`). A host projects the facts it already
produces: the scripted headless run (`wisp run --headless`) projects
session, turn, and call facts; tests and other hosts drive the same
seam.

A session's spans are flushed when its `session_finished` fact closes
the session span, or by an explicit `flush()`. A flush that has
nothing to send opens no socket.

## Export

- Transport: one HTTP `POST` per batch to the resolved endpoint, with
  `Content-Type: application/json`, through the repository's existing
  std + rustls client and its 10-second connect/read deadline, no
  redirects, and no retries.
- Body: OTLP JSON `ExportTraceServiceRequest`
  (`resourceSpans[0].resource.attributes` then
  `resourceSpans[0].scopeSpans[0].spans`), one span object per finished
  span.
- Batch bound: at most 128 spans per POST (`MAX_BATCH_SPANS`); a flush
  with more splits into consecutive POSTs. The pending queue is bounded
  at 1024 spans (`MAX_PENDING_SPANS`); when full, the oldest pending
  span is dropped and the drop count is reported in the flush stats.
- Failure rule: a connect error, timeout, TLS error, non-2xx status, or
  malformed endpoint is a failed batch. Failure is counted in the
  flush stats and the spans are dropped; nothing is retried, logged as
  a turn error, or surfaced into a session/turn/tool outcome. A session
  that ends while the exporter is unreachable still completes normally.
- The response body is not parsed (partial-success is not interpreted);
  any 2xx status counts the batch as sent.

## Bounds summary

| bound | value |
| --- | --- |
| spans per POST | 128 |
| pending spans before oldest-drop | 1024 |
| attributes per span | 64 |
| attribute key / value bytes | 64 / 256 |
| header list | at most 32 headers, key 1..=64 bytes, value at most 256 bytes |
| transport timeout | 10 s (shared channel transport) |

## What shipped

- `crates/observe/src/otel.rs`: span model, id minting, head sampling,
  hooks-v1 fact mapping, memory op mapping, bounded batching, and the
  OTLP JSON encoder (using the repository's JSON escaping).
- `crates/cli/src/otel.rs`: environment activation and the HTTP
  exporter over the existing channel HTTP transport.
- `wisp run --headless` projects session, turn, and tool-call facts
  into the recorder and flushes at session end.
- Offline tests: loopback OTLP receiver captures the JSON body from a
  scripted demo turn with parent/child relationships; disabled with no
  endpoint; unreachable endpoint never fails the turn; batch bound;
  environment resolution; distinct span ids per turn; approval, channel,
  and memory span mapping.
