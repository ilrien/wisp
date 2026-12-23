# EVE-23 validation — first-party filesystem plugin

## Contract

`docs/design/fs-plugin-v0.md`: `fs/read`, `fs/list`, `fs/write`,
`fs/edit` over one absolute root; strict JSON params without
third-party dependencies; error taxonomy -32010…-32015; approval
descriptors for host policy wiring.

## Implementation

- `crates/fs/src/lib.rs`: strict params parser (string/int
  values, full escape + surrogate handling), `scope_path`
  (absolute-only, deepest-existing-ancestor canonicalization,
  lexical tail folded without popping above root), four ops with
  atomic temp+rename placement, `manifest()` + `descriptors()`.
- `crates/fs/src/main.rs`: absolute-root argv, production
  handshake, `fs/*` dispatch loop on stdio.
- `crates/fs/tests/fs.rs` (6 tests, temp workspaces, no
  sleeps): exact write/edit/read/list roundtrip; stale + ambiguous
  conflicts leave bytes untouched; absolute-outside, relative,
  traversal, and symlink escapes refused; host-side Deny blocks
  `fs/write` before dispatch (file untouched); limits map to
  -32013 (read/write/list caps, offset past end), failures to
  -32010/-32014/-32602/-32601.

## Semantics decisions

- Path scoping is documented as NOT a sandbox (spec + lib docs);
  TOCTOU and hostile-root-owner attacks are explicit out of scope.
- `fs/edit` requires exactly one occurrence; `fs/write` never
  creates parent dirs; `fs/list` is non-recursive, sorted, names
  only; type checks precede reads so dirs-as-files report
  `not-a-file`, not `io`.

## Reviewer notes (round 1, BLOCKERS none)

- Fixed inline: spec `create?` drift removed; parser accepts
  `\\b`/`\\f` for JSON parity.
- Deferred: whole-file read before slicing/matching (op_read/op_edit
  allocate the full file for a small window). Changing that would
  refuse legitimate shrink-edits of large files; hostile roots are
  out of scope, output stays capped. Revisit if a max-file bound is
  ever specified.

Evidence: `docs/design/reviews/eve23-evidence/{gates.log,gates-traced.log,sha256.txt,vendor-tree.txt}`.
