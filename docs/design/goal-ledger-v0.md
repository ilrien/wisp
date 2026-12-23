# Session-owned goal ledger (v0)

Status: implemented in `goals` for R3 (roadmap Phase 3,
"session-owned goal/checkpoint workflows"). This is a host-side
orchestration contract over the existing journal substrate, not a
provider adapter or a sandbox. The session owns the ledger; the
ledger owns nothing shared.

## Contract

A session opens a `GoalLedger` rooted at `<session-root>/goals/`.
The ledger is a locked segment journal using the core envelope
types, so replay, recovery, and quota behavior are the substrate's,
unchanged. The live turn journal stays locked by the loop; goals
never contend with it.

`open(objective)` performs these steps in order:

1. Reject unless no goal is currently active: one active goal per
   session. A terminal `GoalCompleted`/`GoalBlocked` record must
   close the active goal before another opens. **Replay enforces the
   same rule**, and that half needed its own fixture: the existing one
   drives the API, where `open_goal` refuses before anything is
   written, while a journal holding two `opened` records with no
   terminal between them is what a partial write or a hand-edited file
   looks like. The replay check is the one that matters on resume, and
   without it the second `opened` silently replaces the live goal and
   advances the mint counter, so the next `goal/open` mints `goal-3` and
   skips an identity nobody used
   (`a_second_opened_record_while_a_goal_is_active_fails_replay`, which
   also pins the half that keeps the guard honest: two opens separated
   by a terminal one are ordinary history, and a resumed ledger
   continues minting without a gap).
2. Validate the objective against the byte bound and mint a
   `goal-` prefixed identity.
3. Commit `GoalOpened` before returning. No goal without a record.

`report(percent, current, next)` validates the active goal, bounds
every field, and commits `GoalProgress`. `complete()` and
`block(reason)` commit the terminal record; afterwards no goal is
active. Terminal records are final: reporting against a terminal
goal fails without journaling.

Progress records may name a checkpoint. The name is advisory: the
ledger checks only the name shape, never the snapshot's existence
(`a_checkpoint_ref_is_shape_only_and_bounded_at_sixty_four_bytes`).
That is structural as much as behavioural: the validator takes a `&str`
and has no path to check against, so existence is not a question it can
ask. The shape itself is pinned at both ends — 1..=64 bytes of
`[A-Za-z0-9._+-]`, exactly 64 admissible and 65 not — because that shared
surface is the whole reason `cli` can delegate rather than keep a
second copy that drifts.
Checkpoint truth lives with the checkpoint store. There is one rule
for both sides — `goals::valid_storable_name`, 1..=64 bytes of
`[A-Za-z0-9._+-]` — and `cli`'s `/checkpoint` delegates to it, so
every name the store accepts is a name a goal can cite. (The two used
to disagree on `+`, and a checkpoint stored as `build+1` could not be
cited.)

## Bounds

- goal identity: `goal-` prefix plus 1..=64 shaped chars;
- objective: 1..=4096 bytes;
- progress `current`/`next`: each 0..=1024 bytes;
- percent: 0..=100;
- block reason: 1..=512 bytes;
- encoded record: one journal frame, hex-encoded text fields.

## Durable wire form

All lifecycle facts are `EventKind::Custom` envelopes with plugin
`goals` and schema `eve/goal-ledger-v0`. The body is a
versioned, space-delimited field record; text fields are hex
encoded so spaces, newlines, NUL bytes, and delimiter characters
cannot alter parsing. Records commit individually and replay in
sequence order. Unknown or malformed records from this plugin fail
replay with a typed error rather than being silently skipped
(`corrupt_body_fails_replay`), while another plugin's records in the
same journal are ignored (`foreign_plugin_records_are_ignored`).

A record that is *well formed* but names the wrong goal is the same
kind of corruption, and it was the one shape no fixture produced: the
two above forge a bogus `kind` and a foreign plugin, so neither yields
a record that parses cleanly and merely points elsewhere. Replay
therefore checks the goal identity on every `progress` — the completed
goal, and a well-formed id that was never opened
(`a_progress_record_naming_another_goal_fails_replay`). The second case
is the sharper one: a guard written as an *ordering* comparison ("refuse
only when the named goal sorts first") passes a fixture that only
forges a lower-numbered goal. Without the check the replay is silent
and destructive — a `progress` for another goal lands on the live one
and overwrites its percent, current and next, so the ledger claims a
goal is 90% done when its own record says otherwise.

## Import and resume

Opening a ledger over an existing `goals/` dir replays it: the
active goal (if any) and its latest progress are reconstructed
exactly. This is the Pi-GLLA-shaped import — a resumed session
recovers its goal state from the journal, never from memory. A
crash before a record commits leaves the earlier state intact.

## Restore, recovery, and the live root

Goals and checkpoints are session state, so they follow the **live
root** — never the root a session happened to open with. Two
consequences, both decided 2026-09-27:

- **A successful `/restore` rewinds goal progress recorded after the
  restored point.** A checkpoint captures the turn journal *and* the
  goal journal, and a restore writes both back before the ledger is
  reopened from the restored bytes. A goal that reported 90% after the
  snapshot reports whatever it had reported at the snapshot; a goal
  opened after the snapshot is not there at all. The restored
  transcript and the goal can no longer disagree about what has
  happened. A checkpoint written before the goal journal joined the
  snapshot carries segment files only: it rewinds the journal it names
  and leaves the goal journal untouched, and the restore line says
  which happened.
- **Restore recovery reattaches both.** When a failed restore moves
  the live root (a fresh sibling recovery root, or the parking
  directory kept as a last resort), the ledger is reopened at the new
  root and the checkpoint store is re-read from it. The recovery root
  carries the goal journal it was materialized from, so the active goal
  survives the move; a root with no checkpoint store claims no
  snapshots, because a snapshot from the old root describes a journal
  it was not taken from. Nothing is migrated across roots: the
  transaction names the new root and the checkpoint count that came
  with it.

A ledger that cannot be opened at the live root leaves the session
without one: `/goal` refuses with a named reason rather than writing
records into a directory nothing reads. Reopening the session
reattaches it.

## Durable checkpoints

Named checkpoints persist under `<session-root>/checkpoints/`,
one directory per checkpoint name holding every segment file's
bytes verbatim — one subdirectory per journal (`segments/`,
`goals/`), so a restore rewinds the turn journal and the goal
journal to the same point. Writes are atomic (staging directory
with `create_new` temp files plus per-file `fsync`, subdirectory
sync, and a single rename of the finished snapshot into place);
restores keep the existing semantics (snapshot files written back,
postdating segment files removed, `*.lock` sidecars untouched).
Checkpoint directories load at session open so `/restore` survives
restarts. A checkpoint directory that fails to read fails the
restore loudly; the session itself still opens. A snapshot
subdirectory this build does not recognize is refused with a notice
rather than restored blind.

## Repair: one command, fail-closed open

A `goals/` journal that no longer opens is a **fail-closed**
condition, not a degraded one. `ChatSession::open` refuses the whole
session with `goal ledger open failed: …`: a ledger that opened
without replaying its records would report no active goal and then
journal every later `/goal` record as if nothing had come before,
so a corrupt ledger would stop governing the goal *and* keep
answering. Silence about an unprovable goal is the failure mode this
contract refuses.

The cure is one supported command, and it is deliberately not a
session command — a session that cannot open is exactly the case
that needs it:

```
wisp goals quarantine [session-root]
```

It renames `<root>/goals` aside to
`<root>/goals.quarantined-<nanos>-<pid>` and prints the new path.
Before that command runs, the corrupt ledger has a different and stricter
posture, and the two states must not be confused. Every `goals` verb —
`status`, `progress`, `cursor` — exits non-zero, prints **nothing on
stdout**, and names both the unreadable file and the repair on stderr. It
must never report *no active goal*: the ledger being unreadable says
nothing about whether a goal exists, and telling an operator there is
none would send them to create a goal that already exists
(`a_corrupt_ledger_fails_closed_with_the_repair_named`). That sentence is
only true *after* quarantine, where the directory has been renamed aside;
before it, silence on stdout and a named repair are the honest answer.

The next open succeeds with **no active goal**; the bytes stay in the
session root (still quota-accounted, never deleted) so the operator
can read them or rename the directory back once the journal is
understood. Nothing is repaired automatically, no record is
recovered, and the command never touches the turn journal: a corrupt
*turn* journal has no such path and still refuses the open. That
boundary is asserted rather than trusted
(`the_goal_repair_never_repairs_a_corrupt_turn_journal`): a root
whose `segments/` is deliberately corrupted still quarantines its
goal ledger cleanly, leaves the damaged segment byte-for-byte as it
found it, and then still refuses the open with a *loop* journal
message and no mention of a goal. The repair already acquires the
turn journal's lock, so a "while we are here" widening that also
swept a damaged `segments/` aside would leave the operator believing
their goal ledger was the problem while the corruption with no
supported cure was quietly moved out of the way too.

The repair holds both the turn journal's and the goal journal's
kernel locks across the rename and refuses while either is held —
renaming under a live `wisp` would leave its writer holding a path
that no longer exists. The refusal is for a lock that *stays* held:
a lock recorded under this process's own pid is the inherited-fd
signature (a sibling's `!` spawn inherits every open lock fd
process-wide until it execs) and is waited out for a bounded five
seconds, because failing the one supported cure on a lock that clears
milliseconds later helps nobody
(`the_goal_repair_waits_out_a_transient_inherited_lock`). A different
pid is a genuinely live session and still refuses immediately, which
is what keeps the refusal fail-closed. Both halves are asserted
separately, because a
live session holds the two locks together and its refusal alone cannot
say which one stopped the rename: a live session
(`the_goal_repair_refuses_while_a_session_holds_the_root`) and a goal
journal held with no session around it
(`the_goal_repair_refuses_while_only_the_goal_journal_is_held`). It
refuses a root with no ledger ("no goal ledger at …") and exits
non-zero, so a script cannot read a no-op as a fix
(`the_goal_repair_refuses_a_root_with_no_ledger`). Two repairs never
collide: the name carries a nanosecond timestamp and the pid, and a
name already taken gets a counter. Only the first half is reachable
from a fixture — asking for a name, taking it, and asking again gets
a *different* timestamp, so no test can drive the counter branch, and
none claims to. Treat the counter as a defensive backstop for a
same-nanosecond repeat rather than as tested behaviour; what is
tested is the property it serves, that two repairs of one root move
the ledger aside twice.

Because the quarantined directory is ordinary session state for
the quota walk, its bytes stay accounted against the session budget
until the operator removes them. It is **not** part of any journal,
so no checkpoint captures it and no restore brings it back: the
repair moved it out of the ledger's life, and only the operator's
own rename can put it back. The snapshot walk is pinned to the two
journal directories and skips subdirectories, so the second half is
asserted rather than assumed — a fixture quarantines a real ledger,
writes a checkpoint across the repair, and restores it, requiring
that the snapshot names no `goals.quarantined-*` entry and that the
live journal is not the quarantined bytes
(`a_quarantined_goal_ledger_is_never_captured_by_a_checkpoint`).
Widening the walk to all session state would otherwise restore the
very corrupt ledger the repair removed, silently re-breaking the
next open. Note that a reopened session does create a *fresh* empty
goal journal, so "the repair held" means the live journal is not the
quarantined bytes, not that `goals/` is absent.

## Reading the ledger from a shell

A session owns goal mutations. Everything *else* — an operator at a
prompt, a script, or an orchestrator on the next step — needs the same
facts read without a workbench, and needs them most exactly when a
session will not open at all. So three read-only verbs sit beside the
repair, on the same argv-only surface:

```
wisp goals status   [session-root] [--json]   # the active goal: id, objective
wisp goals progress [session-root] [--json]   # its latest progress report
wisp goals cursor   [session-root] [--json]   # where the journal stands
```

All three go through `goals::GoalLedger` — the same reader
`ChatSession` uses, opened with the same session and branch identity —
and none of them can journal: there is no verb here that opens,
reports, completes or blocks a goal. The cursor is the ledger's
`cursor()`, the writer's high-water, which is the sequence a reader
resumes after; it survives a reopen, and an empty ledger reports no
cursor rather than sequence 0.

Two rules the reads are built around:

- **A ledger that will not open is unreadable, not empty.** "no active
  goal" from a journal that could not be replayed is exactly the
  silence about an unprovable goal this contract refuses elsewhere. A
  read that cannot replay exits **1**, says the ledger at
  `<root>/goals` is unreadable, and names the repair; with `--json` the
  same failure is `{"error":"goal-ledger-unreadable","message":…,"repair":"wisp goals quarantine <session-root>"}`
  on stderr, where `repair` is the command itself rather than a
  sentence, so a script can print or run it. Usage errors exit 2 —
  and obey the same discipline: a mistyped verb, an unknown flag, a
  missing verb or a surplus argument all print **nothing on stdout** and
  put `usage: wisp goals` on stderr
  (`a_mistyped_goals_line_is_a_usage_error`). Uniform silence on stdout
  across both failure classes is the part worth relying on: stdout
  carries data and nothing else, so a caller can parse it without first
  checking which kind of failure occurred.
- **Reading a root with no ledger creates nothing.** A verb that stopped
  only after the journal existed would materialise a ledger as a side
  effect of looking at one, and the next read would look like there had
  always been a goal there. The absence is reported as its own state
  (`no goal ledger at <path>`, `"present":false`) rather than as an
  empty ledger.

`--json` prints one object per line on stdout, carrying the same facts
as the text form: `status` reports `active` (or `null`),
`progress` reports the last `Progress` record **in durable journal
order** (not the in-memory projection) and `null` when the active goal
has reported nothing yet, and `cursor` reports `cursor` plus `records`.
Every answer also carries `present`, so a missing ledger is
distinguishable from an empty one. Every value is escaped, so an
objective full of quotes cannot forge a field.

## Approval surface: decided, unwired

The crate exposes registry metadata for host approval catalogs:
`goal/open`, `goal/report`, `goal/complete`, `goal/block`
(`manifest()`, `descriptors()`). These descriptors do not create a
runner; execution remains session-owned and therefore testable with a
fresh ledger.

**Decision (2026-09-28): they stay unwired, and no host in this
repository registers them.** The cost of that choice is stated here
rather than left as "out of scope", because the two branches cost
different things and only one of them is a bug.

Wiring them is *not* the large job an earlier draft of this record
implied. The routing seam exists — a host stages tool contributions,
builds a `ToolCatalog` from descriptors, and the loop dispatches a
catalogued name to a `ToolExecutor` — and the approval surface exists
too. A host that wants all four does three things: stage
`goals::manifest()` and activate it, extend its catalog with
`goals::descriptors()`, and add four executor arms that decode the
args and call `open_goal`/`report`/`complete`/`block` on the session's
own ledger. That is a bounded change of plumbing, not a redesign —
which is precisely why it is a decision rather than an accident waiting
to happen.

What makes it a *decision* instead is trust. Every one of the four is a
fact about the goal the model is working on, and two of them
(`goal/complete`, `goal/block`) are the model asserting a terminal
verdict about its own objective. A ledger whose terminal record can be
written by the thing under supervision stops being evidence of anything.

The approval seam can gate this, but it does not by default, and the
default is what ships. A session builds its policy with
`PolicyRule::Allow` and installs per-tool `Ask` rules only for the
destructive tools; an operator moves the default with
`/policy allow|ask|deny`, which persists per session root. So a host
that wired these four and added no rule of its own would hand a model
an unattended pen on the control plane — the fresh-session case
`safety-yolo-v0` already describes. A host that *did* add
`goal/* → Ask` would be doing something defensible, and it would still
be giving the control plane a second writer, one of them the thing
under supervision. The `/goal` command has neither problem by
construction: the operator types it, and the ledger commits the record
before the command returns.

**The cost of staying unwired**, stated plainly: the four names are
inert metadata, and a host that reaches for them gets a loud refusal
rather than a broken tool. A host that adopts `descriptors()` without
staging the manifest cannot build its catalog at all —
`ToolCatalog::build` refuses an uncommitted tool by name — and a host
that stages the manifest but never writes an executor arm gets a
catalogued tool that fails at dispatch. Meanwhile a supervisor that
wants goal facts inside a session has no in-turn surface for them,
only the argv reads (`wisp goals status|progress|cursor`) and
`/goal status` in the session. Neither is a correctness problem, and
both failure modes are loud rather than silent — which is what keeps
this a decision rather than a defect.

**What flips it.** A host that needs goal visibility from inside a turn
should expose the *read* half first: a `goal/status` descriptor over
`GoalLedger::active()`, `records()` and `cursor()`, which is what the
argv reads already do and which asserts nothing on the model's behalf.
Moving the mutations needs a deliberate trust decision on its own terms:
which lifecycle facts a model may write, and which per-tool `Ask` rules
stand in front of them.

**How the decision is kept true.** Three tests pin it, so it cannot rot
silently and a future adopter has to come here first:

- `the_descriptors_are_refused_until_a_host_stages_the_manifest`
  (goals): `ToolCatalog::build` refuses the four against a registry
  that never staged them, and yields exactly the four once the manifest
  is staged and activated. Advertised metadata cannot become a
  model-callable tool by accident.
- `no_session_catalog_offers_a_goal_tool` (cli session): neither
  the host catalog nor the three coding-loadout members carries a
  `goal/*` name.
- `a_model_cannot_reach_a_goal_mutation_through_the_executor`
  (cli session): all four names reach an executor with no arm for
  them, are refused, and stage no output — so even a catalog mistake
  cannot let a model open, complete or block a goal mid-turn.

## Non-goals for v0

Cross-session goals, goal migration between sessions, autonomous
goal creation by a child, and any wall-clock deadline claim. A
host that schedules work against goals adds its own
cancellation/deadline mechanism in the same trust class as other
tool execution.
