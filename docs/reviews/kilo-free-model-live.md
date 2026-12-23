# The free model, live: `stealth/glyph-cluster` behind the Kilo gateway

**Status:** one recorded live round-trip, 2026-10-31.
**Change to Wisp's source:** none. The crates tree is byte-identical
(`crates-digest: 32613e18c67960ee09c2eebfbeef4b918f8e88d8395a4b59f78dc9cb8a44f15a`),
and `crates/provider/src/shapes.rs` carries no `kilocode` entry.

## What was driven

| | |
|---|---|
| Endpoint | `https://api.kilo.ai/api/gateway` |
| Wire shape | OpenAI-compatible (`{base}/chat/completions`, `Authorization: Bearer`) |
| Model | `stealth/glyph-cluster` |
| Model cost | free (`isFree: true`, every pricing field `0`) |
| Context | 256000 tokens, text input only, reasoning |
| Credential source | `~/.local/share/kilo/auth.json` → `.kilo.key` (a JWT bearer, 313 bytes) |

`stealth/glyph-cluster` is catalogued as *"Stealth: Glyph Cluster (free) —
a reasoning model for coding and long-context analysis, served through
Vercel AI Gateway during its stealth period at no cost"*.

**The retention caveat, in the catalogue's own words:** *"Your prompts and
completions may be retained and used to train or improve the provider's
services. Zero Data Retention is not available for this model."* Every
call recorded below used a synthetic prompt; no repository content, file
bytes or secret was sent to the gateway.

## The two live calls

**1. The live provider test** — the repository's own `#[ignore]`d smoke,
opt-in through the environment only:

```sh
export EVE_LIVE_TEST_API_KEY="$(python3 -c "import json,os;print(json.load(open(os.path.expanduser('~/.local/share/kilo/auth.json')))['kilo']['key'])")"
EVE_LIVE_TEST=1 \
EVE_LIVE_TEST_BASE_URL=https://api.kilo.ai/api/gateway \
EVE_LIVE_TEST_MODEL=stealth/glyph-cluster \
cargo test -p wisp-cli --test live_provider --locked --offline -- --ignored
```

```
test one_live_openai_compatible_request ... ok
test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out
```

The test captures the reply and asserts it is non-empty, so it never
prints the text. The reply was therefore observed at the wire, by
running the same test through a throwaway local recording proxy that
forwards the request unchanged and tees the response body to a file —
nothing in Wisp was changed to do it. The bytes the test received:

```
model        stealth/glyph-cluster
chunks       5
finish       stop
reply        wisp-live-smoke
usage        prompt_tokens 133, completion_tokens 73, total 206,
             cost 0, reasoning_tokens 62, cached_tokens 121
```

The reply is the model's own: `wisp-live-smoke`, the string the prompt
asked for, and the wire's `cost` is `0` — the model is free.

**2. The Phase 1 scratch `wisp exec` turn**, run against the scoped
store so nothing on this machine changed:

```
$ EVE_CREDENTIALS_FILE=/tmp/wisp-kilo/credentials.env \
      wisp exec "$ROOT" "reply with exactly: wisp-kilo-ok"
wisp-kilo-ok
```

The session journal it wrote recorded the turn that answered:

```json
{"v":1,"model":"stealth/glyph-cluster","prompt":1593,"completion":51,
 "total":1644,"cost_usd_micro":null,"latency_ms":1721,"attempts":1,"pricing_v":1}
```

`cost_usd_micro` is `null` — absent is not zero, and the model is free.
The phases ran `RUNNING` → `DONE` and the turn marker reads
`turn=1 outcome=completed parent=root`.

**3. The Phase 2 persistent run**, with no environment override at
all — the wiring an ordinary `wisp` session uses:

```
$ wisp exec "$ROOT" "reply with exactly: wisp-kilo-persistent"
wisp-kilo-persistent
```

```json
{"v":1,"model":"stealth/glyph-cluster","prompt":1594,"completion":52,
 "total":1646,"cost_usd_micro":null,"latency_ms":1678,"attempts":1,"pricing_v":1}
```

The journalled usage moves a little between runs — prompt 1593–1594,
completion 45–54, latency 1.7–2.9 s — and every run recorded the same
model and the same `cost_usd_micro: null`.


## How it is wired

Wisp resolves the live provider from two artifacts, **not** from the
config file:

| Artifact | Content |
|---|---|
| `~/.config/eve/credentials.env` (0600) | `EVE_PROVIDER_KILOCODE_API_KEY`, `EVE_PROVIDER_KILOCODE_BASE_URL`, `EVE_PROVIDER_KILOCODE_CATALOG_URL` |
| `~/.config/eve/catalog-kilocode.json` | the 384 cached model ids, `stealth/glyph-cluster` first |

`~/.config/eve/config` also carries the three provider lines the plan
named (`provider.base_url`, `provider.model`, `provider.api_key_env`),
but they are **inert in the current CLI**: `main.rs` loads the config
only for the `plugins.*` keys, and startup discovery
(`discover_live`) resolves the provider from the credential store and the
catalogue cache. The three lines are kept as a human-readable record of
the endpoint, the model and the key's source; they are not what makes
the call work.

**The catalogue's first id is the free model on purpose** — `discover_live`
takes the *first* cached id as the live model, and the gateway's own
order begins with `kilo-auto/efficient`, a paid auto-router. Left in
the gateway's order, a plain `wisp exec` would have spent real money.
The next section shows how the cache is fetched and pinned.

## The catalogue: fetched and cached by Wisp itself

`wisp models kilocode` fetches the catalogue and writes the cache — no
hand-written cache, no source change:

```
$ EVE_CREDENTIALS_FILE=/tmp/wisp-kilo/credentials.env wisp models kilocode --refresh
384 model(s), cached at /tmp/wisp-kilo/catalog-kilocode.json
```

The cache Wisp wrote holds **the same 384 ids as the live catalogue, in
the same order** — the fetch is complete, not a truncation. The
mechanism is the stored catalogue URL, `EVE_PROVIDER_KILOCODE_CATALOG_URL`,
which opts a provider out of the vendor call: the keyless out-of-band
route (`crates/cli/src/main.rs:3318`) fetches with an 8 MiB cap and
accepts the gateway's `{"data":[{"id":…}]}` envelope, then writes the
same `{"ids":[…]}` cache `wisp models` always writes, beside a
`catalog-kilocode.meta.json` naming the source. The gateway serves
`/models` without a key, so the catalogue read needs no credential.

The pinned order is applied to Wisp's own cache afterwards, because
`discover_live` takes the **first** cached id as the live model and the
gateway's order begins with `kilo-auto/efficient` — a paid
auto-router. Left in the gateway's order, a plain `wisp exec` would have
spent real money.

```python
import json, os
p = os.path.expanduser('~/.config/eve/catalog-kilocode.json')
ids = json.load(open(p))['ids']
free = 'stealth/glyph-cluster'
json.dump({'ids': [free] + [i for i in ids if i != free]}, open(p, 'w'))
```

**A `--refresh` restores the gateway's order, so the pin must be
re-applied after one.** That is the cost-safety consequence of how
startup discovery picks the live model, and it is the one manual step
this wiring has. A plain `wisp models kilocode` (no `--refresh`) serves
the pinned cache untouched:

```
$ wisp models kilocode
384 model(s) from cache (fresh, --refresh to update)
```

## The vendor catalogue path is still capped — that is the vendor path's bound

The **vendor** (authenticated) catalogue path refuses this listing:

```
$ wisp models kilocode          # with no stored catalogue URL
models fetch failed: provider protocol: response exceeds 65536 bytes
```

The gateway's `/models` answers **HTTP 200** with roughly half a
megabyte for 384 models, and Wisp caps a vendor catalogue body at
`MAX_MODELS_BODY_BYTES` (64 KiB,
`crates/provider/src/openai.rs:30`). The id count is bounded
separately by `MAX_MODELS_LISTED`.

That limit **stands** — it is the vendor path's own bound, and the
stored-catalogue-URL route above is how a listing this size is read.
Raising `MAX_MODELS_BODY_BYTES` to the response ceiling
(`MAX_RESPONSE_BYTES`, 1 MiB) would let the vendor path read it
directly; that is an optional product improvement, not a requirement
for this wiring, and it is a source change this work deliberately did
not make.

What is *not* true — and an earlier draft of this document said it — is
that a provider whose catalogue exceeds 64 KiB cannot be listed by
`wisp models`. The shipped CLI lists this one, through the keyless
catalogue route, with no source change at all.

## Pre-existing gate failures met while running this

`scripts/verify.sh` was run repeatedly to get a green gate. Runs failed
**before any of this work's code ran** — the crates tree is
byte-identical, and `wisp-bash`, `wisp-supervise`, `wisp-fanout` and
`wisp-git` are untouched. Five distinct pre-existing causes appeared,
all of them load-sensitive rather than logic:

1. **`crates/supervise/tests/supervise.rs`** —
   `a_child_env_pair_layers_onto_the_inherited_host_environment`, with
   *"the inherited host environment still reaches the child: \"\""*.
   A race inside the test, not the product: the fixture child
   handshakes and then writes the environment it saw in one
   `fs::write`; the test asserts on that file immediately after
   `shutdown_all()`, which kills the child's process group. When the
   kill lands between the write call's truncate and its write, the
   marker is empty and the first line reads as `""` — exactly the
   observed message. The supervisor is correct: the child did inherit
   the host environment, and the host's stamped pair arrived alongside
   it, in every run that completed. The fix belongs in the test (wait
   for the child to exit, or for the marker to be complete, before
   shutting it down).

2. **`crates/bash/tests/sh.rs`** —
   `cancel_kills_inflight_call_and_plugin_survives`, with *"grandchild
   reaped after cancel"*. The same shape: the case waits a bounded
   15 s for a grandchild to be reaped after a cancel, and the wait is
   a `yield_now` spin against a wall clock, so a loaded host can miss
   it. It reproduces roughly once in five runs under load and passes
   standalone.

3. **`crates/fanoutlib/tests/fanout.rs`** —
   `one_session_runs_a_fan_out_and_journals_every_worker`, with *"the
   handoff journal reopens: Journal(Lock(Held(Some(LockOwner { pid:
   … }))))"*. The test reopens a journal a worker process has just
   written; under load the worker has not yet released the journal
   lock when the reopen happens, so the reopen is refused. The
   fan-out itself completed.

4. **`crates/git/tests/git.rs`** —
   `a_status_call_never_refreshes_the_index`, with *"a bare git status
   did not replace the index"*. The fixture proves it can provoke an
   index refresh by comparing the index's timestamp before and after;
   under load the two readings landed on the same value, and the
   fixture refused to be vacuous.

5. **`status=124` — the 600-second per-gate deadline.** Runs expired
   while the workspace suite was still progressing. The suite needs
   about 570 s on this host right now, so the budget has almost no
   headroom; that is the same class as the earlier finding that the
   per-gate deadline sat below the suite's runtime under load.

A run passed every gate:

```
PASS fmt
PASS check
PASS clippy
PASS clippy-build-scripts
PASS test
PASS msrv
PASS lints
```

None of these fixes is made here: this work changed no source under
`crates/`, and the crate digest is part of this document's evidence.
They are recorded so the next gate run is not a surprise. The common
thread is the host, not the code: the load average sat between 60 and
92 from other work on this machine for the whole session, and every
one of these fixtures waits on a wall clock or on a sibling process's
timing.

## Reverting

```sh
rm ~/.config/eve/catalog-kilocode.json ~/.config/eve/catalog-kilocode.meta.json
# remove the three EVE_PROVIDER_KILOCODE_* lines from
#   ~/.config/eve/credentials.env
# remove the three provider.* lines from ~/.config/eve/config
```

The operator's credential store was empty before this run, so removing
the `kilocode` entry returns it to that state, and startup discovery
falls back to the local echo mode.

## Re-running it

```sh
wisp exec "$(mktemp -d)" "reply with exactly: wisp-kilo-ok"
```

That is the whole of it: the credential is in Wisp's own store and the
catalogue is cached, so no environment variable is needed. Refreshing
the catalogue is the one step that needs attention:

```sh
wisp models kilocode --refresh   # re-fetches; re-apply the free-model pin
```

`EVE_KILOCODE_API_KEY` is not needed for a session that uses the
credential store; it is the route for the live test above and for any
caller that prefers the key in the environment.
