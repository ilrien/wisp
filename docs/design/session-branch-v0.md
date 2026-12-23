# Session branches (v0)

A branch is a **parent pointer on the turn markers**.

The journal is linear and append-only: frames go in the order they
happened and nothing is ever rewritten. That is what makes the journal
durable, and it is also what makes a branch hard — a linear log has
one path, and "try that again differently" needs a second one.

So the turns of a session are a **tree** whose shape lives in the
journal, and the tree is read out of the markers the loop already
writes.

## The marker

A turn marker is a `Custom` frame, schema `eve/loop-turn-v0`, written
at the end of every turn and committed with it. Its payload is:

```
turn=<N> outcome=<word> parent=<p>
```

- `<N>` is the turn's number. Turn numbers count the turns of the
  journal: 1 for the session's first turn, and every later turn gets
  the next number, whatever branch it is on.
- `<word>` is how the turn ended: `completed`, `output-bound`,
  `cancelled` or `quota-halted`.
- `<p>` is the **journal sequence** of the marker the turn descends
  from, or the word `root` for a turn that descends from nothing.

The parent is a *sequence* and not a turn number, because turn numbers
are journal-wide and the two branches of one fork point would
otherwise share a number. A sequence is dense, unique and never
reused, so it names one marker for good.

**A marker without a parent is a root.** A journal written before the
parent pointer existed carries markers with no `parent=` field, and a
reader must not refuse them: refusing would make an old journal
unreadable, which is a worse failure than reading it as the linear
chain it was.

## The tree

`looplib::TurnTree` is the tree those markers describe:

- `path_to(marker)` walks up the parent pointers and gives the
  ancestors of a turn, oldest first. A marker whose parent is not in
  the tree is a root of its own chain, and the walk stops there rather
  than guessing where the chain began.
- `newest()` is the tip of the path the session continues on. Every
  marker descends from the one before it unless a fork redirected it,
  and a fork's marker is newer than the branch it left.
- `abandoned_by(fork_at, current)` gives the turns a fork leaves
  behind: the turns of the current path that are **not** ancestors of
  the fork point.

## Forking

`/fork <turn>` moves the session's tip to the named turn. The next
turn descends from it.

Nothing is rewritten. The path the session leaves keeps its own turns
in the journal, with their own markers — a branch **keeps** the
abandoned path rather than replacing it, so the original path is
still reachable and the tree can describe both.

The rule is one rule, read two ways:

- Forking **back** to an earlier turn of the current path abandons
  everything after it.
- Forking **into** an abandoned branch abandons whatever the current
  path did past the common ancestor, and resumes the branch.

A fork from a frame that is not a turn marker is refused by name
(`ForkError::NotATurn`): a branch that starts somewhere the tree
cannot describe is not a branch.

## The summary of an abandoned branch

A branch that is left is **summarised**, and the summary is what says
what that path was doing without re-reading it.

The summary is a `Custom` frame, schema `eve/loop-abandoned-v0`. Its
payload is a header line and then the summary:

```
turns=3..5 count=3
Added the parser, then its tests; the branch was left to revisit the error paths.
```

The header names the turns the summary covers, so a reader knows
*what* is being described and not only that something was.

The summary is **narrative the model writes**, with the ledger as
its fallback. The fork hands the abandoned turns to the live model
through the same compact-policy machinery `/compact` uses: the
policy's prompt carries each turn's lines with exact byte counts, the
session's own adapter answers, and the returned prose becomes the
payload after the header. The ledger — one line per turn, saying what
was asked and what came back, claiming no more than the journal
holds — still ships underneath: when the model writes nothing (no
live pair, a refusal, a wire failure), the ledger is the summary, and
the strip says so. Either way the summary is committed on its own: a
fork is a deliberate act, and a summary that only reached the disk
with the next turn would be lost if the operator closed the session
there. The summary turn's usage is journalled like any other; there
is no billing hole.

The summary is also **carried into the next turn's provider context**,
in an `<abandoned-branch>` note. The journal is where the summary is
kept; the note is what the model reads, because a fork is not a thing
that happened to the transcript — it is what the session continues
from.

## `/clone`

`/clone <path>` duplicates the session root into a fresh directory:
segments, goals, and assets travel; the supervisor channels, the
lock, and the checkpoints stay behind. The target must not exist — a
clone never merges — and a failed clone removes its partial copy
rather than keeping it. The copy opens through the normal
`create_or_recover` path, so it continues from the shared tip (and a
mid-turn torn tail heals the way a crash tail does); the original is
untouched by whatever the copy does next.

## `/tree`

`/tree` prints the turns as a tree: one row per turn, oldest first,
with the turn's outcome, the turn it descends from, and two marks:

- `current` — the turn the session continues on.
- `abandoned` — a turn that is not on that path.

```
tree: 6 turn(s), continuing from t6
  t1 completed  parent root
  t2 completed  parent t1
  t3 completed  parent t2
  t4 cancelled  parent t3  abandoned
  t5 completed  parent t4  abandoned
  t6 completed  parent t3  current
summaries of abandoned branches:
  turns=4..5 count=2
  turn 4 cancelled; you: try the other way; assistant:
  turn 5 completed; you: again; assistant: worked
```

The view is bounded: the newest fifty rows are shown and the count of
what was left out is said out loud. A truncated view that does not say
it is truncated is a lie.

The summaries are read only when the tree has branches to describe: a
session with no branches pays no second walk of the journal.

## What this is not

- **Not a snapshot.** A snapshot restores; a branch continues from.
  Nothing here rewrites history, and nothing here undoes a turn.
- **Not a second journal.** A fork does not copy the transcript into a
  new file. Copying a gigabyte-scale journal per fork is exactly the
  cost the scale work is trying to remove, and the branch's frames are
  already in the journal.
- **Not a model-written narrative.** The summary is a ledger of the
  journal's own facts. A model-written summary of the abandoned branch
  is still to come; when it lands it replaces the body of the summary,
  and the header and the frame stay as they are.
- **Not a second truth.** The tree is read out of the journal. There
  is no separate tree file, and nothing keeps the two in step.

## Proven

- `crates/loop/tests/loop.rs` — `a_fork_makes_the_next_turn_descend_from_an_earlier_marker`,
  `a_fork_from_a_frame_that_is_not_a_turn_is_refused`,
  `the_summary_of_an_abandoned_branch_is_journalled`.
- `crates/cli/src/session.rs` — `a_fork_leaves_the_branch_it_left_summarised`:
  a fixture forks from a mid-session turn, makes a different turn, and
  asserts the original path is still reachable, that the fork's
  summary names what the abandoned branch was doing, that the turn
  after the fork carries the summary, and that `/tree` shows both
  branches.
