# Skills interop v0 — Agent Skills standard, MCP SEP-2640, custom skills

Status: implemented contract slice (2026-12-30). Extends
[`skills-v0.md`](skills-v0.md), which remains the directory-scoped skills
data contract.

## Cited sources (read 2026-12-30)

- **Agent Skills specification** — `https://agentskills.io/specification`:
  `SKILL.md` "must contain YAML frontmatter followed by Markdown content";
  frontmatter fields `name` (required, max 64 characters, lowercase letters,
  numbers, and hyphens only, must not start or end with a hyphen, must not
  contain consecutive hyphens, must match the parent directory name),
  `description` (required, max 1024 characters, non-empty), `license`
  (optional), `compatibility` (optional, max 500 characters),
  `metadata` (optional map from string keys to string values), and
  `allowed-tools` (optional experimental space-separated string of
  pre-approved tools). Optional directories: `scripts/`, `references/`,
  `assets/`.
- **MCP SEP-2640: Skills Extension** — Final, PR #2640,
  `https://modelcontextprotocol.io/seps/2640-skills-extension`, and the
  extension overview `https://modelcontextprotocol.io/extensions/skills/overview`.
  Extension identifier `io.modelcontextprotocol/skills`, declared in server
  capabilities alongside `resources`; `skills/list` enumerates entries
  `{uri, frontmatter, resources: [{uri, digest, size}] | "dynamic"}` with
  `nextCursor` pagination; `skills/get` returns one entry by URI;
  `resources/read` retrieves skill files; a host verifies each file's raw
  byte size and SHA-256 digest against the retained manifest before use.
- **eve skills docs** — `https://eve.dev/docs/skills`: "Skills follow the
  Agent Skills standard, so a skill written for another Agent Skills client
  works as-is"; "eve ignores other frontmatter". Also describes the
  experimental custom skills extension that "stores versioned skills per
  person and per channel, and serves them as dynamic skills".

## Interop proof definition

**A skill written for another Agent Skills client loads unchanged in wisp.**
No conversion step, no wisp-only frontmatter, and no edit to `SKILL.md` or
its supporting resources is required.

The canonical fixture is the specification's own `pdf-processing` example at
`crates/skills/tests/fixtures/agent-skills/pdf-processing/` (`name`,
`description`, `license: Apache-2.0`, a `metadata` map, plus `scripts/`
and `references/` resources). `crates/skills/tests/agent_skills.rs` loads it
with `parse_skill_dir`, discovers it through `SkillCatalog::discover`, and
installs it unchanged through `SkillInstaller::install_local`.

## Standard frontmatter fields: what wisp honours and ignores

| Field | Standard | Wisp behavior |
|---|---|---|
| `name` | required, 1–64 chars, `a-z0-9-`, no leading/trailing hyphen, no `--` | **required** and validated by `validate_skill_name`; the catalog identity |
| `description` | required, 1–1024 chars, non-empty | **required**, 1–1024 bytes, one line. A folded scalar (`>` / `>-`) is joined into one line; a literal scalar with embedded newlines is refused |
| `license` | optional | **tolerated, ignored**: retained only as bounded frontmatter input, no behavior |
| `compatibility` | optional, max 500 chars | **tolerated, ignored**: wisp never enforces or certifies compatibility |
| `metadata` | optional map string→string | **tolerated, ignored**: an indented block is accepted as bounded input |
| `allowed-tools` | optional experimental space-separated string | **honoured as metadata only**: parsed into `SkillManifest::allowed_tools` (space- or comma-separated tokens). It grants no approval, adds no executor, and does not import host tools |
| any other top-level field | ignored for forward compatibility | **tolerated, ignored** as bounded input (for example eve's `deferred: true` or `user-invocable: false`) |
| wisp fields `tools`, `run` | not standard | wisp's own extensions for declaring skill tools; other Agent Skills clients ignore unknown fields |

### Parser tolerance and refusals

- YAML block scalars `|`, `|-`, `|+`, `>`, `>-`, `>+` are accepted;
  folded scalars join indented lines with spaces.
- `allowed-tools` accepts the standard's space-separated form and wisp's
  comma-separated form (and lines starting with `- `).
- Unknown top-level fields across standard fields are tolerated, not refused.
- Field names must still match wisp's manifest grammar (lowercase ASCII
  letters, digits, `-`, `_`); a key outside that grammar, a duplicate key,
  a missing closing `---`, a missing/empty `name` or `description`, an
  invalid name, an empty instruction body, non-UTF-8 content, an oversized
  `SKILL.md` (past 64 KiB) or frontmatter (past 16 KiB), and a symlinked or
  non-regular `SKILL.md` are refused with the path and reason. A malformed
  skill remains isolated from valid neighbours in discovery.
- The choices are pinned by `standard_optional_and_unknown_fields_are_tolerated`
  and `malformed_agent_skills_are_refused_without_hiding_valid_ones`.

### Stated divergences from the standard

- **Parent-directory match is not enforced.** Wisp keys a skill by its
  frontmatter `name`. Extension mounts rename a skill to `<ext>-<skill>`
  while its `SKILL.md` keeps the original `name`, and wisp's own
  `templates/agent-skill` directory does not match its name. A
  standard-compliant directory (`<name>/SKILL.md`) still loads unchanged.
- **No flat markdown skills.** Eve's `agent/skills/<name>.md` shorthand and
  `defineSkill` are not Agent Skills standard forms and are not shipped.
- **Wisp tools are an extension.** A standard skill with only standard fields
  has instructions and no wisp tools; it loads as instructions in the skill
  catalog (reachable through `eve__search` / `eve__skill`).

## MCP skill discovery (SEP-2640)

### Server shape

A server declares the extension in its capabilities alongside `resources`:

```json
{
  "capabilities": {
    "resources": {},
    "extensions": {
      "io.modelcontextprotocol/skills": {}
    }
  }
}
```

`skills/list` returns entries whose `uri` addresses `SKILL.md`, whose
`frontmatter` carries verbatim `name` and `description`, and whose
`resources` manifest lists every file with a `sha256:<hex>` digest and byte
size (or `"dynamic"`); `skills/get` answers one entry by URI; skill files
are read with `resources/read`.

### What wisp ships

- `mcps::ServerCaps` gains `skills`, true only when the server declares
  both `resources` and the `io.modelcontextprotocol/skills` extension.
- `McpClient::list_skills()` calls `skills/list`, follows `nextCursor`
  pages (at most 16 pages and 256 valid entries), and returns metadata only:
  it never fetches a file while listing.
- `McpClient::get_skill(uri)` calls `skills/get`.
- `McpClient::read_skill_file(skill, uri)` refuses a URI absent from the
  manifest before any request, refuses a dynamic manifest in v0, reads via
  `resources/read`, and verifies the raw byte size and SHA-256 digest
  against the retained manifest before returning text. The in-crate SHA-256
  implementation in `crates/mcps/src/sha256.rs` keeps the locked build free
  of new crates and is pinned to NIST vectors.
- `wisp mcp probe` reports `skills=1` and prints each listed
  `skill <uri> — <description>`; the probe lists metadata only and never
  reads instructions.
- Loopback coverage: the stdio fixture server (`crates/mcps/src/bin/fixture-mcp.rs`,
  modes `skills` and `skills-tampered`) drives tests in
  `crates/mcps/tests/mcp.rs` for detection, listing, `skills/get`, verified
  reads, manifest-outside refusal, and digest mismatch; the CLI probe test
  lives in `crates/cli/tests/mcp.rs`.

### Not shipped / honest limits

- **Protocol version.** Wisp's MCP client still negotiates the existing
  `2025-03-26` protocol version exactly and refuses a different echoed
  version. SEP-2640 examples use `2026-07-28` or later; wisp implements the
  methods and payload shapes but a server that answers only a newer protocol
  version is not yet negotiable. That negotiation change remains.
- **No session mount.** MCP-served skills are not added to the session skill
  catalog, `wisp skills list`, `eve__search`, or `eve__skill`. Discovery
  and verified retrieval are client and probe surfaces only; no remote skill
  content enters a turn.
- **No approval binding or refresh loop.** Persisting approval against the
  manifest's URI/digest set, refreshing entries with `skills/get`, and
  revoking approval on manifest change are not shipped.
- **No `resources/directory/read`** (`directoryRead`), no `ttlMs` /
  `cacheScope` caching, and no non-text (`blob`) skill resources.
- **Dynamic manifests are listable but not readable** in v0 (there is no
  digest manifest to verify).

## Custom-skills extension surface

What already ships: project extension bundles
(`docs/design/extensions-v0.md`) contribute skill directories from
`.wisp-chat/extensions/<name>/skills/<skill>/SKILL.md`, mounted as
`<name>-<skill>` into the session catalog with the normal discovery,
collision refusal, trust gate, approval, and ambient-authority bounds.
Standard Agent Skills fields inside an extension skill load through the same
parser (with the extension's own name-prefix rule). `wisp extension list`
reports the prefixed skill names.

What remains: eve's experimental custom-skills extension stores versioned
skills per person and per channel and serves them as dynamic skills. Wisp
has no hosted per-person or per-channel skill store, no `defineSkill` /
`defineDynamic` authored-skill runtime, and no user-skill authoring command;
extension skills are static project-local directories. Building a
per-principal versioned store would need the session's auth/principal
surface and durable per-user storage, neither of which ships, so it stays an
open gap rather than a claimed feature.
