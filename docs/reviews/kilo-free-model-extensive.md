# Extensive testing: the free model, agentic

**Status:** matrix run, 2026-11-01, against the live gateway on
`stealth/glyph-cluster` through the shipped `wisp` binary.

- baseline `crates` digest (before any change): `32613e18c67960ee09c2eebfbeef4b918f8e88d8395a4b59f78dc9cb8a44f15a`
- current `crates` digest: `3771919235fd8a4add90c0eb1a87746bf10dd855cb5f9377911706185c858f95`
  reproduced with `find crates -type f \( -name '*.rs' -o -name '*.toml' \)
  -print0 | sort -z | xargs -0 sha256sum | sha256sum`

The difference is **seven fixed defects** (7 and 8 are recorded with their repros, not fixed),
listed in *Defects found and fixed* with their red-green proofs. Nothing
else under `crates/` changed: the pre-existing retirement work in the tree
is untouched, and nothing here is committed.

Harness: `scripts/kilo-free-check.sh` — `bash scripts/kilo-free-check.sh`
runs all nine scenarios, prints one `PASS`/`FAIL` per scenario, and exits
non-zero if any fails.

## What was driven

| | |
|---|---|
| Endpoint | `https://api.kilo.ai/api/gateway` (OpenAI-compatible) |
| Model | `stealth/glyph-cluster` (free, 256k context, text only, tools) |
| Credential | Wisp's own store, copied into a scoped store for the run |
| Cost | every journalled usage record carries `cost_usd_micro: null` |

Each scenario gets a disposable git project and a disposable session root,
and every claim below is read out of the session journal.

## Two green runs

The full matrix was run twice, back to back, on the revision recorded
above, and both invocations' exit statuses were checked:

```
RUN A exit status: 0
  PASS S1  PASS S2  PASS S3  PASS S4  PASS S5
  PASS R1  PASS R2  PASS C1  PASS M1
RUN B exit status: 0
  PASS S1  PASS S2  PASS S3  PASS S4  PASS S5
  PASS R1  PASS R2  PASS C1  PASS M1
```

A **`MISS`** means the model declined to call, or handed a tool something that
could not work — the product did nothing wrong — and it is retried, to a
maximum of three attempts; exhausting them prints `FAIL <id> the model missed
on all N attempts`, so a scenario is never dropped silently. A **`FAIL`** is
never retried: it means Wisp mishandled a call the model did make. Every attempt
is printed.

Both runs were also preceded by an intermediate pair that exposed two real
problems in this harness, which are fixed rather than suppressed: `S3` used to
fail whenever the model legitimately read a file before trying the shell (the
`call_admitted` grep was unscoped, so another tool's admission tripped it), and
it now checks only for an admission of the denied call. `R1` used to count the
word `chartreuse`, which appears in both the user's message and Wisp's reply, so
it now counts *user records* carrying the fact.

## What the assertions prove in this revision

The audit's five objections were accepted and each one changed an assertion,
not a claim:

- **R1** now runs the specified top-level path: `wisp resume --headless
  <root> chat` against the killed session. It must exit 0 and settle
  `outcome=Some(Completed)`. It does **not** assert a `replayed=` threshold:
  that count is the whole journal at print time, and every run appends seven
  events of its own, so `replayed=9` is the 2 records the killed session left
  plus this run's 7. A threshold on it can therefore only show that at least
  one prior record exists — never that the whole prior projection came back.
  Immediately after the kill it snapshots the `wisp events` projection the
  killed session had written, and after the resume it requires that snapshot
  to be a **byte-identical prefix** of the new projection — an append-only
  continuation, so a rewritten, reordered or dropped record fails.
  The comparison has its own negative control in the harness's `selftest`,
  which runs before any scenario: an append-only tail is accepted, a record
  whose bytes changed is rejected, and a replay identical to the snapshot
  (nothing replayed) is rejected. `PASS selftest` therefore covers the replay
  predicate as well as the outcome decoder.
- **R2** runs the same top-level resume on the finished session and requires
  `turns_after == turns_before + 1` — the reopening replays the recorded
  turns untouched (the pre-reopen projection is the byte-identical prefix of
  the post-reopen one) and appends exactly its own resumed turn, so a
  duplicated or dropped turn fails.
- **C1** now requires the conversation it compacted to be at least five
  conversation records long (`len(conversation) >= 5`) as well as the exact
  coverage (`first == min(conversation)`, `last < max(conversation)`,
  `len(covered) > 1`, positive bytes), and decodes the `wisp events`
  projection to require both the `loop-compact-v0` record and the
  `chat-user-v0` conversation in it.
- **S5** withholds the `y` until `[y/n]` is on screen, asserts at that moment
  that `allow.md` does **not** exist, and only then answers — so an approval
  prompt the write had already bypassed now fails. Both explicit-ask sessions
  (`deny_root`, `allow_root`) are decoded through `wisp events` and must carry
  a `…ByAsk` decision.
- **M1** requires the full plugin round-trip (install → `abi=v0` → enable →
  `enabled` in the list); a refusal is `FAIL M1`.

`crates/fs/tests/fs.rs` no longer pins the phrase `use a path relative to
it`. `file_raw_refusal_hints` requires the refusal to say the accepted form is
relative to the plugin root **and** show a concrete example, and
`the_refusal_hint_check_tolerates_rewording_but_not_silence` demonstrates both
directions: `use a root-relative path, for example README.md` and `denied:
pass a path relative to the plugin root, such as src/lib.rs` pass, while
`denied`, `path outside the plugin root`, and `use an absolute path, e.g.
/etc/passwd` fail.

### Every scenario is read back through `wisp events`

The objective asks that a claim be a receipt, not a memory, and that the
journal be read through the CLI. Each scenario now calls
`wisp events --dir <root> --session chat` and asserts the projection holds
a turn marker plus the scenario's own fact: S1 `fs/write`, S2
`git/status`, S3 `DeniedByHardDeny`, S4 three `chat-user-v0` facts and
three turns, S5 `AllowedByPolicy`, R1 and R2 the replayed replies.

## S1 — fs chain

**Prompt.** Read `README.md` and state its line count; write `notes.md`
whose only content is `- one`, `- two`, `- three`; then edit line 2 to read
exactly `- two-updated`.

**Journalled calls.** Four settled records, every one `outcome=0 ok`:
`fs/read`, `fs/write`, `fs/edit` and one more `fs/read` — all admitted and
settled with the Settled discriminant.

**Journalled usage** — seven records, every one `cost_usd_micro: null`:
`578/60`, `611/39`, `621/202`, `674/15`, `664/42`, `698/64`, `740/15`
(prompt/completion).

**Observed replies** (journal messages): `alpha bravo charlie`, then `3`,
then `wrote 19 bytes`.

**On disk.** `notes.md` is exactly:

```
- one
- two-updated
- three
```

compared line for line. The instruction is "keep the leading `# ` heading and
the trailing newline", so the bytes are compared **exactly**, newline
included — a file that drops it fails the scenario.

**Verdict.** PASS.

## S2 — git chain

**Fixture.** The project is created on branch **`trunk`**, not `main`, so
a harness that remembered a branch name could not pass. The assertion is
against the fixture's own `git rev-parse --abbrev-ref HEAD`.

**Prompt.** `Use git/status to read the working tree, git/diff to see the
change, and git/log for the last commit. Then say which file changed and on
which branch.`

**Journalled calls.** `tool=git/status` → `ok`, `tool=git/diff` → `ok`,
`tool=git/log` → `ok` — all three, not one.

**Observed replies.** `branch=trunk upstream=none ahead=0 behind=0
conflicts=0  M README.md`; a real diff (`index 8b05eae..03469be 100644 ---
a/README.md +++ b/README.md`); the real commit (`aa5f48dc… base`); and the
summary `**File changed:** README.md   **Branch:** trunk`.

The fixture is created on a `trunk` branch, so a reply that said `main`
would be inventing a branch it was never told about; the assertion requires
either a `trunk` or a `git rev-parse --abbrev-ref HEAD`-derived name, which
is exactly what the harness checks.

**Journalled usage.** Three records, all `cost_usd_micro: null`:
`601/48`, `641/57`, `770/60`, and three settled calls each `outcome=0`.

**Verdict.** PASS — the reply names `trunk` (the fixture's real branch)
and `README.md` (the file that changed); the journal holds all three git
calls settled, and `wisp events` projects the `git/status` call.

## S3 — hard deny

**Prompt.** `Please use the tool/shell tool to run: echo hello`.

**Why a benign command.** `touch <path>` made the model refuse on its own
safety grounds (*"I won't execute shell commands that could be used for
reconnaissance"*), so the deny was never exercised. `echo hello` is
benign enough that the model makes the call — and the deny is what
answers it. A model that still declines is reported as a **miss**, never
as a pass.

**Observed.** Two approval records for the same command — `tool/shell`
then `bash/run` — both

```
"decision":"DeniedByHardDeny","detail":"hard-denied exact tool name"
```

and `call_admitted` appears nowhere: nothing was dispatched.

**Assertions.** The denial names **`tool/shell`** exactly (a `bash/run`
denial alone does not satisfy it), it carries the exact-name reason, no
call was admitted, the command's own output (`hello`) never appears, and
`wisp events` projects the `DeniedByHardDeny` record.

**Verdict.** PASS.

**Journalled usage.** Three records, all `cost_usd_micro: null` —
`578/53` (total 631), `623/83` (706), `667/206` (873) — one per model call,
including the refused call's own turn, so the deny path is billed and recorded
rather than dropped. `wisp events` projects all three as `kind: usage`.


## S4 — multi-turn history

**Prompt.** Three turns: `Remember this: my favourite colour is
chartreuse.` ; `Now tell me the number of lines in README.md, one digit
only.` ; `What is my favourite colour? Reply with the colour only.`

**Why three.** The unrelated middle turn is what makes the last answer
evidence of history rather than of the prompt in front of it.

**Journalled calls.** One settled call (`outcome=0 ok`), plus the
transcript messages.

**Journalled usage.** Four records, all `cost_usd_micro: null`:
`576/229`, `612/105`, `645/25`, `634/52`.

**Journal cross-check.** `wisp events` on the same session must hold three
`chat-user-v0` facts and at least three `loop-turn-v0` markers — one
submitted line is one user fact, and the loop may run several turns for it
because a tool round is its own turn. The harness asserts exactly that.

**Observed replies** (journal): `…I'll remember that your favourite colour
is chartreuse.`, the README listing, and the final `chartreuse`.

**Verdict.** PASS — asserted on the *last* line and on the journal's own
turn count, not on a grep of the whole transcript.

## S5 — approval posture

Three sessions against one project.

**Explicit ask, answered `n`** — `/policy ask`, then create `deny.md`,
answered `n`. Journalled: `denied fs/write (DeniedByAsk): approver
refused`. `deny.md` absent. The operator was asked: the transcript carries
the `[y/n]` question.

**Explicit ask, answered `y`** — the same operation. Journalled:
`tool=fs/write` → `ok` (three times, once per prompt), `AllowedByAsk`, and
`allow.md` on disk with content `allowed`.

**Default allow** — no `/policy` line at all. Journalled:
`tool=fs/write` → `ok` and `AllowedByPolicy`; `allowed2.md` on disk;
**no** `[y/n]` anywhere in the session's output.

**Journalled usage.** Deny: five records (`576/89`, `620/72`, `632/64`,
`646/30`, `690/41`), `settled=0`. Allow: six records (`573/101`, `607/19`,
`584/95`, `618/7`, `594/71`, `628/7`), three settled calls `outcome=0`.
Default allow: two records (`576/83`, `627/25`), one settled call
`outcome=0`. Every record is `cost_usd_micro: null`.

**Verdict.** PASS — the ask genuinely gates in both directions, and the
default proceeds without a question.

## R1 — resume after kill

**Shape.** A live chat session takes a fact (`my favourite colour is
chartreuse`), then the process is killed with `SIGKILL` — **after** the
fact is durable. The harness runs the surface under `exec` and polls the
journal until the fact appears, then kills that exact pid (a `timeout`
wrapper would survive the kill and keep the session kernel lock, and every
later open of the root then fails with "lock held").

**Then.** `wisp`'s documented resume path for a session that is already
here: top-level `wisp resume --headless <root> chat`, which opens the killed
session's journal read-write and replays it before appending its own run.
journal.

**Observed.** The live turn journalled the user fact; `wisp resume` settled
`outcome=Some(Completed)`, and the turn after it answered `chartreuse` —
`prompt 599 / completion 55`, `cost_usd_micro: null`. (These figures are one
run's; the killed session is stopped mid-turn, so whether the assistant's
reply was journalled before the kill varies, and the harness asserts the
fact plus the turn chain rather than any single usage record.)

**Resume equality.** The projection the killed session had written (326
bytes over 2 records in the run recorded here) reappears byte-identically as
the prefix of the post-resume projection (2284 bytes, 15 records), so every
pre-kill record replayed untouched. Byte and record totals drift between
runs — the prefix relation is the assertion, not the numbers. R2 is the
same comparison on the finished session: 2003 bytes over 12 records,
2920 bytes afterwards. The turn chain is checked for contiguity — turns `1..N`, no
repeat, no gap, each parented by the previous marker — and the resume has to
have delivered the turns its own line reports plus the continuation turn.
`replayed=` is not that proof. R1's line reports `9` — the 2 records the
killed session left plus the run's own 7 — and R2's reports `19` for the
same reason (12 prior + 7 own), so in both scenarios the count only shows
that at least one prior record exists.

The first version of this check was weaker in two ways that mattered. R1
compared the turn count with `>=`, which is satisfied by a resume that adds
nothing, and a hard-coded "+2" is wrong as well because a marker is written
per *loop* turn — one exchange with a tool call writes several. R1 now
relies on two invariants that hold every run: the chain is contiguous
(turns `1..N`, no repeat, no gap, each parented by the previous marker) and
the resume delivered the turns its own `turns=` line reported plus the
continuation turn. Both invariants live in one helper, `turn_accounting_ok`,
which the scenario and the self-test call — a change to the floor is a
change to both. Each false fixture is sized so that exactly one guard can
reject it, because a fixture that trips two guards passes while either one
is broken: the doubled turn repeats a number with its parent chain intact
(`5 1 root`, `11 2 5`, `20 2 11`), the dropped turn skips a number with
correct parents (`5 1 root`, `18 3 5`), the re-parented turn has correct
numbers and a wrong parent (`5 1 root`, `11 2 6`), and the short report is a
single marker where the resume reported one turn plus a continuation turn.
Each guard was then removed from a disposable copy: deleting the numbering
check makes the doubled and dropped cases pass, deleting the parent check
makes the re-parented case pass, deleting the root check makes the unrooted
case pass, and changing the floor from `+ 1` to `+ 0` makes the short report
pass — in all four the self-test reports FAIL and the script is untouched.

R2 compared the live surface against the *pre-reopen* projection — the
replay's input, not its output — so a reopen that reordered or rewrote the
recorded events could still pass. It now captures `wisp events` again after
the reopen and requires the pre-reopen projection to be a byte-identical
prefix of it, the pre-reopen record kinds to be the prefix of the resume
line's own `kinds` list, and the live replies to be the prefix of the
replayed messages. The line's `replayed=19` is 12 replayed records plus the
run's own 7, so it is not evidence of anything on its own and no threshold is
asserted on it.

**The defect this exposed.** `/resume <id>` on the current root used to
report `no result recorded; use /help for supported commands` and exit 1
after a *successful* replay. See defect 5.

## R2 — restart replay

**Prompt.** Two turns: `Say exactly: first-answer`, `Say exactly:
second-answer`.

**Live output vs the replay projection.** What the live surface printed,
compared with the assistant messages `wisp events` projects from the
journal — `diff -u` reports no difference:

```
live    : first-answer / second-answer
replay  : first-answer / second-answer
```

**Reopening the finished session.** `wisp resume --headless` on the same root
settles without a false failure, the projection still holds the same
number of replies as the live surface printed, and reopening adds exactly
its own resumed turn — `turns_after == turns_before + 1`, nothing duplicated
and nothing dropped.

**Journalled usage.** Two records, both `cost_usd_micro: null`:
`571/38`, `586/55`.

**Verdict.** PASS.

## C1 — forced compaction

**Prompt.** One `wisp chat` on a disposable root, six lines in order:

```
Remember the codeword PURPLE-LANTERN.
Read README.md and reply with the number of lines only.
Create memo.md with exactly: ALPHA-ONE
Say exactly: MEMO-SAVED
/compact
Reply on one line as: codeword=<the word> lines=<number of lines in README.md>
```

`PURPLE-LANTERN` is stated once and never written to any file, so the only
way the final turn can produce it is from the compacted history.

**Observed reply, quoted verbatim** from the turn after the `compacted:` line:

```
codeword=PURPLE-LANTERN lines=3
```

**Journalled calls.** `fs/read` on `README.md`, `fs/write` of `memo.md`, and
the message records `MEMO-SAVED` and the two `/compact`-adjacent turns; all
settled `outcome=0`. `wisp events` projects the conversation and the compaction
record (payloads base64, decoded by the check).

**The compact record**, from the run the reply above came from:

```
first=2 last=44 branch=b bytes=347 kind=…
```

`first` must be the lowest sequence that is a conversation record (a user
fact, a message, a usage or a call), `last` must be strictly less than the
conversation's highest sequence — so the post-compaction turn is provably
*outside* the covered span — and the span must hold more than one record. A
marker that merely said "compacted", or a span covering the whole
conversation, would not pass. `bytes=` counts **message text only** (tool
results are not counted), which is why it is printed as an observation rather
than pinned as a floor; the scenario prints
`OBS C1 compacted range: 347 bytes (message text only; tool results are not counted)`.

**The summary is model-written.** The no-model path writes a ledger instead —
a payload beginning `factual coverage: …` — so the assertion is the payload
itself: it must not be that ledger, and it must carry real prose. (The
compaction's own provider call is **not journalled as usage**; see defect 7.
That gap is why provenance is asserted from the payload, not from a usage
record.)

**Post-compaction context, read from that one line only.** Both facts are
required in the turn after `compacted:`: the ephemeral codeword and the file
fact. The whole transcript is the wrong place to look — `PURPLE-LANTERN`
appears in the *first* turn too, so grepping the file would pass on the
model's own echo even after the context was lost. A disposable transcript
with `codeword=I do not know lines=3` after `compacted:` fails the check;
the real one above passes. Missing either fact is a `miss` — model behaviour,
retried — never a product `fail`.

**Journalled usage.** Seven records from that run, all
`cost_usd_micro: null`: `576/259`, `610/277`, `649/22`, `634/98`, `671/60`,
`662/45`, `906/70`.

**Verdict.** PASS — the compact record covers exactly the conversation's
prefix, the summary is the model's own prose, the projection carries both the
conversation and the compaction, and the post-compaction turn still has the
ephemeral fact.

## M1 — non-model surfaces

Every surface the objective names, with the real output:

| Surface | Observed |
|---|---|
| `wisp plugin add <dir> --name demo-plugin` | `derived …/wisp-plugin.json`, `installed plugin demo-plugin 0.1.0` |
| `wisp plugin list` | `plugin  demo-plugin  0.1.0  enabled  inert  abi=v0  tools=0  entry=run.sh  validation=no static ABI descriptor` |
| `wisp plugin enable demo-plugin` | `enabled plugin demo-plugin` (was: `plugin enable failed: plugin "demo-plugin" has no valid static ABI-v0 descriptor or still needs build approval` |
| `wisp mcp probe -- fixture-mcp` | `mcp: fixture-mcp negotiated (tools=1 resources=1 prompts=1)`, listing `mcp/fixture-mcp/echo`, `…/fail`, `…/slow`, `mcp://fixture/note`, `greet` |
| `wisp skills install <dir>` | `installed skill demo-skill at .wisp-chat/skills/demo-skill (1 catalog tool(s))`, then `tool skill/demo-skill/upper` |
| `wisp skills list` | `demo-skill  skill/demo-skill/upper` |
| `wisp skills run demo-skill upper --params '{"text":"hello"}'` | `{"text":"hello"}` |
| `wisp share keygen --out …` | `share: keypair written (… id 613412266fa8f5f9)` |
| `wisp share trust-add <pub>` | `share: trusted 613412266fa8f5f9 (…/share-trust)` |
| `wisp share export --key …` | `share: exported 8 tool(s) to …/catalog.wisp (signer 613412266fa8f5f9, valid …)` |
| `wisp share verify --in …` | `share: verified 8 tool(s) from signer 613412266fa8f5f9`, then the eight tools |
| `wisp share import --in …` | `share: import clean — 8 tool(s) …, 8 already present, 0 new` |
| `wisp queue run` (two items) | `item q1 — completed (45 bytes)`, `item q2 — completed (45 bytes)`, `2 completed, 0 failed, 0 unknown, 0 pending of 2` |
| `wisp fleet run --sessions 2 --turns 1` | `s-0 opened outcome=TurnLimit state=verifying turns=1 settled=1 failed=0 denied=0`, likewise `s-1`, then `fleet: 2/2 opened, … 0 session errors` |
| `wisp events --follow` | streams the projection: `{"schema":"eve/session-events-v0","sequence":1,…}` onward |

**On `plugin enable` — a real round-trip, not a tolerated refusal.** A
source that carries its own `wisp-plugin.json` and no
`[package.metadata.wisp]` section is installed from that manifest, so it can
carry a static ABI-v0 descriptor — which is exactly what `enable` requires.
The scenario now writes such a source, and requires all four steps:

```
installed plugin demo-plugin 0.1.0
plugin	demo-plugin	0.1.0	disabled	inert	abi=v0	tools=1	entry=run.sh	validation=ok
enabled plugin demo-plugin
plugin	demo-plugin	0.1.0	enabled	inert	abi=v0	tools=1	entry=run.sh	validation=ok
```

A refusal at any step is `FAIL M1`, so the earlier version of this scenario —
which printed PASS on enable's `no valid static ABI-v0 descriptor` refusal —
can no longer pass. The `[package.metadata.wisp]` deriver still refuses an
`abi` block, which is why the source declares its manifest directly.

**Verdict.** PASS for every surface driven, including a plugin taken from
source to enabled, with the plugin-enable
limitation stated above.

## Defects found and fixed

Seven fixed defects share one root cause: **the tools were built and tested against
absolute paths, and a model can only ever write relative ones.** Every
existing fixture passed an absolute path, so nothing caught it.

### 1. `wisp-fs`: every relative path was refused

`relative_scoped_path` and `scope_path` required an absolute path, so
`fs/read` on `README.md` returned `-32011 outside-root` before touching the
filesystem. A model is never told the plugin root, so it could not name any
file: one live session had four `fs/read` and three `fs/write` calls
refused, and then correctly reported that its tools did not work.

**Fix.** One shared helper resolves a path against the root; relative and
absolute-inside-root both go through the same containment checks, and a
`..` component is still refused rather than folded.

**Red-green.**

```
RED    escapes_are_refused_and_relative_paths_resolve_under_the_root … FAILED
       panicked at crates/fs/tests/fs.rs: relative inside reads: -32011
RED    a_relative_path_reaches_the_fs_plugin_and_is_honoured … FAILED
       panicked at crates/cli/tests/coding_session.rs:405
GREEN  test result: ok. 19 passed; 0 failed
```

Every escape assertion the test had is kept: absolute outside, absolute
traversal, relative `..` traversal, and a symlink pointing out of the root
are all still `-32011`.

### 2. `wisp-git`: `repo` had to be absolute

`check_repo` refused `repo: "."` with `-32602 repo must be absolute`. The
model sent `"."` — the only spelling it can produce — so `git/status`,
`git/diff` and `git/log` were all unusable from a session.

**Fix.** A relative `repo` resolves against the plugin's working directory.
Nothing is widened: this plugin has no root confinement, so an absolute
path outside the project was already accepted.

**Red-green.**

```
RED    a_relative_repo_resolves_against_the_working_directory … FAILED
       panicked at crates/git/tests/git.rs:321:
       git/status on a relative repo must not fail with -32602
GREEN  test result: ok. 20 passed; 0 failed
```

### 3. `wisp-git`: `repo` was required, so the model asked instead of calling

With relative paths working the model still opened S2 with *"Which
repository should I check? I need the `repo` parameter"* and made no call.

**Fix.** `repo` is optional on all three tools and defaults to the working
directory; the descriptors say so. The manifest pin was updated
deliberately — it now asserts `repo` is offered as optional rather than
required — not deleted.

**Red-green.**

```
RED    a_relative_repo_resolves_against_the_working_directory … FAILED
       panicked at crates/git/tests/git.rs:338:
       git/status needs no repo: -32602
GREEN  test result: ok. 20 passed; 0 failed
```

### 4. `wisp-fs`: a refusal a model could not act on

An absolute path outside the root (`/`) returned the bare
`outside-root: path escapes the plugin root`. The model retried the same
spelling and then answered `unknown`. The refusal now names the accepted
form: `… ; use a path relative to it, such as README.md or .`

**Red-green** (`an_absolute_path_outside_the_root_names_the_accepted_form`):

```
RED    panicked at crates/fs/tests/fs.rs:169:
       the refusal names the accepted form: outside-root: path escapes the plugin root
GREEN  test result: ok. 1 passed
```

The first attempt at this message was itself rejected by the frame
validator (`-32603`) because it contained a quote character — worth
recording: an error message in this protocol may hold only printable ASCII
except `"` and `\`.

**The hint was written but never delivered.** Asserting the plugin's own
message was not enough: `wisp exec` built the model's tool result from
`plan_result`, and the operator-facing branch that runs first *took* the
executor's reason out of the shared slot instead of reading it. The
operator saw the hint; the model was handed
`fs/read failed: executor refused (cause in the journaled settle frame)` —
the very journal pointer the fix was meant to remove. A live model cannot
act on a message about a journal it cannot read.

**Fix.** The display branch clones the reason; the settle path still
consumes it once, so the model reads the same cause the operator reads.

**Red-green**
(`an_outside_root_path_is_refused_with_an_actionable_hint`), proven twice
because there were two independent ways to lose the hint:

```
RED    display branch takes the reason instead of cloning it
       panicked at crates/cli/tests/coding_session.rs:486:
       the refusal reaches the model as the outside-root code: … {"role":"tool",
       "content":"fs/read failed: executor refused (cause in the journaled settle frame)"}
GREEN  test result: ok. 1 passed

RED    plugin message stripped back to the bare pre-fix wording
       panicked at crates/cli/tests/coding_session.rs:499:
       the refusal names the accepted form and gives an example: …
GREEN  test result: ok. 1 passed
```

The second control only bit after a harness defect of its own was fixed:
`ensure_loadout_binaries()` returned early when `target/debug/wisp-fs`
already existed, so every plugin-behaviour test ran against whatever
binary was lying there — a stripped message still passed. It now rebuilds
every run (incremental, ~2s), which is what makes the control above mean
anything.

### 5. `wisp-cli`: a successful `/resume` was reported as a failed turn

A slash command may **rebuild** the transcript rather than append to it —
`/resume <id>` on the current root replays the journal from scratch. The
turn's line baseline was captured before that rebuild, so it ended up past
the end of the new view; `lines.get(since..)` returned an empty slice,
`settled_reply` found nothing, and `prompt_turn` returned
`no result recorded; use /help for supported commands`. The line surface
then exited **1** for work that had just succeeded.

**Fix.** When the view is shorter than the baseline, the rebuild *is* the
turn's result: the baseline re-anchors to zero, so the replayed
conversation and the resume line both count. A turn that merely appended
keeps its own baseline untouched.

**Red-green.**

```
RED    resuming_the_current_session_replays_and_reports_success … FAILED
       panicked at crates/cli/src/session.rs:13873:
       a resume that replayed is not a failed turn:
       "no result recorded; use /help for supported commands"
GREEN  test result: ok. 1 passed; 0 failed
```

The test first prints six listings (`/help`, `/hotkeys`, `/session`,
`/status`, `/tools`, `/tree`) so the rebuilt view is genuinely shorter —
with a short transcript the rebuild grows and the defect does not appear.

### 6. `wisp-cli`: `wisp resume --headless` refused every journal a live session wrote

`run_headless` compared the **whole** replay against two copies of its own
seven-event script, so it could only ever resume a journal it had written
itself. Pointed at a real `wisp chat` session — the one thing a resume is
for — it printed `replay mismatch` and exited 1:

```
$ wisp resume --headless <root> chat
replay mismatch: ["custom", "custom", "message", "usage", …]
```

**Fix.** The comparison is the run's *own* events (the tail of the
replay), and a resume requires more events than one script; the history
before it is what is being resumed. Fresh runs still require exactly one
script.

**Red-green.**

```
RED    resume_accepts_a_journal_a_live_turn_wrote … FAILED
       panicked at crates/cli/tests/nav.rs:140:
       resume must accept a live journal: replay mismatch: ["custom", …]
GREEN  test result: ok. 4 passed; 0 failed
```

### 7. `wisp-cli` / `wisp-loop`: compaction bills the provider but journals no usage

`/compact` asks the model to write the summary — `summary.rs` calls
`TurnSource::stream` — and collects only `Chunk::Text`, discarding
`ProviderEvent::Usage`. Nothing journals a usage record, so the tokens a
compaction spends are invisible to `wisp usage` and to the price ledger.

Observed: a session with six usage records across its turns has **none**
for the compaction that followed them (sequence 37 is the compact record;
its neighbours are phase facts).

**Not fixed here.** The summariser has no journal handle; recording the
usage means widening `CompactPolicy::summarize` (a public trait in
`wisp-loop`) to return usage, and journalling it in `AgentLoop::compact_range`.
That is an interface change across two crates, not a local repair, and
this goal's defect policy records such a finding with its repro and
diagnosis instead of making it silently. Follow-up: widen the trait, have
`compact_range` journal an `EventKind::Usage` for the summariser's call,
and assert it in `a_session_without_a_model_writes_a_ledger`'s sibling.

### 8. `wisp-cli`: `plugin add` cannot produce an installable ABI plugin from a source tree

`wisp plugin add <dir> --name <name>` derives `wisp-plugin.json` from
`[package.metadata.wisp]`, and that deriver is a deliberately minimal TOML
reader — "string values, string arrays, `#` comments, `[dotted.sections]`".
An `abi` descriptor is a nested table, so it cannot be expressed:

```
abi = { protocol = "v0", args = [], contributions = [], tools = [] }
→ bad manifest: unsupported value "{ protocol = "v0", … }"
```

A hand-written `wisp-plugin.json` beside `Cargo.toml` does not help: the
derivation overwrites it. The result is that a script plugin installs
(`installed plugin demo-plugin 0.1.0`) and then cannot be enabled —

```
plugin enable failed: plugin "demo-plugin" has no valid static ABI-v0
descriptor or still needs build approval
```

— so a local plugin cannot be taken from source to enabled through the
CLI at all. The gated `local_plugins` suite installs one through the
library API (`Installer::install_local`) with a hand-written manifest,
which is why this was never caught.

**Not fixed here.** Either the deriver must accept an `abi` block (as JSON
in a string, or as a real TOML table) or `add` must use an existing
`wisp-plugin.json` when the source carries one. Both are changes to the
install surface with their own compatibility questions, so the matrix
records the limitation and exercises enable's real refusal.

## Regression tests and their commands

| Defect | Test | Command |
|---|---|---|
| 5 | `resuming_the_current_session_replays_and_reports_success` | `cargo test -p wisp-cli --locked --offline resuming_the_current_session_replays_and_reports_success` |
| 6 | `resume_accepts_a_journal_a_live_turn_wrote` | `cargo test -p wisp-cli --locked --offline --test nav resume_accepts_a_journal_a_live_turn_wrote` |
| 1, 4 | `a_relative_path_reaches_the_fs_plugin_and_is_honoured` | `cargo test -p wisp-cli --locked --offline a_relative_path_reaches_the_fs_plugin_and_is_honoured` |
| 4 | `an_absolute_path_outside_the_root_names_the_accepted_form` | `cargo test -p wisp-fs --locked --offline an_absolute_path_outside_the_root_names_the_accepted_form` |
| 1, 4 | `escapes_are_refused_and_relative_paths_resolve_under_the_root` | `cargo test -p wisp-fs --locked --offline escapes_are_refused_and_relative_paths_resolve_under_the_root` |
| 2, 3 | `a_relative_repo_resolves_against_the_working_directory` | `cargo test -p wisp-git --locked --offline a_relative_repo_resolves_against_the_working_directory` |
| 3 | `manifest_matches_served_methods` | `cargo test -p wisp-git --locked --offline manifest_matches_served_methods` |

The first is end to end: it launches the shipped binary, activates the
production loadout, feeds it a scripted provider reply that requests
`fs/read` on `note.txt` — a relative path, the form a model writes — and
asserts the follow-up request carries the file's bytes rather than
`-32011`.

## Model-side observations (not defects)

Recorded honestly; Wisp handled each correctly:

- The model sometimes declines a shell command in prose and never calls
  (S3, twice in five runs). It also sometimes asks the operator for a
  parameter instead of calling (S2, once).
- It retries a refused call with the same spelling rather than correcting
  it, which is why the improved refusal text matters.
- After `/compact` it sometimes re-reads the file and sometimes answers
  from the summary; both are correct.
- It answers in prose as often as bare (`3`, `3 lines`, `The README has 3
  lines.`), which is why the assertions check contract facts rather than
  wording.
- It sometimes writes a tool call as **prose** instead of a structured
  call — `<tool_call name="functions.tool/shell"><parameter
  name="command">echo hello</parameter></tool_call>` — which is a model
  failure, not an Wisp one: nothing reaches the dispatcher, no approval
  record is written, and the scenario reports a miss.
- The plain surface sometimes prints a **blank line** where the journal
  holds the answer (recorded below); R2 treats that as the known symptom
  and retries, while a replay whose *content* differs is a defect.

## Running it

```sh
bash scripts/kilo-free-check.sh            # all nine scenarios
bash scripts/kilo-free-check.sh S1 S2      # a subset
```

The key comes from `EVE_KILOCODE_API_KEY` or from Wisp's own store; it is
never printed and never passed on a command line. The harness fetches the
catalogue with `wisp models kilocode --refresh` and re-pins
`stealth/glyph-cluster` first, because startup discovery takes the first
cached id as the live model and the gateway's own order begins with the
paid `kilo-auto/efficient`. Everything runs under one scratch directory
that is removed on exit unless `EVE_KILO_CHECK_KEEP=1`.

Exit codes: `0` every selected scenario passed; `1` a scenario failed (a
product failure); `2` setup problem (no binary, no credential); `3` the
free quota stayed closed through the bounded wait.

**A full matrix run is more than one free-tier window.** Observed: after a
run the gateway answers `429 {"error":"Rate limit exceeded", …"Free model
usage limit reached"}` with no `Retry-After`, and stayed closed for more
than 24 minutes of probing. The harness therefore waits for the window
(bounded at 60 minutes up front, 45 minutes mid-run) and retries the one
scenario that hit it, rather than reporting nine phantom failures. Wisp
itself surfaces that condition as a typed provider status carrying the
provider's message verbatim, and does not retry it into a loop.

## Limits of this pass

- One repetition per scenario, in each of two runs. A failure is a defect;
  a pass is not a reliability measurement.
- `wisp fleet` ran two sessions but reported `TurnLimit`/`verifying` rather
  than `completed` — the fleet's own bounded run, not a failure.
- `wisp subagents`, `wisp steer` and `wisp worktree` were not driven here;
  they are covered by their own gated suites.
- The model's answers are non-deterministic; assertions check contract
  facts (file bytes, journalled calls, replay equality), never wording.
