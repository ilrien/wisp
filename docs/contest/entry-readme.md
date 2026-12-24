# Entry README — WISP × The Contextmaxxing Competition

Paste-ready README for the public entry repo. Every number below was
measured on this checkout; nothing here is a projection.

## WISP: the harness that stops forgetting

WISP is a coding harness — a durable journal, a tool loop, an approval
gate, a task board. It has one feature the whole entry rests on:

```
/recall which file is implicated in the most distinct failures, and what
single change prevents the most of them?
```

Inside a session it is `/recall <question>` — the call happens from the
harness, on the provider the session is already on, not from a shell
script wrapping it. The same question is available at a shell as
`wisp recall --session-root <dir> "<question>"` for a finished journal.

That command sends **the entire session** — every operator message,
every assistant reply, every tool output, in journal order, each
prefixed with the sequence number `/find` and `wisp replay` print — to
SubQ Savant in **one request**, and answers one cross-cutting question
about all of it.

Measured on this machine, offline:

```
$ scripts/recall-demo.sh
would send 240 frame(s), 3599 KB, in one request to subq/subq-savant-latest
recall · 1 request · 240 frame(s) #2-#598 · 3599 KB · no chunking, no retrieval, no summary
```

3.6 MB of session, one request, no retrieval, no summary, no chunking.

## The angle: context is a setting, not a secret

Every coding harness ships a context machine — compact, summarise, embed,
retrieve, re-rank. None of it is a feature anyone asked for. It exists
because windows were small, and it runs **without telling you what it
did**: the summary is a model's account of the turns it replaced, the
retrieval never reports what it did not surface, and every answer comes
back in the same confident shape either way.

Wisp's position is not "throw it away". It is that the policy should be
**yours, and named** — the same way approvals are. So the harness grows a
second reading and makes the choice explicit, per question:

```sh
wisp recall --context whole   "which file is implicated in the most failures?"   # default
wisp recall --context summary "which file is implicated in the most failures?"   # the ordinary way
wisp recall --baseline summary "…"     # both, side by side, on the same session
```

- `whole` sends the entire journal in one request (3.5 MB on the demo
  session) and cites the frames it read.
- `summary` compresses first, then answers from the compression — the
  ordinary practice, kept first-class rather than forbidden, with a
  receipt that says how much of the session survived (`kept 1.4%`).
- `baseline` runs both, prints both answers, and never lets the
  difference hide behind a single confident paragraph.

Neither mode is the "right" one everywhere: `summary` is cheap and fine
for "what are we doing"; `whole` is what a three-day debugging question
needs. What is not acceptable is the harness deciding that for you and
not saying so. Over budget, `whole` **refuses** rather than quietly
becoming `summary`:

```sh
$ wisp recall --budget-kb 1 "what changed?"
wisp recall: refused: the whole transcript is 79 KB and the budget is 1 KB —
recall reads everything or sends nothing
```

That is the whole argument in one line: **the fallback is the operator's
call, never a silent one.** With Savant the default is expensive-but-exact
and the cheap mode is opt-in; on a small model the same command tells you
the exact mode does not fit instead of pretending it did.

### Show the loss, don't assert it

`--baseline summary` runs the ordinary harness next to this one on the
same session and the same question: compress first (request 1), answer
from the compression (request 2), answer from the whole journal
(request 3). It prints both answers and how much of the session the
baseline kept.

```
baseline kept 1.4% of the session (3.5 MB → 49 KB, request 2 of 3)
comparison · 3 requests · baseline answered from 1.4% of the session ·
recall answered from all of it
```

The baseline is not a straw man — it is the ordinary practice, written
in the harness that also refuses it. Run the pair and read the two
answers: the compressed one is confident and thin, the recall one cites
`#412`.

Judged against Subquadratic's first criterion — *"if your project would
work just as well on a small context model, it won't win"* — the burden
is to show a question that a retrieval harness cannot answer. The
cross-cutting one is easy to state and hard to fake: *which single file
is implicated in the most distinct failures across three days, and what
one change prevents the most of them?* Answering it needs the retries,
the flipped tests, the reverts and the operator's asides **together**.
Chunked, it is a pile of locally reasonable guesses.

## Why this is not a small-context idea wearing a big-context hat

Every other reading of a long session trades history for room:

| reading | what it gives up |
|---|---|
| compaction (WISP has it, and it is on by default) | the older turns become a summary the model wrote; the frames are gone |
| `/find` | returns matched lines, not an answer; the model never sees them |
| RAG over a session | answers from the chunks that scored well, with no way to know what did not |

`wisp recall` trades nothing. That is also its constraint, and the
constraint is in the product, not in the prose: the transcript is
measured **before** anything is sent, and over-budget it is refused.

```
$ wisp recall --session-root .wisp-chat --budget-kb 1 "what changed?"
wisp recall: refused: the whole transcript is 79 KB and the budget is 1 KB —
recall reads everything or sends nothing (raise --budget-kb, or use /compact
and ask the summary instead)
```

A harness that silently degraded to chunking here would answer with
exactly the same confidence while having read a fraction of the
session, and the operator could not tell which they got. So the refusal
is the feature: on Savant the budget is not the binding constraint, and
on a small model the command tells you so instead of pretending.


## Why their two instructions do not actually conflict

The brief says *harnesses, multi-agent systems and long-horizon
workflows*, then says *if it would work on a small context model it
won't win*. Read as a copy writer's collision that sounds contradictory;
read as a rubric it is two different questions:

- the **lane** names the kind of thing you submit (tool, app, harness,
  workflow);
- the **gate** is criterion 1, and it is the only one that decides
  whether the entry competes at all — ties are even broken on it.

There is a real tension underneath, though, and it is worth naming:
multi-agent and long-horizon designs are *usually* built out of
compaction and handoff, because windows were small. The canonical
shape is summarise-and-relay, and every relay is a loss. So "multi-agent"
and "Savant must be critical" pull opposite ways for most builders — the
more agents, the more summaries.

The only place they meet is the aggregate read: a coordinator that holds
every worker's journal at once, and therefore has nothing to relay.

```sh
wisp recall --session-root .wisp-chat --children \
  "which worker hit the flake, and what did it see?"
```

That is one request over the coordinator's journal **and** every worker
journal the board started beside it, each section headed by its session
name because two journals both have a `#2`. The workers invent the
volume; Savant removes the reason to compress it.

So: submit in the agent-workflow lane, score on the one-request gate,
and let the team read be the second beat rather than the hook.

## What Savant does in this project

- `/recall` (and `wisp recall` at a shell) — the whole-session question. One request, the entire
  journal, in sequence order. This is the long-context work: nothing
  else in the command touches the transcript.
- The rest of WISP is ordinary harness engineering and runs on any
  provider (Savant is one of the providers in the matrix): a durable
  append-only journal with a writer lock, an approval gate with
  `allow-explicit` / `ask` / `deny` policy, a tool loop, a task board
  with review gates, and a web companion.

The honest claim is narrow and sharp: **Savant is what makes "read the
whole session, then answer" a thing you can do in a bug report thread
instead of a summarise-and-hope.** 3.6 MB is not a demo number chosen
to fit; it is what a real long session looks like after a day on a
repository.

## Try it

```sh
cargo fetch --locked                        # download pinned crates from crates.io once
cargo build --locked --offline -p cli       # Rust 1.95+
./target/debug/wisp login subq                    # store a SubQ key (0600, local)
scripts/recall-demo.sh                           # measures a 3.6 MB session, calls nothing
scripts/recall-demo.sh --live                    # same session, one Savant request
```

`scripts/recall-demo.sh` builds its session the honest way — by running
the product 120 times over this repository's own git history — so the
journal it recalls is an ordinary Wisp journal with ordinary sequence
numbers, not a fixture shaped for the camera. It costs zero tokens and
needs no network until `--live`.

## Tests that hold the claim down

```sh
cargo test --locked --offline -p cli --test recall
```

- `the_whole_journal_goes_in_one_request` — a mock provider counts the
  requests and reads the body: **exactly one**, containing every seeded
  prompt, with the answer printed and the `1 request · no chunking`
  receipt on stderr.
- `a_transcript_over_budget_is_refused_not_trimmed` — over budget exits
  3, prints no answer, and says why.
- `a_dry_run_measures_without_calling_anything` — measurement is free.

The refusal is tested because it is the claim. A test suite that only
checked "an answer came back" would pass for a harness that cheats.

## Limits, stated plainly

- Savant is reached through WISP's provider matrix; the entry does not
  fork the model, and `wisp recall` works against any provider — the
  budget is the only thing that changes.
- The 3.6 MB demo session is synthetic in content (this repository's git
  log, replayed through the product) but real in mechanism: real journal
  frames, real sequence numbers, real request construction.
- No sandbox claim. Tools run with the operator's own authority, as the
  project's safety document says.
