# WASM component substrate decision (EVE-40)

## Decision

**Wasmtime components (default), pinned; Extism documented as the
rejected alternative.** The subprocess JSON-RPC path stays
first-class — WASM is a second host behind the same registration,
approval, and supervision traits, not a replacement. Rust is the
first guest language; TypeScript/Python WASM guests are conditional
on toolchain evidence (subprocess authoring for those languages
remains available via EVE-47).

## Read-only architecture checkpoint

Current attach points (no code changed by this goal):

- `supervise`: spawn, call deadlines, drain-then-terminate
  cancellation. A WASM host reuses the deadline shapes with fuel
  (byte budget) and epoch increments (cancellation) instead of
  signals.
- `pluginapi` framing: stdio JSON-RPC v0/v1 handshake +
  `unknown_method` refusal. A component guest speaks the same
  method/params/result shapes over exported/imported functions
  instead of frames; protocol versioning follows
  `docs/design/compat-matrix-v0.md`.
- Registry/approval (`pluginapi`, `config`): contributions
  are staged, validated, and activated; allowlists gate execution.
  WASM capability grants plug into the same approval surface as
  build-script approval (explicit, never ambient).
- `install` manifests: file entries already carry sha256; a
  `.wasm` component is one more hashed file plus an explicit
  `manifest_version` label — no manifest redesign.
- `wisp-conformance`: the runner pattern (real subprocess, temp
  dirs, bounded waits) extends to a component guest fixture.

## Toolchain evidence (checked 2026-09-18, crates.io API)

| Item | Evidence | Reading |
| --- | --- | --- |
| wasmtime latest stable | 48.0.2 (2026-09-10), `rust_version = 1.95.0` | Actively maintained; builds under the pinned 1.97.1 toolchain, but adopting it raises the 1.95 MSRV floor for the host crate |
| extism latest stable | 1.30.0, no declared `rust_version` | Maintained, but no toolchain floor commitment to check against |
| wit-bindgen latest | 0.62.0 | Stable-channel Rust guest generation; first-guest-language claim holds |
| This repo | `vendor/`-only builds, no wasmtime/extism vendored, linux-x86_64 only | Either choice needs new vendored crates; single-platform alpha stance unchanged |
| Precedent | implementation plan references wasmtime fuel/epoch examples at pin `5cde1175` | Fuel + epoch interruption already mapped to Wisp's deadline model |

## Wasmtime vs Extism

Choose Wasmtime components because:

1. **Standards, not a second ABI.** WIT + WASI 0.2 components are
   portable across hosts; Extism's PDK ABI is Extism-specific and
   its runtime embeds its own Wasmtime (version-lag and duplicate-
   runtime risk).
2. **Enforcement maps 1:1 onto Wisp's model.** Per-invocation fuel
   is the byte budget; epoch increment is cancellation; store
   resource limiters are the memory cap. Extism's capability model
   would duplicate Wisp's own approval/grants layer (two sources of
   truth for the same denial).
3. **Rust guests are first-class today** via wit-bindgen on stable
   Rust — matching the Rust-first guest decision.

Extism is rejected (not ignored): if the TS/Python component
toolchains (`jco`, `componentize-py`) prove unfit at the EVE-41
gate, the fallback is Extism PDKs for non-Rust guests **or** —
preferred — keeping TS/Python on subprocess. A documented
unsupported guest path is never a passing claim.

## WIT and host-import boundaries (v1 sketch)

```wit
package eve:plugin@1.0.0;

interface invocation {
  invoke: func(method: string, params: list<u8>) -> result<list<u8>, string>;
}

interface host-log {
  log: func(level: u32, text: string);
}

world guest {
  export invocation;
  import host-log;
}
```

Rules:

- The guest exports `invoke` only. Method routing, byte limits,
  and approval reuse the existing catalog/policy shapes.
- The host imports exactly one function family: bounded logging.
  **No filesystem, network, clock, or random imports in v1.**
  Anything beyond logging arrives as a new WIT interface with its
  own grant type and approval — never silently.
- The component's own linear memory is its only state; no
  cross-invocation handles survive unless the host models them
  explicitly (store reclamation is an EVE-41 exit criterion).

## Authority rules (WASM does not solve isolation by itself)

1. **Deny by default.** A component with no grants can compute and
   return bytes; every effect beyond that is a denied capability
   until declared and approved.
2. **Grants are manifest-declared and operator-approved**, on the
   same surface as build-script approval: declared in
   `wisp-plugin.json`, approved out of band, recorded on disk.
3. **Budgets are enforced by the engine, not the guest**: finite fuel
   for component instantiation/start code, fresh fuel per invocation,
   epoch deadline per call, and a memory limiter per store. Fuel is
   the unconditional start-code bound; epoch ticks provide only
   cooperative cancellation once a guest exists. Exhaustion yields
   typed errors, and blocked-host-call cancellation keeps the EVE-42
   semantics (bounded, documented).
4. **Supply chain is pinned**: component bytes are sha256-hashed
   install artifacts; host (`wasmtime`, `wit-bindgen`) versions are
   Cargo.lock pins plus vendored sources. A version bump is a
   deliberate change with its own note, per the compat matrix.

## Guest restrictions vs subprocess ambient authority (EVE-42)

Subprocess plugins (EVE-33 install model) inherit **ambient authority**: environment, filesystem, process spawn, and network
are all reachable unless supervision (timeouts, kill) or approval
(build/enable gates) stops them. They are allowlisted by method but
not capability-isolated. WASM guests invert this: **deny by
default at the import boundary** — unreachable unless imported,
granted, and approved.

| Capability | Subprocess plugin | WASM guest (v1) |
|---|---|---|
| Compute over bytes | yes | yes |
| Filesystem | ambient (inherited fds/cwd) | no import: cannot link |
| Network / process spawn | ambient | no import: cannot link |
| Env / clock / random | ambient | no import: cannot link |
| Host log | stderr / JSON-RPC channel | single `host-log` import, 16 KiB cap, oversize truncated pre-format, and the cut lands on a character boundary |
| Unlisted method | unavailable / Unknown | `DeniedCapability` before the guest runs |
| Runaway CPU | supervision timeout kills process | finite instantiation fuel + per-call fuel/epoch trap into typed errors |
| Memory blowup | OS OOM / RSS pressure | store limiter denies growth into `OutOfMemory` |
| Cancellation | SIGKILL, outcome-unknown | epoch `Interrupt` into `Cancelled` |
| Invalid artifact | manifest/checksum refusal | `BadComponent` at load (bytes) or spawn (imports/exports) |
| State across calls | process lifetime | per-guest store, reclaimed on drop |

Rules:

1. **No silent reintroduction.** A new WASM import beyond
   `host-log` is a new WIT interface with its own grant type and
   approval, on the same surface as build approval — never an
   ambient leak.
2. **Choose the surface by need.** Subprocess stays first-class
   for capabilities WASM cannot express (real I/O, child
   processes); pick it when the plugin needs ambient authority and
   accept supervision as the boundary. Pick WASM for pure compute
   over bytes where the import boundary is the proof.
3. **Failure parity.** Both surfaces fail typed, never hang:
   EVE-42 pins the WASM side (`pluginwasm/tests/failures.rs`,
   13 tests: blocked import, instantiation fuel, invalid guests, memory
   cap, cancel generations/broadcast/races, log flood, churn). The
   count was 8 in an earlier draft and the enumeration had quietly
   dropped the instantiation-fuel fixture, which is the one covering a
   start-section loop burning CPU *before* a guest handle exists and so
   before cancellation can attach — a real parity case, not a detail.
   The log row's two sharp edges are measured at their own boundaries
   rather than only from above: the 16 KiB cap is inclusive and a flood
   fills it exactly, a full sink drops the next entry whole rather than
   storing an empty line, and the pre-format cut stops on a character
   boundary (a raw byte slice there panics inside the import handler
   on a multi-byte log line)
   (`the_log_sink_is_inclusive_at_its_cap_and_cuts_on_character_boundaries`).

## Bounded implementation gate (EVE-41 entry/exit)

Entry: wasmtime + wit-bindgen pins in `Cargo.lock` and `vendor/`;
new `pluginwasm` crate skeleton behind existing traits.
Exit: fixture conformance, denied-capability refusal, bounded
instantiation/start fuel, per-call fuel exhaustion, cancellation via
epoch, and store-reclamation tests green; subprocess support
untouched and first-class.
Non-goals: TS/Python guests, WASI filesystem/network grants,
registry or distribution work.
