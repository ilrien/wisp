# Extensions mount v0 — project-local asset bundles

Status: implemented contract (Phase 3 parity slice, `/root/dev/projects/wisp`
extension mount). Cited eve docs read 2026-12-29 from
`https://eve.dev/docs/extensions`: an extension is a package of tools,
channels, connections, skills, schedules, subagents, instruction fragments,
and hooks, mounted under a prefix (e.g. `crm__`) so names come from paths
and cannot collide with the agent's own. Wisp has no npm and no package
registry, so an extension is a **project-local directory**, never a
downloaded package: no install, no lockfile, no network fetch.

## What an extension is

`.wisp-chat/extensions/<name>/` is one extension bundle. The directory name
is the extension name and must equal the manifest's `name`. Extension names
use lowercase ASCII letters, digits, and `-`, 1..=24 bytes (`[a-z0-9-]`,
no leading or trailing ambiguity is enforced beyond that grammar). At most
32 extension directories are read.

The required manifest is `extension.md` in the bundle root with the repo's
`---` frontmatter convention:

```markdown
---
name: crm
description: CRM connections, skills, and hooks for this project
---

Operator notes. The body is data and is never executed.
```

Both `name` and `description` are required (description 1..=1024 bytes,
one line); unknown or duplicate fields refuse the manifest. A missing,
oversized (past 16 KiB), non-UTF-8, or mismatched manifest is a **named
error** (`extension .wisp-chat/extensions/crm: ...`), never a silent skip.

Recognized asset paths under `.wisp-chat/extensions/<name>/`:

| Path | Kind | Mounted as |
|---|---|---|
| `hooks/*.md` | hook declarations (`hooks-v1.md`) | `HookDeclaration` named `<name>__<hook>` |
| `skills/<skill>/SKILL.md` | skill directories (`skills` crate) | skill catalog entry named `<name>-<skill>` |
| `agents/*.md` | agent briefs and `> @remote:` declarations | `AgentDef` named `<name>__<agent>` |
| `schedules/*.md` | static schedule files (`schedules-v0.md`) | `Schedule` named `<name>__<schedule>` |
| `connections/*.json` | OpenAPI connection declarations (`openapi-connections-v0.md`) | connection named `<name>__<connection>` (tools `<name>__<connection>__<op>`) |
| `instructions.md` | instruction fragment | project doc `doc name="<name>__instructions"` |
| anything else | ignored | not read, not executed, not mounted |

The skills namespace uses `<name>-` instead of `<name>__` because a skill
name's grammar (`skills` crate `validate_skill_name`) accepts only
lowercase alphanumeric segments separated by single `-`; a `__` skill name
is refused by the skill contract itself. Every other kind uses the
double-underscore prefix.

## Mount point and collision rule

Extensions mount at session open, from the same configuration the project's
own assets load from, into the same asset sets:

- hooks compose after the project's declared hooks and after user-config
  subscriptions, in sorted extension/file order (`HookChain::build_composed`
  receives the prefixed declarations unchanged);
- skills join the session's catalog at `refresh_skills`;
- agents join the session's `AgentIndex` (`/agents` lists them);
- schedules join the static schedule discovery (`wisp schedules list`,
  `wisp schedule` dynamics collision checks);
- connections join `connections::build_runtime` (`<name>__<connection>` and
  its tools stay namespaced by the connection namespace);
- `instructions.md` joins the project docs (the provider-bound
  `<project-docs>` prefix, under `doc name="<ext>__instructions"`).

The mount is a **refusal-first** rule: a prefixed name that collides with a
project asset's own name (project hook, skill, agent, schedule, connection,
or existing tool name) is refused with a named error naming the extension,
the asset kind, the prefixed name, and the colliding project path —
`extension "crm" hook "crm__audit" collides with ...`. A colliding asset
is never silently shadowed, merged, or dropped. An invalid manifest or an
invalid asset inside an extension is likewise a named error; an invalid
asset refuses session open where hooks/schedules already refuse, and the
read-only list surfaces report it as `invalid` without exiting 0 on a
clean set.

## Trust gate

Extension bundles are project resources, so the existing project trust
rule applies exactly as it does to `.wisp-chat/hooks/`,
`.wisp-chat/agents/`, `.wisp-chat/skills/`, `.wisp-chat/connections/`, and
project docs:

- `trust = never`: no extension asset loads. If extensions exist, session
  open prints one stderr notice —
  `extensions: project extensions skipped: project untrusted (/trust always
  to load them)` — and `[extensions]` never load silently.
- `trust = always`, or undecided/unchecked: extensions mount, the same
  standing the existing project assets use.

Extension assets are data: hook declarations bind existing plugin hook
contributions, skill files are instructions, agent briefs are prompts,
schedules are messages, connections are OpenAPI declarations, instruction
fragments are context. None of them is compiled or evaluated as code.

## Operator surfaces

```
wisp extension list [project-dir] [--json]
wisp extension init <name> [project-dir]
```

- **`list`** is read-only: it scans `.wisp-chat/extensions/`, parses each
  manifest, and prints the extension name, description, path, and the
  prefixed asset names it would mount (hooks, skills, agents, schedules,
  connections, instructions). Missing directories are empty; invalid
  directories are reported as `invalid extension ...` and exit `1` so a
  script can tell a clean inventory from a broken one. It starts no session,
  spawns no plugin, and writes nothing.
- **`init`** scaffolds `<project>/.wisp-chat/extensions/<name>/extension.md`
  and its asset subdirectories (`hooks/`, `skills/`, `agents/`,
  `schedules/`, `connections/`) with `create_new` (O_EXCL) semantics: an
  existing path is refused, never overwritten. It validates the name with
  the same grammar the mount uses.

## Explicitly not shipped

- **No npm, no monorepo workspace, no install/fetch command.** Wisp is
  offline-first and has no registry or package distribution; an extension
  is a directory in the project tree, copied or authored in place.
- **No marketplace, no registry index, no remote extension resolution.**
  Standing non-goal for the harness.
- **No executable extension payload.** Wisp tools and channels are
  subprocess plugins loaded through the plugin loadout; an extension bundle
  cannot declare, embed, or install a plugin binary, tool handler, or
  channel adapter. Those stay plugin-layer assets under user-config
  control, never project data.
- **No bundled `eve-code` / `eve-git` equivalent.** No stock extension is
  installed by this slice; `wisp extension init` creates an empty bundle
  scaffold for the operator to fill.
- **No nested extensions.** A directory under an extension's own tree is
  an asset of that extension, not another mounted extension.

## Honest limits

- **Ambient authority.** Every extension asset runs with the operator's
  ambient authority like every other project asset; nothing here sandboxes,
  confines, or certifies extension content (see `safety-yolo-v0.md`). A
  connection declaration still reaches its declared endpoint through the
  existing HTTP path; a hook still executes its plugin subprocess.
- **Approval paths are unchanged.** Extension-prefixed tools (connection
  tools, remote-agent tools, skill tools) go through the same catalog,
  approval gate, and policy rules as project-declared assets. Mounting adds
  names, not authority.
- **Prefixes do not create isolation.** `crm__audit` is just a name; a
  hook plugin must commit the prefixed contribution for the declaration to
  resolve (preflight refuses otherwise, as with any declaration).
- **One layer.** No dependency/version resolution between extensions; no
  ordering guarantees beyond sorted extension-name and file-name order.
