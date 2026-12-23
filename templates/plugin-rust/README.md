# Wisp plugin starter — Rust

Minimal Wisp v0 subprocess plugin in Rust with **no dependencies**
(standard library only). `src/sdk.rs` owns the wire (framing scan,
strict base64, single `eve/handshake` at `protocol 0.1.0`,
correlated `-32601` on unknown methods, ignored notifications, exit
0 on EOF, exit 64 on malformed input); `src/main.rs` implements the
examples on top:

- `tool/echo` — answers success with the exact request params bytes.
- `tool/wait` — blocks until cancelled, then error `-32000`
  (an early `eve/cancel` settles the next wait at once).
- `provider/poll` + `provider/cancel` — scripted poll walk
  (`text` → `finish/stop` → `run_end`, `finish/cancelled` after cancel).

## Pinned local setup (no network, no publication)

- Rust **1.97.1** (`rust-toolchain.toml` pins it; MSRV floor 1.95, matching the Wisp workspace).
- No crates beyond std: `cargo build --offline` works from a clean
  copy with no registry access, and nothing is published anywhere.

```sh
cargo build --offline
```

## Run the conformance checks

Build the workspace `wisp-conformance` runner once (from the Wisp repo;
it is a local binary, never a published package):

```sh
# in the Wisp repo:
cargo build -p conformance --offline
CONF=/abs/path/to/wisp/target/debug/wisp-conformance
```

Then against this template (absolute binary path — the host never
searches `PATH`):

```sh
BIG=$(python3 -c 'print("{\"msg\":\"" + "x"*70000 + "\"}")')
"$CONF" --protocol --lifecycle \
  --tool tool/echo --params '{"msg":"hi"}' --expect-ok '{"msg":"hi"}' \
  --tool tool/nope --params '{}' --expect-err '-32601:unknown_method' \
  --cancel tool/wait --params '{}' --code -32000 \
  --output-limit tool/echo --params "$BIG" \
  --provider 2:finish \
  -- /abs/path/to/target/debug/wisp-echo-tool
```

(`$BIG` is a ~70 KiB payload: the reply crosses the 64 KiB host
bound, so the host must kill, never truncate. `--stubborn` is not
passed — it only fits a binary that ignores EOF.)

Expected: `9 passed, 0 failed`.

## Test script

`test.sh` runs the same suite end to end. It takes the runner binary
as `$1` (default: `../../target/debug/wisp-conformance` relative to this
starter's own directory, so it resolves inside an Wisp checkout; copied
elsewhere, pass the absolute path):

```sh
./test.sh /abs/path/to/wisp-conformance
```

## Layout

- `src/sdk.rs` — the vendored SDK (framing, dispatch, `Call` +
  `Action` + `Handler`, strict base64). Copy it with the plugin.
- `src/main.rs` — method implementations on top of the SDK.
- `Cargo.toml` — zero dependencies, `[workspace]`-standalone so the
  template builds both in place and copied to any clean directory.
- `rust-toolchain.toml` — pins 1.97.1.
- `test.sh` — offline build + conformance invocation.
