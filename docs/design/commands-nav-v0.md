# Commands, prompt assets and session navigation v0 (EVE-35)

Declarative slash-commands (`/name args`) resolve to prompt-asset text.
Assets are data: discovery reads files, resolution substitutes text, and
nothing in this item executes plugins, shells, or models. Storage
invariants stay core-owned: listing scans through core's segment-header
readers, and resume reopens through the existing
`create_or_recover`/`AgentLoop::open` path — never hand-parsed bytes.

## Asset format (one file per command, `<name>.md`, ≤ 64 KiB)

```md
# review
> Review the working diff for correctness.
---
Look at {args} and report issues in priority order.
```

- Line 1 must be `# <name>` where `<name>` matches the file stem and
  the command-name rules (lowercase ASCII alnum + `-`, 1..=64 chars).
  Those name rules are a gate in their own right and are now measured
  (`asset_names_are_lowercase_ascii_alnum_or_dash_within_the_length_cap`):
  the length cap is **inclusive**, so a 64-character name is legal and 65
  is not, and each rejected character class is pinned separately because
  an allow-list and a deny-list fail on different inputs. This matters
  more than it looks — an operator who writes `Review.md` or
  `my_command.md` gets a silently malformed asset rather than a
  discovered one, and a file the scan skips is a file the operator
  believes is installed.
- Optional `> description` lines (each ≤ 256 **characters**, not bytes)
  follow; consecutive lines join with a newline, and the cap bounds each
  line rather than the whole description. The character count is the one
  an operator meets first — a description with an accent or a currency
  sign is longer in bytes than in characters, so a byte-counted cap
  would refuse text this rule permits. It is measured
  (`description_lines_are_capped_by_character_and_join_with_newlines`),
  along with the two details that ride on the same branch: a bare `>`
  with no space is not a description line and is refused rather than
  skipped, and a `>` line consumes exactly its marker and the one space,
  so `> no space` is a description whose text is `no space`.
- A `---` separator ends the header; the remainder is the prompt body.
- `{args}` in the body expands to the invocation's argument text
  (verbatim, no quoting or shell interpretation). Unknown `{...}`
  tokens are left literal — never an error, never executed.

  The expansion is **single-pass**, which the "verbatim" wording depends
  on and which is measured
  (`args_are_substituted_once_and_are_never_rescanned`). A token inside
  the *argument* is inserted and never re-expanded: `/echo {args}` yields
  `body[{args}]`, not something expanded twice. A loop-until-stable
  substitution would satisfy the body-side fixture — `{unknown}` and
  `{{args}}` both survive — while quietly re-expanding the caller's own
  text, which is the closest this path comes to interpreting its input.
  The same fixture pins the two boundary cases the one-line expansion
  also decides: an invocation with no arguments expands the token to
  nothing rather than failing, and the whitespace separating the name
  from the arguments is consumed while the arguments' own trailing
  whitespace is left as the caller wrote it.
- No frontmatter, no YAML, no includes, no directives: anything beyond
  the shape above is body text, not behavior.

## Discovery and collisions (`commands`)

`CommandIndex::discover(dirs)` takes explicit operator-named
directories only — no ambient search, no `$PATH`, no recursion into
nested dirs (one level: `<dir>/*.md`).

The one-level rule rests on two filters — the `.md` extension *and*
`is_file()` — and neither was tested, because every existing fixture
puts plain files directly in a scanned directory. Both are measured now
(`discovery_is_one_level_of_markdown_files_and_skips_the_rest_silently`),
as is the part an operator actually feels: a misplaced asset is skipped
**silently**. A directory called `dirnamed.md`, a command nested one
level down, and a stray `notes.txt` are all absent from the index *and*
absent from `malformed`, so a command that fails to appear in the
palette leaves no diagnostic behind. That silence is deliberate — the
tempting alternative, reporting every skipped entry, would let an
unrelated build directory beside the commands refuse the whole scan —
and a malformed `.md` file is still reported, so "silent" applies to
what is not an asset rather than to everything. Per file: oversize, bad name,
stem/name mismatch, missing separator, empty body → typed
`AssetError` naming the file and the reason.

The size cap is inclusive and had no fixture at all — `TooLarge` appeared
only in the display mapping, so a cap that is never approached is not
a cap. An asset of exactly 64 KiB is discovered; one byte more is
refused, and the refusal names the file, because an oversize asset is a
mistake by a person and "too large" with no path is not actionable
(`an_asset_is_legal_at_exactly_the_cap_and_refused_one_byte_over`). The
check lives in `discover` rather than in `parse_asset`, because the size
is known only once the file has been read — so a direct parse accepts
arbitrarily large text, which is the one thing to know before reading
this rule as a parser guarantee.

- Same name + identical **body** in two dirs → deduped (first dir
  wins, recorded as `shadowed_identical` — convergent, not an error).
  The comparison is on the body alone, so a shadowed file may differ in
  its description and the first directory's description is the one kept.
  That description is not retained anywhere else, and `identical_shadows`
  reports the pair as identical when the files were not — worth knowing
  before relying on the report to tell you two files match
  (`dedupe_compares_bodies_so_a_differing_description_is_shadowed_silently`,
  which also pins that a *body* difference with matching descriptions is
  still a collision naming both files).
- Same name + different body → `Collision` naming both files; the
  index keeps the first and reports every collision. There is no
  merge and no precedence magic beyond first-dir-wins.
- Resolution `resolve("/name rest")` requires the `/` prefix and a
  known name; unknown names and bare words are typed errors, never
  prefix-guessed. `apply` returns the expanded prompt string.

Discovery opens no subprocess and imports no plugin code: the
no-implicit-execution fixture asserts resolution output while a
decoy executable asset sits undiscovered (wrong extension) and
unexecuted.

## Session navigation (explicit resume/list flows)

- `resume` = reopen what exists: `AgentLoop::open` (or
  `LockedSegmentWriter::create_or_recover`) on an existing session
  dir replays first — provider polling never precedes persistence —
  and continues turn numbering (`next_turn`) with `parent` set to the
  recovered high-water mark. Restart navigation fixtures assert:
  run → drop → reopen reports the same `next_turn` continuation and
  the second run's first event parents onto the first run's tail.
- `list` = read-only core scan: `sessions_in_dir` reads segment
  headers only (no session lock, no quota ledger), returning distinct
  session ids in sorted order. Foreign/corrupt files are skipped with
  a count, never fatal, never interpreted. The CLI prints one id per
  line plus the skip count to stderr.
- CLI surface: `wisp list <segments-dir>` and
  `wisp resume --headless <root> <session-id>` (the latter reopens the
  existing session through the same scripted loop as `run` and fails
  when the session has no history — resuming nothing is an error, not
  a fresh session in disguise).

## Branch semantics (as implemented, not as wished)

Envelopes carry `branch: BranchId` plus `parent: Option<Sequence>`
(session-wide ancestry, absent at root). v0 enforcement is narrow and
explicit:

- The writer binds every appended event to the session it was opened
  with; cross-session events fail loudly (`replay_session_dir`
  rejects them rather than leaking across).
- `AgentLoop::open` binds one branch for the process lifetime; every
  event it journals carries that branch with `parent` chaining onto
  the previous sequence (recovered high-water at open, then the last
  ack). Replay returns session-wide sequence order across branches —
  branches are labels with ancestry, not isolated logs.
- There is no branch creation, deletion, or merge API in v0, and no
  validation that a branch's parents stay on-branch: a host may
  resume a session under a new branch id, in which case the new
  branch's root parents onto the old branch's tail (documented fork
  pattern, asserted by fixture). Anything stronger is a later item.

## Gates (no network, no paid calls)

Discovery/collision/malformed-asset fixtures, restart-navigation
fixtures (numbering + parentage across reopen), branch fork-pattern
fixture, no-implicit-execution fixture, CLI `list`/`resume` fixtures
over scripted sessions, plus the workspace-wide EVE-03 gates
(`fmt --check`, `check --workspace`, `clippy --workspace
--all-targets -- -D warnings`, `test --workspace`) and repeated
default-parallel runs.
