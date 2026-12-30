# Project notes

Conventions for humans and agents working in this repo. Wisp reads
this file (and `CLAUDE.md`, if present) at session start; keep it
short and true.

## Build, test, verify

- Build: `<how to build>`
- Test: `<how to test>`
- Verify: `<the full gate before finishing>`

## Project assets

- Agent briefs: `.wisp-chat/agents/`
- Skills: `.wisp-chat/skills/<name>/SKILL.md`
- Schedules: `.wisp-chat/schedules/`
- Hooks: `.wisp-chat/hooks/`
- Memory slots: `.wisp-chat/memory/`
- Connections: `.wisp-chat/connections/`

List and validate them with `wisp hooks list`, `wisp schedules list`,
`wisp skills list`, and `/agents` inside `wisp chat`.
