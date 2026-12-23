# The fullscreen surface's visibility — what an operator can and cannot see

## What the operator said

> "i am thinking the cli is the wrong shape the visibilty to see what
> is going on is weaker so i think we need to do the tui or review it
> but make it better"

The fullscreen surface is the answer to the first half: the plain
line loop is a pipe contract, and a line loop cannot draw a frame, a
status strip, or a list under the caret. The surface shipped
(`docs/design/tui-revival-v0.md`) and `wisp tui` opens
it. So the question this review answers is the second half: **is the
surface any better at showing what is going on?**

The method was a live run, not a reading of the code. The shipped
binary ran under `tmux` at 100x30 against a scripted mock provider
(`/tmp/evedemo/mock_provider.py`, an OpenAI-compatible SSE fixture that
answers with one text fragment, three tool plans — `fs/read`,
`bash/run`, `fs/write` — and a closing sentence). Every frame below is
what the terminal actually showed.

## What the run looked like

**The prompt is in, the provider has answered once, the tools are
about to run:**

```
you: look at the project and run the tests
wisp: Let me look at the project first.
                                  ← 17 empty rows
┌──────────────────────────────────────────────────────────────────┐
│Ask anything…  ·  / for commands  ·  Enter to send                │
└──────────────────────────────────────────────────────────────────┘
trust undecided · policy allow+destructive-ask · openai/mock-model
```

**A call was refused and the next one is asking for permission:**

```
sys: fs/read failed: executor refused (cause in the journaled settle frame)
fs/read failed
y allow for this session / n deny: allow bash/run {"command": "sleep 8 && printf 'ok\\n"}? [destruc
```

**The turn settled:**

```
sys: fs/read failed: executor refused (cause in the journaled settle frame)
wisp: ok

sys: [approval bash/run: AllowedByAsk — approver allowed]

fs/read failed
bash/run done
```

The journal for that same call, one click away, says:

```
call_settled  fs/read refused: -32011 outside-root: path escapes the plugin root
```

## The three defects

### V1 — The run's state is nowhere on screen

The status strip is the only live line in the frame, and it is
deliberately capped: `StatusSnapshot::line_fit` drops the phase word
and the loadout, because "putting any of them in the strip would be
the same wall of status text the operator reported"
(`crates/frontend/src/view.rs:942`). The result is that the strip
is byte-identical while the provider thinks, while a tool runs, and
while the surface sits idle:

```
trust undecided · policy allow+destructive-ask · openai/mock-model
```

It names *who* is running, never *what is running*. When the provider
is slow to produce its first token — the moment an operator most needs
to know that Wisp is working rather than hung — the frame does not
change at all. The state exists: the session publishes it
(`update_status("provider", "streaming")`), and `/status` prints it.
Only the screen throws it away.

### V2 — A call's row names the tool and not the work

The tool strip is one row per tool name and its status:

```
fs/read failed
bash/run done
```

`bash/run` ran `sleep 8 && printf 'ok'`. `fs/read` read `README.md`.
The row says neither. The arguments are visible exactly once, in the
approval prompt, and there they are raw JSON:

```
allow bash/run {"command": "sleep 8 && printf 'ok\\n"}? [destruc
```

— cut off mid-word at the terminal's edge, with the `\\n` escape
still in it. An operator reading that has to decode JSON to learn
what they are being asked to approve. And when the call is not
prompted (the policy allows it), the arguments are never shown at
all.

### V3 — A refusal throws its cause away

```
sys: fs/read failed: executor refused (cause in the journaled settle frame)
```

The cause is *in the frame* the message points at. The executor
produced it — `fs/read refused: -32011 outside-root: path escapes the
plugin root` — the loop wrote it into the settle frame, and the
session then told the operator to go and read the journal instead of
saying it. The message is a signpost, not an answer, and the answer
was already in hand.

## The decisions

| Defect | What changes | Why this shape |
|---|---|---|
| V1 | The frame grows an **activity row**: one row, above the composer, that names the phase (`streaming`, `running`, `settling`) and the subject of the current step. It exists only while a run is live. | The phase word was already the run's state and was already published; it was dropped at the last step. Putting it in its own row keeps the status strip capped (the strip stays identity) and gives the operator a line that changes while the run changes. |
| V2 | Every tool row carries its **subject** — the path, the command, the file — and the approval prompt asks about the call in the same words instead of raw JSON. | The subject is the fact an operator needs ("which file", "which command"). One derivation, used by the row, the prompt and the activity row, so the three cannot disagree. |
| V3 | A refusal carries the executor's own reason into the transcript, the tool row and the model's result. | The reason is already produced by the executor and already journaled; the surface was the only place it was lost. Saying it costs nothing and is the difference between a signpost and an answer. |

## What the surface shows now

The same run, after. The live row is the line above the composer; the
strip carries what each call acted on and why one failed.

```
you: look at the project and run the tests
wisp: Let me look at the project first.

sys: fs/read failed: fs/read refused: -32011 outside-root: path escapes the plugin root

fs/read  README.md  failed: fs/read refused: -32011 outside-root: path escapes t…
bash/run  sleep 8 && printf 'ok'  running
running  bash/run  sleep 8 && printf 'ok'
┌──────────────────────────────────────────────────────────────────┐
│Ask anything…  ·  / for commands  ·  Enter to send                │
└──────────────────────────────────────────────────────────────────┘
trust undecided · policy allow+destructive-ask · openai/mock-model
```

And while the provider is thinking — the moment the operator most
needs to know that Wisp is working rather than hung — the frame says
so:
```
you: look at the project and run the tests

streaming  mock-model
┌──────────────────────────────────────────────────────────────────┐
│Ask anything…  ·  / for commands  ·  Enter to send                │
└──────────────────────────────────────────────────────────────────┘
trust undecided · policy allow+destructive-ask · openai/mock-model
```

`docs/reviews/live-run.png` is that frame, rendered from the same
`draw_in` path the goldens use.

The approval question reads in words and keeps its risk marker:

```
y allow for this session / n deny: allow bash/run command=sleep 8 && printf 'ok\n'?
[destructive]
```

### What the live row does not carry

**A duration — no longer.** The frame's clock counts the frame's own
repaints; it is not a reading of elapsed time. So a duration was not in
the frame, and a duration read anywhere else would be a second reading of
the same fact, free to disagree with the frame. (The frame does
refresh on a clock now — the provider's read yields, the supervisor's
response wait yields, and the live row's marker moves while the model
thinks or a child works (`docs/design/provider-v0.md`, "the read
yields"; `docs/design/subprocess-supervision-v0.md`, "the wait
yields") — so what was missing is the elapsed time, not the ticking.)
The phase names the state, which is the part the operator cannot work
out for themselves.

The elapsed time is in the frame now, and the refusal's reason is the
reason it went in that way: the **driver** owns the clock and pushes
the reading into the frame when it draws, so the frame carries one
reading of the elapsed time and the row reads that reading rather than
reaching for a second one
(`docs/design/tui-revival-v0.md`, "the run's live state"). The reading
moves once a second — the frame is repainted many times a second while
a run is live, and a number that changed that often would be a flicker
rather than a reading — and it is whole seconds, so the number on the
screen is the same number every time that second is shown.

The phase says what is happening; the reading says how long it has
been happening, which is the other half of "is it stuck?".

### What the plain surface does not gain

The line loop prints nothing while a turn runs, and it still does
not. `docs/design/plain-cli-v0.md` is a contract: a pipe receives one
settled result and no escape sequence, ever. Its weakness is real,
and it is the *reason* the fullscreen surface is the default on a
terminal. Trading that contract for a progress line on a pipe would
be the wrong trade, so it is not made here.

## What this review does not change

- **The line loop's bytes.** `docs/design/plain-cli-v0.md` is a
  contract: a pipe receives one settled result and no escape
  sequence, ever. The plain surface's weakness — a turn that shows
  nothing while it runs — is real, and it is the *reason* the
  fullscreen surface is the default on a terminal. Changing the piped
  bytes to add progress would trade a contract for a convenience, so
  it is not done here.
- **The status strip's cap.** The strip stays identity: trust,
  policy, and the live pair. The run's state moves to its own row
  instead of crowding a line that was deliberately kept short.
- **The approval flow.** `y` still grants for the session, `n` still
  refuses once, `Esc` still backs out. Only the wording of the
  question changes.
- **What a subprocess plugin may do.** Ambient user authority is
  unchanged, and the first paint keeps saying so.

## How the frames were made

```sh
sh /tmp/evedemo/capture.sh /tmp/evedemo/after
```

The mock provider is a fixture, not a claim about a real provider: it
answers with a text fragment, three tool plans and a closing sentence,
and the tool plans are what make the tool strip, the approval prompt
and the refusal reason visible at all.

The rendered frame in `docs/reviews/live-run.png` comes from the
review pipeline the other screenshots use, so it is the real surface
and not a hand-staged mock:

```sh
cargo test -p wisp-tui --offline --test screenshot_review -- --ignored --nocapture
python3 scripts/screenshot_review.py
```
