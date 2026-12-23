# Retired TUI reference archive

Wisp's line surface is a plain CLI: submit a prompt, answer required
questions, receive a settled result. That contract still holds for the bytes
it owns - a pipe, a redirect, a script, `wisp chat` by name.

The fullscreen surface was revived for a period, then retired again on
2026-10-29 in favor of the line-oriented CLI. The revival-era renderer,
driver, TUI-only tests/goldens, capture tooling, screenshots, and design
records are preserved under `retirement-20261029/`; see its `PROVENANCE.md`
for the exact pre-cut Git revision. No tag was created. The files under
`cli/src/` below remain the earlier pre-retirement reference snapshot.

## Provenance

The initial reference snapshot is from revision
`75fdad2b1095a50bce21203b03f55770806054ec` on `main`, immediately before the
plain-CLI migration. Files under `cli/src/` preserve the former driver,
session integration (including presentation-specific unit tests), and themes.
The session snapshot includes shared execution code for context; the active
session implementation remains authoritative for current execution behavior.
`cli/tests/` preserves the former fullscreen/default-surface expectations.

The earlier retirement moved only the first-generation driver and related
session sources; the fullscreen renderer itself was later revived. This
second retirement archives that renderer and its current integration under
`retirement-20261029/`, outside the active Cargo graph. The archive is
reference material, not a supported build target. Historical manifests and
tests may refer to their original workspace-relative paths; they are not
runnable unchanged here. Do not use archived claims or test names as evidence
of current CLI behavior.

No vendored build inputs are removed as part of retirement. Transport-neutral
`wisp-frontend` models and journal/replay contracts remain active. Explicit
`wisp plugin dev --watch` is a developer utility, not a session UI.
