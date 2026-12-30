# Project notes

Conventions for humans and agents working in this repo. Wisp reads
this file (and `CLAUDE.md`, if present) at session start; keep it
short and true.

## Build, test, verify

- Build: `<how to build>`
- Test: `<how to test>`
- Verify: `<the full gate before finishing>`

## Working agreements

- Read the file you are about to change before editing it.
- Cite file paths and line numbers in reviews and summaries.
- Never claim a check passed without the command output behind it.

## Project assets

| Asset | Location | List / validate |
|---|---|---|
| Agent briefs | `.wisp-chat/agents/*.md` | `/agents` in `wisp chat` |
| Skills | `.wisp-chat/skills/<name>/SKILL.md` | `wisp skills list .wisp-chat/skills` |
| Schedules | `.wisp-chat/schedules/*.md` | `wisp schedules list .`, `wisp schedules check <file>` |
| Hooks | `.wisp-chat/hooks/*.md` | `wisp hooks list .` |
| Memory slots | `.wisp-chat/memory/*.md` | session open (notice names a broken set) |
| Connections | `.wisp-chat/connections/*.json` | session open (notice names loaded/refused) |

See `.wisp-chat/skills/project-context/SKILL.md` and the official
`templates/agent-skill/SKILL.md` guidance.
