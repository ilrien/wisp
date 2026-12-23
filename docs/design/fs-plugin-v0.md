//! Filesystem plugin contract (EVE-23): `wisp-fs` operations,
//! schemas, path/symlink/stale-edit semantics, and limits.

# Filesystem plugin v0 (`wisp-fs`)

First-party subprocess plugin over `pluginapi` v0. Speaks the
production framing/handshake/call protocol; params are strict JSON
objects with string/integer values only (bounded by the wire frame
cap; the plugin parses without third-party dependencies; `\b`/`\f`
escapes are accepted per JSON).

## Operations

| Method | Params | Effect | Bounds |
| --- | --- | --- | --- |
| `fs/read` | `path`, `offset?` (int, default 0), `limit?` (int, default 32768) | Returns the byte range as output | `limit ≤ 32768` (inclusive); `offset` in `0..=len`; output under the 64 KiB call cap |
| `fs/list` | `path` | Returns newline-joined entry names (sorted, no `.`/`..`) | ≤ 1024 entries, cap inclusive; names only, never recursive |
| `fs/write` | `path`, `content` | Creates or replaces the whole file | `content ≤ 65536` bytes; parent must exist; never creates parent dirs |
| `fs/edit` | `path`, `expected`, `replacement` | Replaces the single occurrence of `expected` | `expected` non-empty, exactly one occurrence or conflict; edited file and result both `≤ 65536` bytes; atomic via temp+rename |

`fs/write` and `fs/edit` share one byte cap, `MAX_WRITE_BYTES =
65536`, and it is **inclusive**: exactly 65536 bytes writes, empty
content is a legal zero-byte write, and one more is `-32013`. `fs/edit`
enforces that cap at three separate points, only two of which are
separately observable:

- the **edited result** over the cap is refused, so a unique, legal
  edit that grows the file past it does not succeed;
- the **file being edited** over the cap is refused, so a large file
  cannot be touched even by a one-byte edit — and that limit is
  `MAX_WRITE_BYTES`, not `fs/read`'s smaller window;
- the **replacement** over the cap is checked too, but it is dominated
  defence-in-depth: a replacement past the cap necessarily makes the
  result past the cap, so that check can never be the one that fires.

The first two, the inclusive write edge, and the empty-write case are
pinned by `write_and_edit_enforce_one_cap_at_three_separate_points`.

`fs/list`'s three edges are pinned by
`a_listing_is_sorted_inclusive_of_the_cap_and_never_recursive`:
exactly 1024 entries lists (the cap is inclusive, so 1025 is
`-32013`), entries come back sorted so two listings of one directory
compare equal, and a subdirectory appears only as a *name* — nothing
from inside it appears, and listing the subdirectory is a separate call
that is still one level deep. `list_overflow_stops_at_the_cap` covers
the rejecting side only.

The read window's three edges are drawn deliberately and are pinned by
`a_read_window_is_bounded_and_reports_which_bound_it_broke`: a
**negative** `offset`/`limit` is `-32602` malformed, not `-32013`
too-large, so "you asked for something impossible" stays distinct from
"this exceeds a bound"; `offset` in `0..=len` is legal and `offset ==
len` reads an empty window rather than failing; and `limit ==
32768` is accepted, the cap being inclusive. `limit: 0` is likewise
legal and reads nothing.

`fs/edit` is the exact-edit primitive: zero occurrences means the
file changed underneath the caller (stale edit → conflict error, no
write); more than one occurrence means ambiguous (no write — the
caller must narrow `expected`).

Whole-file `expected` is allowed but never required — and the wording is
worth disambiguating, because it reads two ways
(`an_empty_expected_is_malformed_and_overlapping_occurrences_conflict`).
What is optional is the *size* of the anchor, not its presence: supplying
the file's entire text as `expected` is a legal exact edit that replaces
the file, while omitting `expected` or passing it empty is `malformed`
and writes nothing. If empty meant "replace everything", a caller whose
anchor came up empty — a stale read, a failed search, an uninitialised
value — would silently overwrite the whole file and *succeed*, which for
a primitive whose purpose is exact editing is the worst available
outcome.

Ambiguity counts **overlapping** occurrences too. The scan advances one
byte past each hit, so `aa` occurs three times in `aaa` and the edit
refuses; advancing by the needle length instead finds one match, accepts
an ambiguous edit, and leaves a stray byte behind.

## Path scoping (not a sandbox)

- The plugin takes one absolute root argv. A `path` may be given
  either way: a relative path is joined onto the root, and an
  absolute path must already be inside it (outside is refused with
  the `-32011` hint that names the relative spelling). Both are
  reduced to a relative path under the root.
- On Linux, operations open relative to a held root directory with
  `openat2(RESOLVE_BENEATH | RESOLVE_NO_MAGICLINKS)` and perform
  writes/renames relative to the opened parent directory. This closes
  component-swap and symlink redirection races for the supported host.
  Other platforms retain the conservative path-based implementation
  and must not be described as race-free.
- Symlinks inside the root that resolve outside are refused, not
  followed. Non-UTF8 names are refused — **all-or-nothing, and as
  `-32015` (`io`), not `-32014`.** One undecodable entry fails the
  whole `fs/list` rather than being skipped, so a directory is
  listable only while every name in it decodes; the refusal is
  confined to listing and a sibling path still reads
  (`a_non_utf8_entry_name_refuses_the_whole_listing`).
- This is path scoping, **not a sandbox**: hardlink tricks and a
  hostile root owner remain out of scope. Never describe it as a
  sandbox or containment boundary.

## Errors (plugin `RpcError` codes)

| Code | Meaning |
| --- | --- |
| -32010 | `not-found`: path (or edit parent) missing |
| -32011 | `outside-root`: escapes the root after resolution |
| -32012 | `conflict`: stale (0 occurrences) or ambiguous (>1) edit |
| -32013 | `too-large`: over a bound above |
| -32014 | `not-a-file` / `not-a-dir`: wrong file type |
| -32015 | `io`: OS failure (permission, full disk, ...) with message |
| standard | `unknown_method`, malformed params, output cap (protocol) |

Every `-32010` carries a caller-supplied path, and the frame layer
rejects a message over 1024 bytes or holding `"`, `\`, or a byte
outside 32..=126 — so the path is folded into that alphabet and
capped at 400 characters before it is quoted
(`a_hostile_fs_path_still_answers_not_found`). Without both, a
directory named `qu"ote` and a legal 1600-byte nested path each
answered an uncorrelated `-32603` instead of `-32010`, losing the
code and the path together. A raw control byte never arrives: the
params parser refuses it as `-32602`, so a newline reaches the plugin
only as the `\n` escape, which decodes to the byte the frame cannot
carry. The `-32015 io` reply needs neither fold nor cap — it carries
a bare errno string, never a path.

## Approval shape

Catalog descriptors: `fs/read`, `fs/list`, `fs/write`, `fs/edit`
(all Tool). `path` required string everywhere; `offset`/`limit`
optional integers; `content`/`expected`/`replacement` required
strings. Hosts wire their own allow/ask/deny policy over these
names — denial happens before dispatch, so a denied write leaves
the file untouched (covered by test).
