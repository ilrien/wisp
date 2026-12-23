# The claim loop, pointed at the TUI contracts

Status: process, not a contract. Nothing here describes behaviour that
ships. This file is the **specification the improvement loop runs from**:
what it iterates on, what it counts, what one turn looks like, and which
claims are still open. The behaviour itself lives in
`docs/design/tui-chat-v0.md` and `docs/design/tui-read-v0.md`.

## What changed, and what did not

The loop ran 289 iterations against
`docs/design/implementation-backlog.md`, walking *every* design doc for
a claim no test bites. Its target opened "Iterate against
`docs/design/implementation-backlog.md` by making design-doc claims
test-asserted, one focused iteration at a time."

It is now pointed at two documents. Everything else about it — the
per-turn procedure, the rule for what counts as progress, the
non-negotiables, and above all **the metric** — is unchanged, because a
re-point and a re-measure are two different decisions and only one was
made.

## Target

The text the loop runs on. Paste it verbatim; the gate asserts the two
contract docs are named in it. Start a loop with this target and the
metric below (`direction: max`), and re-point a running one by refining
it to the same two — the metric is not part of a re-point.

> Iterate against `docs/design/tui-chat-v0.md` and
> `docs/design/tui-read-v0.md` by making their claims test-asserted, one
> claim per turn. Each turn: (1) take the **next open entry** from the
> queue below and only that one — a turn that takes two asserts neither;
> (2) verify the claim against the code, not against the doc; (3) add a
> NEW test that bites — one that fails if the behaviour regresses — or,
> when the code does not support the claim, correct the claim to match
> the code instead of inventing behaviour; (4) mark the entry done the
> way **Queue conventions** below says — `closed by \`the_test\``, or
> `corrected: "the words now in the doc"` for a claim the tree
> contradicts — or leave it open with the reason recorded in the doc;
> (5) cite that test in the doc next to the claim, or make the
> correction say what it changed; (6) run that crate's tests and keep all
> five gates green. A turn counts ONLY if it
> adds a new biting test or corrects a false claim — citing a
> pre-existing helper, renaming, reformatting, or adding a test that
> passes either way is NOT progress and must not be reported as one.
> Non-negotiables: the protocol v0 ABI stays frozen;
> `docs/community/plugin-guide.md` keeps its quoted frames, limits, and
> codes exact; `dist/` and `vendor/` stay tracked (never let a tool
> "clean" them); builds are locked and offline; production code uses
> `.expect("reason")`, never `.unwrap()`; every crate carries
> `[lints] workspace = true`; no network, registry, publish, or remote
> distribution; docs stay honest (no sandboxing, certification, or
> isolation claims beyond what ships). Run `bash scripts/verify.sh` and
> `bash scripts/test-gates.sh` before declaring a turn landed.

## Metric — unchanged

Verbatim, byte for byte, in a fenced block so no one re-wraps it:

```
grep -rho 'fn [a-z_][a-z0-9_]*' crates --include='*.rs' | awk '{print $2}' | sort -u > /tmp/wisp-loop-fns.txt; grep -ho '`[a-z][a-z0-9_]*_[a-z0-9_]*`' docs/design/*.md | tr -d '`' | sort -u | grep -F -x -f /tmp/wisp-loop-fns.txt | wc -l
```

Direction: **max**. It counts the backticked snake_case identifiers in
`docs/design/*.md` that name a real `fn` somewhere under `crates/`, so
it rises when a doc gains a citation to a test that exists and falls when
one is deleted.

It was deliberately left alone. Narrowing it to the two TUI docs would
have made the number describe the loop's new scope, and the count would
then have to be compared across a definition change — the plateau stop,
the best value and every iteration's delta are all read against one
measure, and there is no honest way to read an old best value under a new
one. Asserting a claim in either TUI doc still moves this number, because
both live in `docs/design/` and every fixture is a `fn` under `crates/`.
Changing the metric is its own decision, on its own turn, and it is not
this one.

## One turn

The target says it; this is the shape a turn actually takes.

1. `bash scripts/tui-claim-queue.sh` prints the first open entry and how
   many are left.
2. Read the anchored line and its paragraph, then read the **code**, not
   the doc, to decide what is true.
3. Write the test in the crate that owns the behaviour — fixtures in
   `crates/tuilib/tests/`, assertions in the module's own `#[cfg(test)]`
   block, driver-level fixtures in `crates/cli/tests/`. When the code
   does not support the claim, correct the doc instead: rewrite the
   sentence first, then close the entry in the correction form quoting
   what it now says. Do not invent a test to have something to cite.
4. Mark the entry `- [x]` and close it one of the two ways below: `closed
   by \`the_test\`` when a fixture bites, or `corrected: "the words now in
   the doc"` when the claim was false — for which those words must be in
   the doc and the words it quoted must no longer be.
5. Cite that test in the doc next to the claim, or make the correction say
   what it changed.
6. `bash scripts/verify.sh && bash scripts/test-gates.sh`.

An entry is only done when the test **bites**: break the behaviour on
purpose, watch the gate fail, put it back. A test that passes either way
is not an assertion and does not close an entry. A correction is done when
the doc says what the tree says, the entry quotes what it now says, and
the words the entry quoted are gone.

## The queue

Open claims, in the order a turn should take them. Each entry names the
file and line it comes from and quotes the words it is about, so an entry
cannot outlive the line it describes: the gate fails when a quoted
fragment is no longer within a few lines of its anchor.

- [x] `docs/design/tui-read-v0.md:5` — "crate is not in the tree" — the
  status block said the crate is absent and the file titled itself "not
  yet implemented". `crates/tuilib` exists and most of what follows is
  marked shipped below. Restated both to what the tree holds — the crate
  in the tree with 72 tests and 14 golden frames, `wisp tui` a command
  that runs it, every section marking its own claim — and recorded in the
  status itself that the header was written before the crate landed and
  not revisited with it, corrected: "`wisp-tui` crate is in the tree and carries this contract"
- [x] `docs/design/tui-read-v0.md:92` — "mouse capture is not enabled
  yet" — the Navigation section said the wheel was unmapped because
  capture costs scrollback selection, while the Shipped section at line
  561 says capture is asked for on entry and released first on teardown,
  and `the_wheel_moves_three_rows_and_every_other_mouse_event_is_a_no_op`
  maps it. One of the two was false. Deleted the deviation, put the wheel
  row back in the key table (`WHEEL_ROWS`, three rows, capture on), and
  cited the fixture by the row so the claim has an assertion behind it
  rather than the trade-off argument that is argued under **Shipped**,
  corrected: "wheel row is in the table because capture is on"
- [x] `docs/design/tui-read-v0.md:117` — "drawn by this surface yet" —
  the same section said the palette is not drawn and that `tui-chat-v0.md`
  lists it as not claimed. The palette shipped: `/` opens it as a modal
  overlay centred on the transcript, filters and selects like the browser's,
  and `tui-chat-v0.md` marks it **Shipped** at line 26 with three fixtures
  behind it. What that file lists as not claimed (its line 78) is *clicking*
  a palette row, not the palette — the overlay is keys-only, which is also
  what this file's own not-claimed list says. Corrected both sentences and
  cited the fixture beside the claim, corrected: "palette is drawn"
- [x] `docs/design/tui-read-v0.md:300` — "The live half is" — the doc
  says `scripts/resize-matrix.sh` resizes through the named sizes. The
  script carried 8 of the 12 in `wisp-tui`'s `NAMED_TERMINAL_SIZES` and
  said in a comment that they were "kept in step with it by hand"; the four
  it left out were `1x0`, `0x24`, `0x0` and `200x60` — every degenerate
  case the doc says the script survives, and the wide one.
  `tui-chat-v0.md:357` repeats the claim. Chose the fixture over a
  generator: the script cannot read a Rust `#[cfg(test)]` const, so the
  lists are one list only if something compares them, and
  `the_live_resize_matrix_walks_every_named_size` in
  `crates/tuilib/src/layout.rs` now parses the script's array and fails on
  either side drifting. The script carries all twelve, and both docs say
  what the walk proves — that the process is alive at the degenerate sizes,
  not that a pane reached zero columns, which is tmux's clamp, closed by
  `the_live_resize_matrix_walks_every_named_size`
- [x] `docs/design/tui-read-v0.md:385` — "cost 449 µs in total" — a
  wall-clock measurement with no gate behind it. The crate counts styled
  rows and lines counted (`test_counting`) but not rework, so nothing
  held the number that matters: that a streamed chunk re-counts one
  line. Dropped the wall-clock number and kept the structural claim with
  the counters behind it: 50 chunks re-count 50 lines, corrected: "one per chunk (`a_streamed_chunk_recounts_only_the_line_it_changed`)"
- [x] `docs/design/tui-read-v0.md:537` — "argument from the code rather
  than a" — the overlay half of the help-text comparison is retired with
  the terminal surface (`docs/design/plain-cli-v0.md`), so the sentence
  claiming the overlay comparison gates `wisp help` is gone; what holds
  the piped help text is the registry fixture that names it, corrected:
  "overlay half of that comparison is retired"
- [x] `docs/design/tui-read-v0.md:630` — "Checked on a real terminal as
  well" — mouse reporting belonged to the retired terminal surface
  (`docs/design/plain-cli-v0.md`), so the paragraph claiming a live tmux
  mouse-flag reading is gone; the pty gate now proves the prompt loop
  instead, corrected: "line session never enables mouse reporting"
- [x] `docs/design/tui-chat-v0.md:336` — "Init/restore are the only
  crossterm calls outside event polling" — the driver half of that
  sentence is retired with the terminal surface
  (`docs/design/plain-cli-v0.md`): no polling call remains for init and
  restore to be "the only calls outside of". The sentence now says the
  active CLI names no terminal crate at all, held by the renamed
  boundary fixture, corrected:
  "the active CLI names no terminal crate at all"
- [x] `docs/design/tui-chat-v0.md:245` — "exposes push-only mutation" —
  the state-transition section promises each mutator is O(chars) or
  O(1). The counters measured a *frame*, not a mutation, so nothing
  measured what the sentence promises. `append_chunk`'s re-count is now
  measured with the counters, the way the window fixture measures a
  frame, closed by
  `a_streamed_chunk_recounts_only_the_line_it_changed`

An empty queue is not the end of the work, it is the end of the *known*
work: a claim added to either contract document gets its own entry here
by hand, with the same anchor and the same quoted words, and the gate
holds that entry to the same rules as the nine above.

## Queue conventions

An entry is `- [ ] file:line — "quoted words" — what closing it takes`,
and when it is closed it becomes `- [x]`, keeps its anchor and its quote,
and ends in **one of two forms**:

- `… closed by \`the_test\`` — the fixture that bites. That `fn` has to
  exist under `crates/`, so an entry cannot be closed by a test nobody
  wrote. The claim it is about stays in the doc, because the fixture is
  what now pins it.
- `… corrected: "the words now in the doc"` — the code contradicts the
  claim, so the doc was corrected instead. A correction is the claim
  **leaving** the doc, and both halves are checked: the words the entry
  quoted must no longer be in the doc it anchors, and the words it quotes
  must be. Quoting new words while the false sentence still stands
  corrects nothing, so that is refused too.

The two are mutually exclusive. An entry that names a test *and* records a
correction has not said what it did, and a silent preference for either
reading would let a correction hide behind a test that was never run.

A correction is done in one order: **rewrite the sentence first, then close
the entry with the words it now carries.** A turn that corrects the doc and
leaves the entry open is a stale entry until it is closed; a turn that
closes the entry without touching the doc is a fiction the gate refuses.

A claim the tree contradicts cannot be closed by writing a test for the
sentence as it stands: that test would pin the falsehood, and the loop's
own rule is to correct the claim rather than invent behaviour. The entries
closed in `corrected` form are the ones the tree contradicted.

That convention is what lets the gate check the queue instead of trusting
it:

- every open entry, and every entry closed by a test, must anchor a line
  that still contains its quoted words;
- every entry closed as a correction must have those words gone from that
  line and its own quoted words present there;
- every checked entry must close in one of the two forms above, and the
  evidence each form names — a real `fn`, or the correction the anchor
  holds — must be there;
- the queue must name no document other than the two TUI contracts.

Claims that are honestly labelled **not** shipped are not queue entries.
`tui-read-v0.md` and `tui-chat-v0.md` both say that clicking a palette
row, and clicking inside the help or diff panels, is not gated and not
claimed: implementing it is a feature item, not a loop turn, and the
correct thing for the loop to do about those sentences is leave them.

## What holds this file

`crates/community/tests/claim_loop.rs` reads this file and fails on:
a target that does not name both contracts, a metric block that is not
the recorded command byte for byte, an entry whose quoted words have left
its anchor line, a checked entry that says neither which test bites nor
why it was corrected, a checked entry naming both a test and a correction,
a correction whose quoted words are not in the doc it anchors, a
correction whose claim is still in that doc, or a queue that grew a
document the loop was not pointed at.

A convention in a document is a claim about a future turn that nothing
checks. This one is checked.