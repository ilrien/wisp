# X post drafts

**NOT POSTED.** Nothing here has been sent: the account action is yours.
The ready-to-paste set is at the bottom; the older angles are kept below it.

Rules: tag `@subquadratic`, include `#BuiltWithSavant` and `#contest`,
link the public repo, be true. Post first, then fill the entry form
(https://subq.ai/contextmax). Deadline: Fri 2026-12-18, 11:59pm PT.

---

## FINAL — ready to post (thread, 4 posts, all under 280)

**1/4** (270 chars)

```
Coding agents forget on purpose.

Compaction rewrites old turns into a summary so the next one fits — a
lossy account of what actually happened, and you never see what it
dropped.

WISP makes context a setting you name per question. @subquadratic
#BuiltWithSavant #contest
```

**2/4** (279 chars)

```
--context whole sends the entire session in ONE request.

On a 240-frame, 3.6 MB journal:

would send 240 frame(s), 3.5 MB, in one request
1 request · no chunking · no retrieval · no summary

On Savant that fits. On a small model it refuses rather than quietly
becoming a summary.
```

**3/4** (~275 chars)

```
--baseline summary puts the ordinary harness beside it: same session,
same question.

compress -> answer from the compression -> answer from all of it

baseline kept 1.4% of the session (3.5 MB -> 49 KB)

The compressed answer cites what it can still see. The whole-session one
cites #412.
```

**4/4** (278 chars)

```
MIT. Local Rust harness: durable journal, approval gates, task board.
No sandbox claims, no telemetry.

github.com/ilrien/wisp

scripts/recall-demo.sh rebuilds the 3.6 MB session from the repo's own
history — offline, zero tokens — then ask it something that spans three
days.
```

### Single-post version (if you prefer one shot, 268 chars)

```
Every coding agent summarises your old turns and never says what it
dropped. WISP makes context a setting: --context whole sends the entire
3.6 MB session in ONE request, --baseline shows what compression costs.

github.com/ilrien/wisp @subquadratic #BuiltWithSavant #contest
```

### Variant T — lead with the team (agent-workflow lane)

Use this if you want the category to read as "agent workflow" first and
the context gate second. Three posts, all under 280.

**1/3**

```
Three coding agents worked a bug for two days. Every harness I know
relays them through summaries — agent A's notes become agent B's
context, lossy at each hop.

I gave the coordinator the whole team instead: every worker journal,
one request. @subquadratic #BuiltWithSavant #contest
```

**2/3**

```
wisp recall --children sends the coordinator's journal AND every worker's
in ONE request, each section headed by its session name because two
journals both have a #2.

No handoff prose. No per-agent summary. The finding that crossed workers
is still in the text.
```

**3/3**

```
The same command with --context summary is the ordinary relay, labelled
and measured: "kept 1.4% of the session". You pick. The harness never
picks silently.

MIT · local · github.com/ilrien/wisp
```

---

### Media (post 2 carries it)

- terminal still of the measured line:
  `would send 240 frame(s), 3.5 MB, in one request`
- optional: `--budget-kb 1` refusal, which is the whole argument in two lines
- only if a SubQ key is live: the real answer + receipt from
  `scripts/recall-demo.sh --live` (then add "and here is the answer" to 2/4)

### Entry form fields

- Project name: WISP
- Repo: https://github.com/ilrien/wisp
- X post: (your post URL)
- Short description (up to 500 chars): see `docs/contest/entry-readme.md`
  opening section — trim to the first paragraph plus the measured line.

---


Rules: tag `@subquadratic`, include `#BuiltWithSavant` and `#contest`,
link the public repo, be true. Post first, then fill the entry form.

## A — the measured line (main)

> Asked SubQ Savant to read an entire 3.6 MB coding session — every tool
> output, every retry, 240 journal frames — in ONE request and tell me which
> file was implicated in the most distinct failures.
>
> No chunking. No RAG. No summary.
>
> `wisp recall` refuses rather than degrade: over budget it says so and exits.
>
> 3.6 MB · 1 request
>
> repo: https://github.com/ilrien/wisp
> @subquadratic #BuiltWithSavant #contest

## A2 — context is a setting (the sharpest version of the angle)

> Every coding agent ships a context machine: compact, summarise, retrieve.
> It runs without telling you what it dropped — and every answer comes back
> in the same confident shape.
>
> Wisp makes it a setting you name per question:
>
> `--context whole` → the entire session, one request (3.5 MB, 240 frames)
> `--context summary` → compress first, receipt says "kept 1.4%"
> `--baseline summary` → both, side by side, same session
>
> Over budget, `whole` refuses instead of silently becoming `summary`. The
> fallback is the operator's call, never a quiet one.
>
> The tell: the recall answer cites `#412`. The compressed one cites what
> it can still see.
> repo: https://github.com/ilrien/wisp
> @subquadratic #BuiltWithSavant #contest

## B — the refusal angle (shorter, sharper)

> Every other long-session harness trades history for context window:
> summarize the old turns, retrieve the chunks, hope.
>
> WISP doesn't. `wisp recall` sends the whole journal in one request — 3.6 MB,
> 240 frames — and *refuses* when it doesn't fit instead of silently chunking.
>
> That refusal is why I trust the answer.
>
> 1 request · no retrieval · no summary
> repo: https://github.com/ilrien/wisp
> @subquadratic #BuiltWithSavant #contest

## C — the harness angle (thread-starter)

> Coding agents forget on purpose. Context compaction summaries your older
> turns so the next one fits — and the summary is a lossy model account of
> what actually happened.
>
> WISP keeps the journal append-only, so with Savant the whole session can go
> back in: 3.6 MB, one request, 240 frames, cited by sequence number.
>
> repo: https://github.com/ilrien/wisp
> @subquadratic #BuiltWithSavant #contest

## Reply to your own post (pin it)

> The honest details:
>
> · `scripts/recall-demo.sh` builds a 3.6 MB session by running WISP 120 times
>   over this repo's own git history — real journal frames, real sequence ids
> · offline measurement, zero tokens: `would send 240 frame(s), 3599 KB, in one request`
> · over budget → exit 3, no answer, no silent chunking
> · `cargo test -p cli --test recall` asserts exactly ONE provider request

## Media checklist

- Terminal capture of `scripts/recall-demo.sh` (the measured line) — 15s
- Terminal capture of `scripts/recall-demo.sh --live` (answer + receipt) — 30s
- Optional: the refusal line as a still image (`--budget-kb 1`)
