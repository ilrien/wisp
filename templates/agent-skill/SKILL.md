---
name: wisp
description: Author a Wisp project — agents, skills, schedules, hooks, memory slots, connections, and extensions — using the shipped parsers, commands, and honest limits.
---

# Authoring a Wisp project

Wisp is an offline-first coding harness. Project assets are plain files
in the repository; Wisp reads them at session start under the project's
trust decision. All of them are data: briefs are prompts, skills are
instructions, schedules are messages, hook declarations bind plugin
hooks, connections are OpenAPI declarations, memory slots configure a
provider. None is compiled or evaluated as code.

## Where assets live

| Asset | Path | Format |
|---|---|---|
| Project doc | `AGENTS.md` (also `CLAUDE.md`, `WISP.md`) | markdown, read at session start |
| Named agent brief | `.wisp-chat/agents/<name>.md` | `# name`, `> description`, optional `> @tools: [...]`, `---`, body |
| Subagent specialist | `.wisp-chat/agents/<name>.md` | `# name`, `> @specialist: {"description": "..."}`, `---`, instructions |
| Skill | `.wisp-chat/skills/<skill>/SKILL.md` | `---` frontmatter (`name`, `description`), body instructions |
| Static schedule | `.wisp-chat/schedules/<name>.md` | `---` frontmatter (`name`, `cron`, optional `description`/`enabled`), body message |
| Hook declaration | `.wisp-chat/hooks/<name>.md` | `---` frontmatter (`name`, `class` `advisory`/`observer`, `events`, optional `channel`/`description`/`enabled`), notes body |
| Memory slot | `.wisp-chat/memory/<name>.md` | `---` frontmatter (`name`, `provider`, optional `scope`/`description`/`namespace`/`supersede`), notes body |
| OpenAPI connection | `.wisp-chat/connections/<name>.json` | strict JSON with `description` and `spec_path` or `spec_url` |
| Extension bundle | `.wisp-chat/extensions/<name>/extension.md` | manifest plus `hooks/`, `skills/`, `agents/`, `schedules/`, `connections/`, `instructions.md` |

Agent briefs and specialists follow the `commands` asset grammar: the
first line is `# <name>` matching the file stem, description lines start
with `> `, and a `---` line separates the body. Names are lowercase
ASCII alphanumerics and `-`. Specialist declarations require
`description`, allow `model` (`<provider>/<model>`), `tools`, and
`skills`, and refuse unknown fields or a second `@specialist:`.

Connection declarations are JSON only: `spec_path` must stay inside the
project root, `spec_url` must be `https://` (loopback `http://`), and
the spec must be OpenAPI 3.0.x/3.1.x JSON. No literal credentials go in
a file; `auth` names an environment variable read at call time.

## Commands that list and validate

Run these from the project root:

```sh
wisp hooks list [project-dir] [--json]
wisp schedules list [project-dir] [--json]
wisp schedules check <schedule-file> [--count <n>]
wisp skills list [skill-root]                 # default .wisp-chat/skills
wisp skills install <local-dir> [skill-root]  # copies a skill directory
wisp extension list [project-dir] [--json]
wisp extension init <name> [project-dir]
wisp doctor                                   # install and config checks, offline
```

Inside `wisp chat`, `/agents` lists project agents and marks invalid or
duplicate ones with its reason, `/tools` lists the live catalog, `/docs`
lists project docs, and `/trust` shows or changes the project trust
decision. Memory slots and connections have no dedicated list verb: they
load at session open, and a refusal prints a visible notice
(`memory slots disabled: ...`, `connection "<name>": ...`).

Templates that are known to pass these parsers live under `templates/`:
`agent-minimal`, `agent-coding`, and this `agent-skill` manifest.

## Honest limits

- **Ambient user authority.** Agents, hooks, and skills run with the
  operator's OS user authority. Nothing here is a sandbox, filesystem
  confinement, or network policy. Skill tools with a `run` script execute
  locally; hook declarations only bind hook contributions that a loaded
  plugin already provides.
- **Trust gate.** A project marked `never` loads no project docs, agents,
  skills, hooks, declarations, memory slots, connections, or extensions.
  Undecided and `always` load them. Use `/trust always` in a project you
  own.
- **Hooks.** A hook file's `name` and `class` must equal a registered
  hook contribution in the active loadout; a mismatch refuses chain
  build. `class: permission` is refused in files — permission hooks stay
  in user config. Disabled declarations (`enabled: false`) are listed
  and validated but never enter a chain.
- **Schedules.** Scheduling is foreground only: `wisp schedules run`
  blocks and fires due schedules into a session; it is not a hosted or
  distributed cron service.
- **Memory.** Built-in `file` provider only; one operator project scope
  (`scope: project`), no tenant isolation or hosted memory. Recalled
  content is untrusted user-role data, never system instructions.
- **Extensions.** Project-local directories only; there is no registry,
  download, npm install, or executable extension payload. Assets mount
  under `<name>__` (skills `<name>-`) and a prefixed collision refuses.
- **Connections.** OpenAPI JSON only (no YAML, no Swagger 2.0), bounded
  operations, no OAuth in v0, no response mapping or pagination parity.
