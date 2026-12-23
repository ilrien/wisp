# EVE-29 validation — plugin conformance runner

## Contract

`docs/design/conformance-runner-v0.md`: black-box protocol,
lifecycle, tool and provider checks against local binaries,
with failures that name the broken expectation and the fix.
No new protocol; provider shapes re-stated, plugin code
never imported.

## Implementation

- `crates/conformance/src/lib.rs`: `PluginTarget`
  (absolute path enforced before any check), `RunnerConfig`
  (every wait is one of three deadlines + stderr cap),
  `ToolCase`/`ToolExpect`/`CancelCase`/`ProviderCase`,
  `Check` catalog (handshake-ok, unknown-method,
  notify-ignored, clean-eof, stubborn-kill, per-tool,
  tool-cancel via scoped thread + pre-grabbed control,
  provider walk + cancel-ack, output-limit),
  `Suite` builder (protocol/lifecycle/stubborn/tools/
  cancel/providers/output_limit), `Report::render`.
  One fresh child per check via `spawn` (never
  `spawn_supervised`); diagnostics read
  `expected <E>, observed <O> (hint: <H>)`.
- `src/main.rs`: `wisp-conformance` CLI (exit 0/1/2 for
  pass/fail/runner-error), hand-rolled flags, `--` binary
  separator; late `--params` completes `--output-limit`.
- `src/bin/fixture-good.rs`: `echo`, `cancel-ack`
  (early-notify remembering), `provider` (text/finish/
  run_end + cancel arms `cancelled`), `stubborn`.
- `src/bin/fixture-broken.rs`: `bad-version` (answers
  `9.9.9`), `garbage`, `hang-handshake`, `exit-early`,
  `exit-on-call`, `hang-call`, `oversize` (70 KiB),
  `wrong-id` (uncorrelated id), `error-always` (`-32000`).

## Matrix (`tests/conformance.rs`, 15 tests)

Good fixtures pass (echo 5/5, cancel, provider walk,
stubborn-kill); `clean-eof` fails stubborn by design with
the fix named. Every broken mode fails exactly its
targeted check: version named (`9.9.9`), handshake
rejected, timeouts name `300ms` with elapsed bounds,
`exit code 3`/`7` named, `CallOutputLimit` kill proved
(two-sided: oversize passes, healthy echo fails with the
truncation rationale), `uncorrelated response`,
`-32000`/`broken` mismatch. Relative path is a runner
error; CLI asserts exit 0/1/2 and report rendering.

## First-party adoption

`wisp-fs` (read roundtrip), `wisp-bash` (echo bytes),
`wisp-git` (`-32010` taxonomy), `wisp-provider-host`
(scripted poll walk) each run the shared suite in a
`shared_conformance_suite` test; semantic tests unchanged.
One review-driven fix during adoption: git expectation
uses the real `repo missing` fragment.

Evidence: `docs/design/reviews/eve29-evidence/{gates.log,gates-traced.log,sha256.txt,vendor-tree.txt}`.

## Load-flake note

One full-workspace run failed pre-existing
`wisp-bash cancel_kills_inflight_call_and_plugin_survives`
(grandchild reap bound exhausted after 15s under parallel
load). Unrelated to this diff (no wisp-bash source touched):
5/5 isolated reruns pass in ~0.5s, and the next two full
`verify.sh` runs are 5/5 green. Recorded as a load flake,
not a regression.
