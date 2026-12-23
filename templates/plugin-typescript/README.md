# Wisp plugin starter — TypeScript (Node.js)

Minimal Wisp v0 subprocess plugin in TypeScript-flavoured JavaScript
with **no dependencies** (Node.js built-ins only). `wisp_sdk.mjs`
owns the wire (LF-delimited JSON, strict base64 envelopes, single
`eve/handshake` at `protocol 0.1.0`, correlated `-32601` on unknown
methods, ignored notifications, exit 0 on EOF, exit 64 on malformed
input); `plugin.mjs` registers the examples:

- `tool/echo` — answers success with the exact request params bytes.
- `tool/wait` — blocks until cancelled, then error `-32000`
  (an early `eve/cancel` settles the next wait at once).
- `provider/poll` + `provider/cancel` — scripted poll walk
  (`text` → `finish/stop` → `run_end`, `finish/cancelled` after cancel).

## Pinned local setup (no network, no publication)

- Node.js **v24.15.0** (check with `node --version`).
- No `npm install`: there is no `node_modules`, no lockfile, no
  registry access. Copy this directory anywhere and run it.

```sh
node plugin.mjs
```

`package.json` declares `type: module` and the engines floor for
documentation; it installs nothing.

## Run the conformance checks

Build the workspace `wisp-conformance` runner once (from the Wisp repo;
it is a local binary, never a published package):

```sh
# in the Wisp repo:
cargo build -p conformance --offline
CONF=/abs/path/to/wisp/target/debug/wisp-conformance
```

Then against this template (absolute interpreter path — the host
never searches `PATH`):

```sh
BIG=$(node -e 'console.log(JSON.stringify({msg: "x".repeat(70000)}))')
"$CONF" --protocol --lifecycle \
  --tool tool/echo --params '{"msg":"hi"}' --expect-ok '{"msg":"hi"}' \
  --tool tool/nope --params '{}' --expect-err '-32601:unknown_method' \
  --cancel tool/wait --params '{}' --code -32000 \
  --output-limit tool/echo --params "$BIG" \
  --provider 2:finish \
  -- /abs/path/to/node /abs/path/to/plugin.mjs
```

(`$BIG` is a ~70 KiB payload: the reply crosses the 64 KiB host
bound, so the host must kill, never truncate. `--stubborn` is not
passed — it only fits a binary that ignores EOF.)

Expected: `9 passed, 0 failed`.

## Test script

`test.sh` runs the same suite end to end. It resolves `node` from
your `PATH` and takes the runner binary as `$1`:

```sh
./test.sh /abs/path/to/wisp-conformance
```

## Layout

- `wisp_sdk.mjs` — the vendored SDK (framing, dispatch, `Call`,
  deferred replies, strict base64). Copy it with the plugin.
- `plugin.mjs` — method registrations on top of the SDK.
- `package.json` — metadata only, zero dependencies.
- `test.sh` — conformance invocation without publication.
