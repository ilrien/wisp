# EVE-69 — Headless fleet mode + signed catalog sharing (no registry)

## Goal

Many sessions run under one observer, and operators exchange tool
catalogs as signed files with signatures verified — still no central
registry, no network, no new vendored dependencies.

## Fleet (`fleet`)

One `Fleet` owns N headless sessions; one `FleetObserver` sees them
all. Each session runs on its own thread with its own root dir (own
journal, own kernel lock — sessions never share state), a scripted
provider, and an echo executor. The observer collects `SessionReport`s
over an mpsc channel:

- `Fleet::spawn(spec)` returns `(FleetHandle, FleetObserver)`.
  The handle joins threads; the observer's `poll()` drains every
  report that has arrived and never blocks — there is no separate
  `drain()`.
- `SessionReport { session, turns_completed, calls_settled,
  calls_failed, calls_denied, outcome }` mirrors the loop's
  `RunReport` plus the session name — pixels never enter: fleet mode
  is headless by construction.
- **One brief per worker.** `FleetSpec` holds `scripts: Vec<Vec<ScriptEvent>>` —
  one provider script per session, in session order — and `spawn`
  refuses a fleet whose briefs do not match its workers. A fleet that
  repeats one brief is a fixture pretending to be a fleet, and the
  table it produces would be N copies of a single row.
- **The destructive gate is armed.** A worker that reaches for an
  execution-shaped tool asks first, and nobody answers in a headless
  fleet, so the call is denied and the worker is left **waiting for a
  human** — the state the fleet table exists to show.
- Bounds: `MAX_SESSIONS = 100` per fleet, `MAX_CONCURRENCY = 64` active
  workers, per-session `max_turns` from
  the spec, one provider script per session.
  **A session that cannot start is reported, but through
  `SessionReport.error` beside `opened: false` — not as an outcome
  variant.** `outcome` carries only the loop's `RunOutcome`
  (`Completed`, `Cancelled`, `TurnLimit`, `QuotaExhausted`), so an
  open failure leaves it `None`. This doc previously named an
  `OpenFailed` outcome that does not exist.
  **The isolation guarantee is all-or-nothing, not per-session:**
  `spawn` creates every `s-{i}` root up front and returns `Err` if any
  root cannot be created, so a bad root means no fleet at all — the
  per-session error path exists in `run_one` but is not reachable
  through `spawn`. Pinned by
  `spawn_refuses_a_blocked_root_rather_than_reporting_per_session`,
  which also pins that the four-session happy path leaves every
  session `opened` with no error. That test can only observe the
  reachable half: because `spawn` refuses a bad root before any
  thread starts, no test through the public API can reach the
  per-session `opened: false` branch, so its shape rests on the
  source rather than on a fixture.

## Signed catalogs (`share`)

Operators export a `ToolCatalog` to a file, hand it to another
operator out of band, and the importer verifies before merging —
trust lives in a local `TrustSet` of public keys, never a registry.

- Keys: Ed25519 via `aws-lc-rs` (already vendored through
  `provider`'s rustls provider; no new vendoring). Private keys
  stay PKCS#8 with the operator; public keys are raw 32-byte files.
- Envelope (hand-rolled LE codec, same discipline as
  `session_state`): magic `EVESHR01`, version u16 (=1), key id
  (first 8 bytes of sha256(pubkey)), issued/expires u64 seconds,
  entry count u32, entries sorted by tool name, 64-byte signature
  over all preceding bytes.
- Entry encoding: tool name, description, owning plugin id,
  required/optional params (name + `ParamKind` tag byte each), all
  u16-length-prefixed. Caps: 256 entries, 4KiB per entry, 1MiB total.
  All five constants (the 1MiB total, the 366-day lifetime, the 300s
  skew, the entry count, the per-entry cap) are now measured at *both*
  ends, off the exported constants rather than off literals
  (`share_caps_hold_at_both_ends_of_every_constant`). Two facts that
  fixture pins, and that were implicit before:
  the per-entry cap is on the **encoded** length, so its accepted side
  needs a description sized to the encoder's own fixed part, and the
  1MiB total is enforced **only on parse** — `export` checks the count
  and each entry, never the sum, so the largest catalog the exporter
  will build is one its own `verify` refuses as `OversizeEnvelope`.
- `TrustSet::verify(envelope, now_secs)` authenticates before
  interpreting: bad magic/version, unknown signer, then signature
  over the body — only after the signature passes do lifetime shape,
  expiry (`now >= expires`, 300s issued-skew allowed), and entry
  decode run. The one gate that reads nothing is the size check, and it
  runs *first*, before the signature: an oversized file must be
  reported as oversized, not as a bad signature, or the error tells an
  attacker which field to shrink
  (`share_caps_hold_at_both_ends_of_every_constant` covers both halves
  of that ordering). Any tamper in the signed bytes reports `BadSignature`,
  never a content error over untrusted bytes: `no_content_error_precedes_the_signature`
  tampers the entry count, the entry length, `issued`, and `expires`
  so each would fail a content check (over-cap count, over-cap entry,
  expired, not-yet-valid) and asserts all four report
  `BadSignature` instead. A verified envelope yields
  `Vec<(ToolDescriptor, PluginId)>`; the caller merges through the
  normal `ToolCatalog::build` path, so imported descriptors face the
  same validation as local ones. Same name + identical descriptor
  dedupes; same name + different descriptor refuses the import.
- Expiry is mandatory (`expires > issued`, max 366 days out) — a
  stolen catalog file is a bounded weapon. Both ends of both numbers are
  asserted: the longest legal window is accepted, one second more is
  `BadLifetime`, a clock exactly `MAX_SKEW_SECS` behind still reads the
  share, and one second further is `NotYetValid`
  (`share_caps_hold_at_both_ends_of_every_constant`).

## What this does NOT do

No discovery, no revocation lists, no key rotation protocol: removing
a pubkey from the local trust file is the revocation story. No frontend
surface: fleet status renders as text rows for operators who ask.

## Operator surface (`wisp share`, `/share`)

The library signs and verifies; the CLI is the operator's hands.
Trust keys live in `$HOME/.config/wisp/share-trust` (overridable via
`WISP_SHARE_TRUST_FILE`), one hex pubkey per line, managed at the
shell and read — never edited — from a session:

- `wisp share keygen --out <priv> [--pub <pub>]` writes the pair
  (private PKCS#8 owner-only, public raw 32 bytes).
- `wisp share trust-add <pubkey-file> | trust-list | trust-remove
  <key-id-or-hex>` curates local trust; removing a key is the
  revocation story.
- `wisp share export --key <priv> --out <file> [--days N]
  [--project-dir <dir>]` signs the coding loadout catalog (plus
  project-local plugins; default lifetime 30 days, max 366).
- `wisp share verify --in <file>` authenticates against local trust
  and reports signer, window, and entries without staging.
- `wisp share import --in <file> [--project-dir <dir>]` is the
  headless dry run: verify plus merge-check, reporting what would
  stage and persisting nothing (a headless run has no live loop).
- `/share export|import|verify <file>` is the session commit: export
  signs the shareable slice of the live catalog, import verifies
  and stages through the normal catalog-build path plus a loop
  reopen, verify reports.

Round-trip export→verify→import is covered with no central registry
code (`share_round_trips_export_verify_and_import`,
`share_verify_refuses_a_tampered_envelope`,
`share_verify_refuses_an_unknown_signer`,
`share_import_stages_verified_tools_and_refuses_the_rest`).

## Operator surface (`wisp fleet run|status|promote`)

The library spawns and observes; the CLI is the operator's hands.
`wisp fleet run --dir <dir> [--sessions N] [--concurrency C] [--turns M] [--tools a,b] [--project <repo>]`
spawns the fleet (default 4 sessions, 4 turns each, one `fleet/echo`
fixture tool), watches it while it runs, persists each `SessionReport`
as a row in `<dir>/fleet-status.tsv`, and prints the same rows plus a
summary line. `wisp fleet status --dir <dir>` re-reads the persisted
rows without touching a journal — an inspection never materialises a
fleet. Exit 0 is every session opened clean, 1 is an interruption or failure
(or a read that failed), 2 is a refusal that wrote nothing. Covered end
to end with no frontend code
(`fleet_run_renders_one_row_per_session_and_status_replays_them`
plus refusal and virgin-dir negatives).

`--project <repo>` makes the workers real: each session runs on its
own worktree (branch `wisp/<session>`, beside the repository) with an
executor rooted at that tree — `fs/*` calls dispatch to the file
tools, everything else is unavailable — and each finished branch
merges back under one fleet-wide merge lock. The journals stay under
the fleet dir. The supervisor delegates the trees, not the machine:
scripts can only write files under their own tree, and the
commit/merge plumbing is fixed worker code, not script input.

### The pool

`--concurrency` is how many workers may run at once. The briefs queue
and a worker takes the next one when it finishes, so the fleet's
resident cost is the **pool's** and not the session count's.

That is the whole point of the flag. A fleet of a hundred agents is a
hundred agents' worth of resident bytes when every one of them is open
at the same moment, and that is the thing a machine cannot hold. The
pool is the lever that turns "how many agents can I run" from a
question about the machine's memory into a question about the
operator's patience.

The width is a cap, not a demand: a fleet of four with a pool of eight
runs four, and a pool wider than the fleet is the fleet's own width.
A pool of zero is refused — a fleet with no workers is a fleet that
never runs — and so is a pool wider than `MAX_CONCURRENCY`.

`--project` gives each brief a worktree and serializes merges into the
project. The cap governs active workers while the fleet can hold up
to 100 queued and active sessions in total.

Ctrl+C (`SIGINT`) requests a cooperative stop. Briefs still queued
receive a cancelled status row and never open a journal. Active loops
stop at a cancellation checkpoint and finalize their interrupted turn
with a durable cancelled turn marker; if a tool was admitted and still
in flight, the loop records a durable Unknown settlement. Worktree setup
and landing operations already underway can run through their existing
deadlines. An interrupted turn leaves its worktree available for inspection.
The CLI joins the pool, publishes the final rows and completion marker,
then exits with status 1. A status follower can read that final snapshot
and exit normally. Cleanup releases every session writer lock, so a
later fleet run can reacquire the old session root.

### The state machine

One word per worker, and the word says what the operator should do
next. `SessionReport::state()` derives it:

| state | when |
| --- | --- |
| `failed` | the session never opened, or the run broke |
| `waiting-for-human` | a call the policy asked about went unanswered — in a headless fleet, nobody answers, so the worker is left waiting for a person |
| `queued` | the brief has not had its turn yet — the pool is full. This is not a failure and not a run |
| `cancelled` | the brief was cancelled before it started |
| `running` | the run has not finished yet |
| `done` | the run completed |
| `verifying` | the run stopped without delivering — out of turns, out of budget, or cancelled. The work is unfinished and unproven, which is not the same as broken |

The order of the answers is the order of the operator's questions: a
denial outranks the run's own completion, because the denial is the
thing that needs a person even when the turn ended.

### The rows are the fleet now

Every session is a row from the first moment: **queued** before a
worker picks it up, **running** while it runs, and carrying its
outcome when it finishes. `FleetObserver::poll()` returns the fleet's
current rows — one per session, the latest of each — so a caller
watches a fleet rather than a stream of events it has to fold.

`wisp fleet run` writes `<dir>/fleet-status.tsv` as the fleet moves, so
a supervisor in another shell sees the workers it has now and not only
the ones that will be left when the last brief finishes.

The counters are `-` while the fleet cannot see them. A running worker
has done calls the fleet has no count for, and a zero there would be a
number the table invented: absent is not zero.

### The viewport

`wisp fleet status --dir <dir> --table` renders **one aligned row per
worker** — `WORKER STATE TURNS SETTLED FAILED DENIED NOTE` — which is
the shape a hundred workers need: one line each, the state in a
column of its own. The rows (`wisp fleet status --dir <dir>`) keep the
key/value form and carry `state=` beside the counters.

`wisp fleet status --dir <dir> --table --follow` makes that viewport
**live**: the rows file is the fleet's record and the fleet writes it
as it runs, so the table can be watched rather than re-read by hand.
On a terminal it is repainted in place — the cursor goes back over the
rows the last paint wrote, so the table updates where it is instead of
scrolling past. On a pipe each changed table is appended instead,
because a piped stdout is a script and a script must not be handed a
screen full of escapes.

The watch ends on the fleet's own word: the rows file carries a `done`
marker once every worker has stopped, so the follower ends by itself
rather than waiting for an interrupt that would be the operator's only
other way out. A fleet that has not started yet is waited for, the way
`wisp events --follow` waits for a root that has not appeared.

`docs/reviews/live-fleet-viewport.txt` is one frame of the live
viewport, taken from the shipped binary on a real terminal: a worker
that finished with its counts, a worker still running, one still
queued, and one waiting for a human — with the command that opens it
in the `NOTE` column.

The table shows no memory column, and that is honest: the fleet's
workers are threads of one process, so the tree's resident bytes are
the fleet's, not a worker's. The per-worker number belongs to the
queue's stream, where each item records the tree that ran it, and to
a fleet that runs each worker in its own process.

### Promotion

`wisp fleet promote --dir <dir> <session>` opens the session the
worker actually ran — **that worker's own root**, and therefore its
own journal, never a new session in a new root that would look like
the same worker and carry none of its history. A root that does not
exist, or that ran nothing (no journal under it), is refused.

A piped stdout is a script, and a script must not be dropped into an
interactive session, so the piped form prints the command (`wisp chat
<root>`) instead of running it. On a terminal it runs it.

The table's `NOTE` column carries that command for the worker that
needs a human, so the operator never leaves the viewport to find it.

## Where the proof lives

- `crates/fleet/tests/fleet.rs` — the state machine: a worker whose
  asked call went unanswered reads `waiting-for-human`, and the denial
  outranks the run's own completion
  (`a_worker_whose_call_waited_for_a_human_reads_waiting_for_a_human`);
  a worker that ran out of turns reads `verifying`, not `failed`
  (`a_worker_that_ran_out_of_turns_reads_verifying`); a finished
  worker reads `done` and a broken one `failed`
  (`a_finished_worker_reads_done_and_a_broken_one_reads_failed`); and
  a fleet whose briefs do not match its workers is refused
  (`a_fleet_whose_briefs_do_not_match_its_workers_is_refused`); every
  session is a row from the start and a brief with no worker is
  **queued**, not failed
  (`every_session_is_a_row_from_the_start_and_a_queued_one_is_not_a_failure`);
  and the pool bounds the workers that run at once
  (`the_pool_bounds_the_workers_that_run_at_once`). Cancellation and
  recovery repeat under the supervisor contract: a cancel settles the
  active worker durably, the released root reacquires and completes,
  a second cancel during that recovery stops it again the same way, and
  the root releases once more
  (`cancellation_and_recovery_repeat_under_the_supervisor_contract`).
- `crates/cli/tests/fleet.rs` — the shipped binary: the viewport
  shows one row per worker with its state
  (`the_fleet_table_shows_one_row_per_worker_with_its_state`), and
  promotion opens the session the worker actually ran — its own root,
  with its own journal
  (`promoting_a_worker_opens_the_session_it_actually_ran`); the fleet
  runs with a bounded pool and the pool's own bounds are refused
  (`the_fleet_runs_with_a_bounded_pool`), and a queued worker is a row
  and not a failure
  (`a_queued_worker_is_a_row_and_not_a_failure`); the live viewport
  watches a fleet that starts after it and ends when the fleet says it
  is over
  (`a_fleet_status_follower_watches_the_fleet_and_ends_when_it_is_done`).
  Promotion also preserves what the fleet cultivated: a cultivating
  worker's merged branch stays merged in the destination repository,
  the worker's own journal stays readable, and promoting neither resets
  the merge nor dirties the repository
  (`promoting_a_cultivating_worker_preserves_the_worker_result_and_destination_changes`).
- `crates/cli/src/fleet.rs` — the argv grammar: `--table` belongs
  to `status` and a session to `promote`
  (`plan_takes_a_table_only_for_status_and_a_session_only_for_promote`),
  and the rows carry the state
  (`rows_render_opened_unopened_and_summary`).
