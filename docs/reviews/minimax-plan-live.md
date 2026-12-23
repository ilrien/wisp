# Live check: `minimax-coding-plan/MiniMax-M3.1-Flash`

**Status:** passing and reproducible after a verification-hardening fix.
The synthetic matrix runs against the installed MiniMax plan credential
through Wisp; no repository content, key material, or operator document
is sent. Every Wisp invocation runs from a disposable synthetic work
directory, not the repository root.

## Target

| Field | Value |
| --- | --- |
| Provider | `minimax-coding-plan` |
| Upstream API | `https://api.minimax.io/anthropic/v1` |
| Wisp base URL | `https://api.minimax.io/anthropic` (the adapter appends `/v1/messages`) |
| Wire shape | Anthropic Messages |
| Model | `MiniMax-M3.1-Flash` |
| Published cost | input 0, output 0, cache read 0, cache write 0 (`$/M` tokens) |
| Context / output | 1,000,000 / 524,288 tokens |
| Inputs | text, image, video; Wisp exercises text and image |
| Reasoning | `low`, `medium`, `high`, `xhigh`, `max` |
| Tool calls | yes |

The credential source is `/home/dev/.local/share/opencode/auth.json`,
read only through the `minimax-coding-plan.key` field. Wisp does not copy
the value into its credential store, journal, transcript, or this report;
the harness exports it only to its own child processes.

## Harness

```sh
cargo build -p wisp-cli --offline
EVE_LIVE_TEST=1 cargo test -p wisp-cli --offline \
  --test live_minimax_plan -- --ignored
```

The test runs `scripts/minimax-plan-check.sh`, which first calls
`wisp auth check minimax-coding-plan`. Every scenario uses a synthetic
file or prompt under a disposable work directory. A model miss (wrong
tool, over-long chain) gets up to three clean attempts with a fresh
root; a product failure is never retried into a pass.

## Reliability fix

An independent rerun initially saw `PASS S1`, `PASS S2`, `FAIL S3`,
`FAIL R1`, `PASS M1`. The decoded journal showed the model wandering
into repository files when a memory prompt was ambiguous. Two changes
closed that hole:

1. The harness `cd`s into its synthetic work directory before any Wisp
   invocation, so no repository file can become tool context.
2. The memory scenario now instructs the model not to write files on
   the first turn and not to use tools on the recall turn, and asserts
   the exact passcode.

After the fix, the shell harness was run three consecutive times:

```text
PASS S1
PASS S2
PASS S3
PASS R1
PASS M1
```

All three runs exited `0`. The exact Rust target was then run twice:

```text
test live_minimax_plan_agentic_matrix ... ok
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
```

Run times were 15.52s and 27.24s; both exited `0`. No key value
appeared in stdout, stderr, the work directory, or this record.

## Scenario matrix

| Scenario | Contract | Result |
| --- | --- | --- |
| S1 | one synthetic basic turn returns `minimax-basic-ok` | PASS in all three post-fix runs |
| S2 | `fs/read` reads a synthetic `note.txt` from a synthetic project root | PASS in all three post-fix runs |
| S3 | two headless turns on one root preserve `zeta-seven` | PASS in all three post-fix runs |
| R1 | `wisp events` replays the turn and the remembered code from the journal | PASS in all three post-fix runs |
| M1 | a synthetic 16×16 red PNG is attached via `@red.png` and understood | PASS in all three post-fix runs |

## Later quota failure

A subsequent fresh run of the exact Rust target failed before any
scenario could exercise the product. The decoded journal records:

```text
provider status 429: Token Plan usage limit reached:
Upgrade your Token Plan or purchase Credits for more usage. (2056)
```

All five scenarios then reported FAIL because every provider call was
rejected at quota. This is an external plan limit, not a regression in
the harness or provider. The run is recorded here rather than hidden.

After plan usage was restored, the shell harness was rerun and printed
all five PASS lines with exit `0`. The exact Rust target was then rerun:
`test live_minimax_plan_agentic_matrix ... ok`, `1 passed; 0 failed`,
22.24s, exit `0`. The current live acceptance result is therefore
green again, with the intervening quota failure retained as evidence
rather than rewritten away.

## Boundaries

No protocol v0 change, default-model or loadout switch, credential
copy, remote catalog, publishing step, or repository content entered
the live run. The report records the observed failures and the fix,
not only the passing reruns.
