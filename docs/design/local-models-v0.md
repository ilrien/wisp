# Local models v0: the router is the operator's, Wisp only talks to it

Pi's local story is a bundled extension, not a runtime
(`src/extensions/llama/` in Pi 1.4.0): it registers a provider
named `llama.cpp` (`provider.ts:24`, registered at
`index.ts:44`) whose inference is plain OpenAI chat completions
against the router's `/v1` (`client.ts:158`,
`provider.ts:138`), with zero cost (`provider.ts:116`) and a
server URL that defaults to `http://127.0.0.1:8080`
(`provider.ts:25`) overridable by `LLAMA_BASE_URL`, plus an
optional API key (`provider.ts:193-201`). The catalog is the
router's live `GET /models`, and `/llama` (`index.ts:183`) is a
model manager — list, load, unload, download, Hugging Face
search — that only runs in interactive mode (`index.ts:187`).
Nothing in the extension spawns a server, downloads a binary, or
ships weights: every operation is HTTP against an operator-run
llama.cpp server in router mode, and a catalog without router
statuses is refused as "not ... router mode" (`client.ts:193`).

Wisp v0 keeps that division and reframes the manager as CLI. Two
thirds of Pi's shape already ships: inference is the M2
`llamacpp` endpoint row (OpenAI shape, keyless login, base-URL
override), and the catalog is `wisp models llamacpp`, which
live-fetches ids and caches them. What v0 adds is the manager
and the proof. No core changes, no protocol changes.

## The server is the operator's

Wisp never spawns `llama-server`, never downloads binaries or
weights, and never manages the server process. This matches Pi
exactly — their extension has no spawn path — and it is also
the honest shape under Wisp's authority rules: a subprocess Wisp
spawned would run with ambient user authority, and claiming to
supervise a GPU inference server would be a sandbox-shaped lie.
The operator runs the router; Wisp is an HTTP client. Setup is
one documented command the operator runs themselves, outside
Wisp.

## Inference (already shipped)

`wisp login llamacpp [base-url]` connects, keyless by default,
with an optional stored key for servers that set one. Keyless
login persists the endpoint (the passed URL, else the default):
a connect that stored nothing would be undiscoverable, and
every later command would fail asking for a login that already
happened. Discovery and resolution treat a base-URL-only entry
for a key-optional provider as a credential with an empty key,
and the wire sends no auth header at all — never an empty
`Bearer`. A base URL alone never authenticates a keyed
provider.
`/model llamacpp <id>` and `wisp exec` then turn against
`<server>/v1` through the standard OpenAI shape — the same
bytes a hosted provider sees, cost null (unpriced) like any
model outside the price table. Deliberately, the turn path
never checks for router
mode: a plain single-model `llama-server` answers `/v1/models`
and `/v1/chat/completions` without router statuses, and it
keeps working. Router-ness is the manager's concern, not
inference's.

## Catalog

`wisp models llamacpp [--refresh]` lists the server's ids and
caches them for the picker, same as any endpoint provider.
Router statuses (`loaded`, `sleeping`, `unloaded`, `failed`)
stay out of the picker: the picker selects ids, and whether an
id is routable right now is answered by the manager's list and,
ultimately, by the turn itself. Pi gates selectability on
status plus router autoload; Wisp v0 leaves that judgment to the
operator, because a wrong guess costs one failed turn, not a
wrong bill.

## The manager is a skill

Pi's `/llama` is a TUI screen; Wisp's manager is an
operator-owned skill — three script tools speaking the router's
management API, invoked as `wisp skills run llama <tool>`:

- `list` — `GET /models`, one JSON row per entry: id, status,
  source, failure detail when present.
- `load` — `POST /models/load {"model": id}`, then polls the
  catalog until the id reads `loaded` or fails.
- `unload` — `POST /models/unload {"model": id}`, then polls
  until the id reads `unloaded` or disappears.

Server resolution mirrors Pi: the `server` param wins, then
`$LLAMA_BASE_URL`, then `http://127.0.0.1:8080`. Key the same
way: the `api_key` param, then `$LLAMA_API_KEY`, then none.
Scripts read params JSON on stdin and write result JSON on
stdout per the skill-script contract
(`docs/design/skills-scripts-v0.md`); exit nonzero fails with
the stderr excerpt attached, which is where refusal lines go.

Why a skill and not the three obvious alternatives: a core
argv/slash client would put one vendor's management API in
core, against the plugin direction the M2 row already follows;
plugin tools are model-invoked, and asking the model to load a
model to ask the model things is the wrong round trip for
server ops; and a plugin-contributed executable command seam
does not exist — contributed commands are prompt assets, and
growing a dispatch protocol for them is a bigger design than
the manager it would carry. The skill ships as copyable files
under `docs/examples/skills/llama/`; the operator copies it
into a skills root and it runs. If managers outgrow skills, the
plugin-command protocol is the follow-up, not the prerequisite.

## Router wire

Three calls, all JSON, 15s per request like Pi's client:

- `GET /models` → `{"data": [{"id, "status": {"value",
  "failed?", "exit_code?"}, "source"?,
  "architecture"?, "meta"?}, ...]}`.
- `POST /models/load` with `{"model": id}` → 200 on accept.
- `POST /models/unload` with `{"model": id}` → 200 on accept.

The router-mode refusal is Pi's rule (`client.ts:193`): a
catalog whose entries lack a string `id` plus a string
`status.value` is not a router, and the manager says so —
naming router mode and the `/models` path — instead of
guessing. Load and unload poll `GET /models` after accepting
(250ms/100ms respectively, bounded at the skill timeout); a
`failed` status or an `exit_code` fails with the server's own
detail. Downloads are not v0 (see below), so there is no SSE
watch path.

## Proof fixture

A fake router on loopback serves `GET /models` with two
entries (one `loaded`, one `unloaded`), accepts load/unload,
and answers `/v1/chat/completions` with one SSE turn. The
fixture proves three things in order: `wisp models llamacpp`
lists both ids; `wisp skills run llama list/load/unload` against a
copy of the shipped skill flips the unloaded entry and reads
back both statuses; and `wisp exec` completes a turn through
the fixture with unpriced (null) cost. Every socket is
loopback; no
fixture step touches the network. The skill under test is the
shipped copy, staged into a scratch skills root — the test
proves the copy-and-run flow, not a second implementation.

## Follow-ups (not v0)

- **Download + Hugging Face search.** Pi downloads through the
  router (`POST /models`, SSE progress) with a `huggingface.ts`
  client for search and gated-repo handling. Wisp v0 has no
  download: it needs an SSE watch path plus HF auth, and the
  operator can already fetch weights with their own tooling.
- **Router autoload in the picker.** Pi lists unloaded presets
  as selectable when `models_autoload` is on. V0 leaves
  selectability to the operator; wiring `/props` autoload into
  picker rows is additive.
- **Context windows from the router.** Pi reads `meta.n_ctx`,
  `--ctx-size` args, and `n_ctx_train` with a 128k fallback.
  Wisp journals the configured window; per-model router windows
  stay future.
- **Decision/classifier models.** Pi exposes System One and
  classify endpoints. Wisp has no classifier concept; nothing
  to map to.
