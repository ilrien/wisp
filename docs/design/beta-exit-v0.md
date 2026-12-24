# EVE-71 — Beta exit: runners, 8-hour soak, docs site, local install channel

## Decisions (drafting answers, binding)

- Install headline is `cargo install --path` from a local
  checkout. No crates.io publication — the local-only policy
  stands. The headline channel must be verified from a clean
  checkout, offline, with the pinned crates fetched once from
  crates.io beforehand.
- Platform matrix: full smoke on Linux x86_64 here; macOS and
  Windows get runner scripts plus documented operator steps
  (hardware we don't have cannot be validated here, and the docs
  say so).
- Soak: the real 8-hour wall-clock run, launched detached; the
  goal stays open until the green report lands.
- Docs site: static HTML generated offline by a local stdlib-only
  script. No new dependencies, no network, no mdBook.

## Soak runner (`soak --bin soak`)

New `src/bin/soak.rs`: `soak <seconds>` alternates
`BASELINE`/`MULTI_SLOW` until the wall-clock deadline, printing
each iteration's rendered report. Any iteration failing
`passed()` exits nonzero immediately — a breach is signal, never
averaged away.

"Never averaged away" is a claim about the predicate, and it had no
fixture: `soak` carried no tests at all. `passed()` must require
*every* declared threshold, so one green verdict cannot carry a red one
— a soak reporting PASS over a run whose acknowledged prefix did not
reopen, or whose quota never refused, is the averaging this forbids
(`one_breached_threshold_fails_the_whole_report`, which moves one
measurement at a time so a failure names the threshold breached rather
than "some threshold").

**The declaration and the gate are not the same list.** The block printed
before each run names six threshold flags, while the gate evaluates ten
verdict rows. Four decide whether a run passes without appearing there at
all: the snapshot failure-safety and publication checks, observer
convergence, and clean shutdown. A soak report is the evidence a beta exit
rests on, so a gate that silently includes conditions its own declaration
does not mention is a report that cannot be checked against its stated
criteria. The six declared flags are pinned, and so is the requirement
that the report name every verdict it evaluated
(`every_gated_verdict_is_named_in_the_declaration`). The four undeclared
rows are recorded rather than fixed here: making them declared thresholds
changes what the gate gates on, which is a product decision.

The report's shape is part of the same evidence, so every column and every
verdict row is asserted present
(`the_rendered_report_carries_every_column_the_gate_reads`).

One column is worth reading rather than skipping. `missing` carries
`TreeSnapshot::missing` — the metric names with no platform source — so on
a host without `/proc` a run reports `missing: tree, threads, fds, ...`
instead of zeros that look like measurements. The soak itself runs on Linux,
where `/proc` is present and the column therefore prints `none`; the field
is not dead, it is simply empty on this platform. (An earlier note here
claimed it was populated by nothing in the crate; that was wrong — the
populator is `observe`, not `soak` — and it is corrected rather
than left to mislead.)

Each scenario already removes its scratch root
(`WISP_SOAK_KEEP` unset), so an 8h loop cannot fill `/tmp`.

`dist/soak-8h.sh` builds the runner plus the `fixture-good`
sibling binary it locates via `current_exe`, asserts both exist,
then execs `soak 28800`. Launch with `nohup`, log to a file; the
green tail (final `SOAK PASS iters=N`) is the gate evidence.
Each iter line carries an epoch-seconds stamp (`[1789937900] --- soak
iter N ...`) so multi-run log forensics can correlate breaches
with machine load.

## Amendment: idle-CPU window 500ms -> 2000ms (threshold unchanged)

Two aborted runs each breached exactly one scheduler tick
(`idle_cpu_pct=2.00` at USER_HZ=100 over 500ms) with every other
verdict green across ~370 iters. At 500ms the unchanged 1.0%
threshold resolves below one quantum of kernel accounting noise,
so it measured the scheduler, not product idleness. The 2000ms
window reads one tick as 0.5% (pass) while sustained activity
(>=2 ticks per window) still fails — the 1.0% gate keeps its
meaning and `Thresholds::DECLARED` is untouched, per the
contract in `crates/soak/src/thresholds.rs`.

## Runners (`dist/runners/`)

- `linux.sh`: packages + smokes the local matrix (debug and
  release) on this host. Actually executed here.
- `macos.sh`: same steps for an operator Mac (package, smoke,
  `cargo install --path` check). Not executable here; documents
  prerequisites (Xcode CLT, rust 1.97.1) and expected outputs.
- `windows.ps1`: PowerShell equivalent steps. Same honesty
  contract: unvalidated here, steps exact.
- `matrix.md`: the table — target, runner, validated-where,
  status.

## Install channel

`cargo install --path crates/cli --offline` from a clean
checkout into a temp root, then `wisp --version` matches
`Cargo.toml`. Verified here on Linux; macOS/Windows runner
scripts repeat it. `dist/README.md` and the docs site lead with
this channel.

## Docs site (`dist/site.sh`)

Python3 stdlib-only generator: walks `docs`, `docs/design`,
`docs/community`, `docs/release`, `dist`, and `dist/runners`
(+ root `README` if present), emits one HTML page per file with a
minimal deterministic markdown subset (headers, code fences,
lists, paragraphs, inline code), plus an index. Output to
`dist/site/` (generated, not committed). Served locally with
`python3 -m http.server`; no build step, no fetching.
