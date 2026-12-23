# Conformance runner v0 — EVE-29

Third-party plugin authors need the same checks the
first-party suites assert: protocol, lifecycle, tool and
provider behavior against a LOCAL binary, with failures
that name the broken expectation and the fix. `hooks`
EVE-28 proved the pattern (argv-driven fixtures, supervised
subprocesses, no sleeps); EVE-29 packages it as a runner any
test — first- or third-party — can drive.

## Doctrine

- **Black-box binaries only.** The runner speaks the public
  plugin protocol over supervised stdio (`Supervisor::spawn`
  + `call` + `control_for` + `shutdown_plugin`). It never
  reads plugin source, env, or the registry.
- **One fresh child per check.** Isolation beats speed: a
  corpse from one check never affects the next. Suite totals
  stay small (each check is milliseconds plus deadlines).
- **`spawn`, never `spawn_supervised`.** Restarts would mask
  broken fixtures: a child that dies on handshake must fail
  the check, not burn a restart budget. Backoff sleeps are
  also banned (no sleeps anywhere).
- **Absolute binary path.** A relative path is a runner
  error (`AbsolutePathRequired` surfaces before any check),
  never a check failure — the host never searches `PATH`.
- **Diagnostics are the product.** A failing check reports
  `check '<name>': expected <E>, observed <O> (hint: <H>)`
  with the concrete wire fragment (ids, codes, versions,
  deadlines in ms). Timeouts name their deadline.
- **No new protocol.** The runner asserts the EVE-06 wire,
  EVE-16 lifecycle, per-plugin tool taxonomies, and the
  provider-subprocess wire (EVE-27) — all by re-statement,
  never by importing plugin code.

## Crate shape

`crates/conformance` (lib + `wisp-conformance` CLI):

```text
PluginTarget { binary: PathBuf, args: Vec<String> }
Suite::new(config: RunnerConfig)          // deadlines + grace
  .check(Check)                           // any catalog entry
  .protocol()                             // handshake-ok, unknown-method, notify-ignored
  .lifecycle()                            // clean-eof
  .tools(Vec<ToolCase>)                   // per-method expectations
  .cancel(CancelCase)                     // opt-in cooperative cancel
  .providers(Vec<ProviderCase>)           // poll-shape + cancel-ack
  .output_limit(method, params)           // opt-in oversize-output kill (64 KiB cap)
  .stubborn()                             // opt-in kill-after-grace (stubborn binary)
  .run(&target) -> Report
Report { passed, failed, results: Vec<CheckResult> }
CheckResult { name, pass: bool, detail: String }
```

A `runner_error` is a host-side fault and is reported as one: the run
fails, and **no check is blamed** — the result list stays empty, the
failed count stays zero, and the rendered output names no check at all
(`a_runner_error_fails_the_run_without_attributing_failures_to_checks`).
The distinction is the load-bearing part. A conformance verdict is
something people act on: a plugin that fails here gets rewritten, a
release gets held. So a bad path, or a supervisor that would not start,
must never read as a plugin being broken, or the response lands on
exactly the wrong target. It also has to *fail* rather than pass — a run
that never started is exactly the empty-result-set shape a naive `ok()`
would wave through.

`RunnerConfig { handshake_deadline, call_deadline,
shutdown_grace, stderr_cap }` — every wait is one of these;
the suite carries no ambient timeout because each check is
already bounded (a hung binary burns at most one deadline
per check, then is killed and reaped).

`ToolCase { method, params_json: String, expect:
ToolExpect }`; `ToolExpect::OkEquals(Vec<u8>) |
ErrCode { code: i32, message_contains: String }`.
`CancelCase { method, params_json, expect_code: i32 }`:
the call runs on a worker thread while the main thread
sends `eve/cancel` via `try_notify`; the fixture must
remember an early notify (either pipe interleaving settles
cooperatively — the EVE-16 `cancel-ack` proof).
`ProviderCase { polls: u32, terminal: String }`: each poll
sends `{"now_ms":<n>}` and requires a success reply whose
JSON object carries one top-level string `"event"` in
`{text,tool_call,finish,usage,idle,run_end}`; duplicate members,
nested lookalikes, malformed JSON, and trailing values fail. The
last poll must carry `"event":"finish"` (the terminal
re-statement is caller-chosen); then `provider/cancel` must answer
exactly `{"cancelled":true}` and the next poll finishes
`cancelled`.
## Check catalog (v0)

Protocol (binary-agnostic): `handshake-ok` (version
`0.1.0` accepted); `unknown-method` (`eve/no-such-method`
→ correlated `-32601`, child alive); `notify-ignored`
(unknown notify, then `unknown-method` still correlates —
proves no reply was emitted and no state wedged).

Lifecycle: `clean-eof` (stdin close → `graceful`, status
`Some(0)`, not killed); `kill-after-grace` (stubborn-only:
`killed`, bounded by grace); `spawn-refused`
(`ExitedDuringHandshake` names the status);
`crash-on-call` (`ExitedDuringCall` names id + status,
child unregistered); `call-timeout` (`CallTimeout` names id
+ deadline ms, child reaped).

Tools: one check per `ToolCase` (`tool <method> ok/err`);
`tool-cancel` for `CancelCase` (error code matches, child
alive after); `output-limit` (oversize reply → killed with
`CallOutputLimit`, never truncated). That last one is a
*discrimination* between two causes — the host's output kill and the
call deadline — so its deadline is set far enough away that the output
limit is what actually happens. Run on a tight deadline the two race,
and the check then reports a timeout, which says nothing about output
limits: `output_limit_kills_never_truncates` gives the call a 5s
deadline for exactly that reason, and a runner that truncated an
oversize reply instead of killing the child is caught by it
(`accepted`, not a pass).

Providers: one check per `ProviderCase` (`provider poll`
shape walk + terminal + cancel-ack).

Check names are the reader's only handle on a failure line, so they
distinguish *which kind* of check failed, not just what it called.
`tool <method>` and `tool-cancel <method>` stay distinct for the same
method on purpose
(`check_names_distinguish_a_tool_walk_from_a_cancel_walk_of_one_method`):
unifying those prefixes reads as cosmetic and would leave two identical
failure lines with no way to tell which one regressed.

Provider checks are the documented exception rather than an oversight.
Every `ProviderCase` reports as `provider poll`, so two provider cases
in one suite produce two identically named entries. `Check::Provider`
carries no method to key on, so the ambiguity is inherent to its shape
today; it is recorded here so the next reader does not rediscover it as a
bug. One entry per case still means the `Report` holds both results —
only their names collide.

## Fixtures

`fixture-good` (argv, no env, no sleeps): `echo` mode
(handshake + `tool/echo` echo + exit-on-EOF),
`cancel-ack` (early-notify-remembering cooperative
cancel), `provider` (poll1 text, poll2 finish/stop, then
run_end; cancel arms `cancelled`), `stubborn` (ignore-EOF
park — passes `kill-after-grace`, fails `clean-eof` by
design).

`fixture-broken` (argv): `bad-version` (handshake answers
`9.9.9`), `garbage` (one garbage line, then park),
`hang-handshake` (park before handshake),
`exit-early [code]`, `exit-on-call [code]`, `hang-call`
(park after handshake), `oversize` (70 KiB success — over the 64 KiB
`MAX_CALL_OUTPUT_BYTES` cap — to any call), `wrong-id` (reply id never correlates),
`error-always` (`tool/*` → `-32000 broken`).

Matrix rule: each broken mode runs the checks that target
its fault and fails exactly those with the catalogued
diagnostic; `fixture-good` passes the full standard suite.
A timeout is proved by an elapsed bound, not by the word
"timeout" in a message — and which tests carry that bound is
worth being exact about: the two hang fixtures do
(`hang_handshake_times_out_bounded`, `hang_call_times_out_bounded`,
each naming the deadline in the detail and bounding the wall
clock). The grace-bounded kill of a *permanently parked* child
(`stubborn_discrimination`) now carries the bound too, because
that fixture only terminates if the kill happens: without it, a kill
path that stopped killing would hang the suite, and a hung suite
reports nothing at all. The cooperative-cancel and output-limit
paths assert the *outcome* — cancelled, killed, never truncated —
and not an elapsed bound, so they are not covered by the claim
this paragraph used to make.

## First-party adoption

`wisp-fs`, `wisp-bash`, `wisp-git`, `providerhost` keep
their semantic tests and additionally run the shared
suite: protocol + `clean-eof` + one `ToolCase`/`ProviderCase`
each (`fs/read` roundtrip, `bash/run` echo bytes,
`git/status` `-32010` taxonomy on a missing dir, provider
script walk + cancel). Divergence between the shared suite
and a hand-rolled equivalent is a bug in the hand-rolled
one.

## Non-goals

No WASM/guest checks (EVE-40–42), no install/lifecycle
(EVE-33), no performance measurement (EVE-49–50), no
network providers (EVE-26 stays loopback). The CLI runs a
caller-composed suite (`--protocol --lifecycle
--tool=METHOD:PARAMS_JSON:expect... -- <binary> [args]`);
rich multi-case files are API-side.
