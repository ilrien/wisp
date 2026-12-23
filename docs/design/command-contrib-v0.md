# Command-contribution contract v0 (T12)

A contributed command is a host-resolved name that expands to prompt
text. Data in, text out: the expansion becomes a user turn, and any
side effect happens through tools under the durable approval policy —
never through the command itself. Nothing in this contract loads code,
adds a wire method, or changes the frozen subprocess ABI. It answers
the "Future contract" row of
`../../archive/tui/retirement-20261029/docs/design/terminal-platform-boundary.md` (command discovery) and
the P2/T12 row of
`../../archive/tui/retirement-20261029/docs/design/pi-terminal-parity.md`: namespace,
collision, surface, trust, and disable semantics for contributed
commands, with ABI-v0 compatibility stated outright rather than
assumed. Bridging any source to the registry and palette is later
implementation work under these rules, not a fact this doc claims.

## Sources in scope

Three contribution sources, each already a data-only contract with
its own discovery and name rules:

- Prompt-asset directories in the `commands` format
  (`docs/design/commands-nav-v0.md`): `<name>.md`, `# <name>` header
  matching the stem, lowercase ASCII alnum + `-`, 1..=64 chars,
  `---` separator, `{args}` single-pass expansion, unknown `{...}`
  left literal. Discovery takes explicit operator-named directories,
  one level, `*.md` files only.
- Skill directories in the `skills` format
  (`docs/design/skills-v0.md`): `SKILL.md` with bounded frontmatter
  plus instruction body, skill names as lowercase ASCII segments
  (≤64 bytes), tools namespaced unconditionally under
  `skill/<skill>/<tool>`.
- Plugin-owned metadata through the local plugin lifecycle
  (`docs/design/pi-command-platform-v0.md`): installed + enabled +
  user-allowlisted + static ABI-v0, preflighted before first spawn.

What is out of scope is a fourth source: there is no `Command`
contribution kind on the subprocess ABI (see "ABI-v0 compatibility"
below), so a plugin subprocess cannot send commands over the wire.
A plugin that wants commands contributes them as data the host
discovers (asset files in its installed copy), resolved host-side.

## Namespace: the bare name is host-reserved

The bare `/name` namespace belongs to the host. Builtins
(`CommandId` in `crates/cli/src/command_registry.rs`, 61
commands) resolve there first, always, and a contribution never
claims a bare name. A contributed command is addressed qualified:

```text
/<owner>/<command>
```

where `<owner>` is the plugin id, the skill name, or the asset-scope
name, and `<command>` is the asset/skill-local name. The `/` inside
the token is host-side tokenization only — the session resolver
splits the line on whitespace and looks the whole token up; there is
no wire form, hence no wire change.

This is the skills rule lifted one level: `skills` prefixes
unconditionally because "a directory dropped into the skills tree
would own a host capability" otherwise, and the prefix holds "even
when the content is hostile". The same holds for commands: an
unqualified contributed `review` would sit at the same address as a
present or future builtin `review` and receive its invocations. The
UI contributions precedent agrees from the other side: names are
per-plugin `(plugin, name)` pairs and "the renderer prefixes every
row with the owner", so a contributed row can never visually
impersonate a builtin either.

Consequences, all load-bearing:

- Resolution never prefix-guesses and never falls back: an
  unqualified contributed name is `Unknown`, not a search
  (`commands` `ResolveError::Unknown`, "never prefix-guessed").
- Each source keeps its own name rules (asset 1..=64 chars + stem
  match, skill ≤64 bytes, registry contributions 1–128 bytes
  printable ASCII minus quote/backslash). The bridge validates at
  each source; this contract does not unify them, because unifying
  them would be a schema change and none is assumed.
- The asset's flat file name becomes the command part; the scope
  (the explicitly named directory's identity) becomes the owner
  part. `review.md` in scope `team` addresses `/team/review`.

## Collision: reservation, refusal, and first-wins — never silent shadowing

- **Builtin vs contributed is impossible by construction.** Bare
  names are builtins; contributed names are always qualified. A
  future builtin taking the name `review` changes nothing for
  `/team/review`. No precedence rule is needed where the addresses
  cannot meet.
- **Same owner, same command, different body: refused.** Registration
  fails with a diagnostic naming the owner, the command, and both
  sources — the `DuplicateContribution` precedent from
  `pluginapi/src/registry.rs`, where "a contribution name
  repeats within one manifest" fails staging. There is no merge and
  no precedence magic within one owner, for the reason the asset
  docs give: a file the scan skips is a file the operator believes
  is installed.
- **Same command, different owners: both live.** `/team/review` and
  `/personal/review` coexist, addressed distinctly — the UI
  precedent, where "cross-plugin collision is impossible by
  construction". Qualification is what makes this true; it is why
  the namespace rule is unconditional rather than a suggestion.
- **Same owner + command, identical body, two files: deduped.**
  First wins, recorded as an identical shadow — convergent, not an
  error (`commands` `identical_shadows`, skills identical-shadow
  handling). The bridge inherits the known caveat, not a fix for
  it: `commands` compares bodies alone, so a shadowed file may
  differ in description and the first directory's description is the
  one kept. The report says "identical" about files that were not,
  and the bridge must not present that report as a content match.
- **Directory order is precedence order, deterministic.** Explicit
  operator-named directories scan in the given order, entries sorted
  (both precedents), first-dir-wins within one scope. Cross-scope
  and cross-member collisions surface at preflight, before first
  use — the local-plugin lifecycle precedent, where "cross-member
  ID or contribution collisions fail before the first spawn", and
  activation rolls back rather than committing half a set.

## Surface: session only, listed without executing

`CommandSurface` (`command_registry.rs`) already distinguishes
`argv` from `session`. Contributed commands resolve on the session
surface only — never argv.

The reason is ordering: argv dispatch precedes the session's
project-trust and approval decisions, and repository content must
not steer process entry. The parity doc states the listing half of
the same rule as a requirement: "Resource discovery is read-only;
never execute project content just to list it." Dispatching a
project-dir asset from argv would do exactly that — execute
project content to *enter*. Session resolution happens after the
operator is in a session whose trust posture is decided, where the
expansion is one more user turn under the normal policy.

Further surface rules:

- Listing is discovery, not execution. Palette and help render
  contributed rows from metadata (owner, command, description)
  without expanding, importing, or running anything — the
  no-implicit-execution precedent, where resolution output is
  asserted "while a decoy executable asset sits undiscovered (wrong
  extension) and unexecuted". Every contributed row shows its owner
  prefix and its trust marker (see Trust).
- Resolution lives in the session layer (`run_slash` and whatever
  the bridge registers into it), so every session resolves
  identically — interactive or scripted. Argv never resolves a
  contributed command in any session kind.
- `/reload` does not re-discover commands in v0. The parity doc is
  explicit: "Any reload capability needs a lifecycle design, not an
  assumed ABI-v0 feature." The resolved set is fixed at session
  open (see Disable).

## Trust: provenance markers, never effect promises

`CommandTrust` (`command_registry.rs`) marks `Builtin`, `Project`,
or `Approval`, plus a `destructive` flag. Contributed commands are
never `Builtin`: that marker means "host-owned command with no
extra project-trust decision", and a contributed command is neither
host-owned nor decision-free.

The mapping, following the safety boundary the platform doc states
("Trust/destructive labels are explanatory" — they add visibility,
not a boundary):

- Every contributed row renders its owner prefix and a trust marker
  derived from its source kind (plugin / skill / asset scope). The
  marker describes provenance: who supplied this text. It promises
  no effect, because a data source cannot truthfully declare
  effects — the asset's body is prose the model will read, not a
  capability list.
- The host does not accept effect declarations from data sources.
  A contributed row claims no `destructive` semantics of its own;
  actual destruction is gated where it always was, at the
  tool/approval seam, when the expanded turn executes tools. A
  prompt that asks for something destructive meets the same
  approvals as the operator typing it by hand — which is exactly
  what it is.
- Skills are untrusted input (project `AGENTS.md`: skill files
  "load read-only and never execute"); prompt assets are likewise
  untrusted data. Discovery reads them as data under the existing
  bounds (64 KiB asset cap, bounded descriptions, capped reads),
  and malformed sources are reported per file without blinding the
  scan (both precedents).

## Disable: owner granularity, next session, no hot reload

Disable in v0 is at the owner granularity: the plugin's enable
state, the skill scope's presence, the asset directory's listing.
Disabling or removing the owner removes its commands from palette,
help, and resolution entirely. A disabled command resolves as
unknown (`Unknown` + suggestions) — not "present but refused",
because a refusal shape is a surface scripts could depend on, and
a disabled thing should leave no surface at all.

Lifecycle rules, all inherited from the local plugin lifecycle and
applied uniformly to every source:

- Enable/disable changes apply to the next session; there is no hot
  reload in v0. The resolved set is fixed at session open, so there
  is no in-flight question: a running session keeps resolving
  exactly what it opened with, and the next open re-discovers.
- The user allowlist authorizes plugin owners; project/session
  configuration cannot grant that user-layer permission. Asset and
  skill directories are explicit operator-named paths — no ambient
  search, no `$PATH`, no recursion beyond each contract's stated
  depth (one level for asset dirs; bounded recursion for skill
  roots, which skip dot directories and `node_modules`).
- Per-command disable (keeping the owner but silencing one command)
  is explicitly deferred. It needs its own state design — where the
  refusal lives, what it reports, how it composes with unknown-name
  suggestions — and this contract does not sketch it.

## ABI-v0 compatibility: no change assumed, none needed

Stated outright, because the parity row demands it:

- No new `ContributionKind` (`Tool`, `Provider`, `Hook` are the
  whole frozen set in `pluginapi/src/registry.rs`). No new
  wire method or notification. No manifest schema change. No
  framing, handshake, member-order, or frame-cap change.
- Contributed commands travel as files (assets, skills) and resolve
  host-side in the CLI session layer. The subprocess ABI never
  carries a command, so the frozen v0 wire bytes
  (`docs/design/plugin-abi-stability-v0.md`) are untouched by this
  contract and by any implementation under it.
- If a `Command` contribution kind is ever wanted, that is a new
  ABI item under the stability policy's additive rules (old peers
  must ignore it safely, pinned the way unknown methods are), with
  its own doc and its own conformance. This contract assumes none
  and needs none.

## Honest wiring status (as implemented, not as wished)

- `commands` parses, discovers, collides, and resolves — 5 unit
  plus 11 integration tests green (`cargo test -p commands`) —
  and no other crate depends on it. `cargo tree -p cli` shows
  `skills`, not `commands`; no `use eve_commands` exists
  outside its own crate. Its existence does not make template
  commands reachable. Bridging it to the session resolver, palette,
  and help is implementation work under this contract, not an
  assumed fact.
- `skills` is wired for tools (qualified `skill/<skill>/<tool>`
  catalog names through the `ToolCatalog` validator); skill prompt
  bodies as slash commands are not bridged either. Same contract,
  same later work.
- The registry, palette, and help today resolve builtins only.
  Unknown names fail closed with suggestions; unavailable surfaces
  name their guidance. That behavior is the floor the bridge keeps.

## Non-goals

- Remote registries, marketplaces, signed distribution, auto-update:
  excluded product-wide (platform doc); this contract adds nothing.
- Unifying the three name rules into one alphabet: a schema change
  in disguise. Each source keeps its rule; the bridge validates.
- Per-command disable, hot reload / `/reload` discovery, argv
  surface for contributed commands: deferred items with their own
  designs, each named above where the deferral bites.
- Dynamic registration (a running session learning a command from a
  subprocess message): no wire kind exists for it, and this
  contract creates none.

## Gates

This item adds no code gates — it is the design the gates will hang
from. The bridge item carries one fixture per rule section above:
qualified addressing with bare-name refusal, same-owner refusal
naming both sources, cross-owner coexistence, identical-shadow
dedupe, session-only resolution with argv refusal, owner-prefixed
rows with non-builtin trust markers, owner-granularity disable with
next-session semantics, and the negative gates (malformed sources
isolated, decoy executables undiscovered and unexecuted). Until
then, the standing `commands`, `skills`, registry, and
lifecycle suites are the evidence that the precedents cited here
still hold.
