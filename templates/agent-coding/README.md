# agent-coding template

A starter coding project for Wisp that exercises every shipped authoring
surface in the format the parsers accept.

```sh
cp -R templates/agent-coding/. your-project/
cd your-project
wisp hooks list .
wisp schedules list .
wisp skills list .wisp-chat/skills
wisp chat   # /agents lists coder, reviewer, researcher [specialist], and /tools shows the loaded connection and memory tools
```

What ships:

- `AGENTS.md` — project doc with the asset map and validation commands.
- `.wisp-chat/agents/coder.md` — a worker brief with an exact
  `@tools` allowlist.
- `.wisp-chat/agents/reviewer.md` — a review brief (the same shape
  `/init` scaffolds).
- `.wisp-chat/agents/researcher.md` — a declared `@specialist` that
  delegates through the optional `tool/agent` built-in (`tools.builtins = agent`).
- `.wisp-chat/skills/project-context/SKILL.md` — a skill manifest,
  named by the specialist's `skills` allowlist.
- `.wisp-chat/schedules/nightly-release-notes.md` — a static schedule
  fired by the foreground `wisp schedules run`.
- `.wisp-chat/hooks/turn-audit.md` — a hook declaration shipped
  `enabled: false`; enable it only when a loadout plugin contributes
  hook `turn-audit` with class `advisory`.
- `.wisp-chat/memory/project.md` — a file-provider memory slot.
- `.wisp-chat/connections/example.json` + `example.openapi.json` — an
  OpenAPI 3.0 connection with a local spec and the placeholder server
  `https://api.example.com/v1`. Replace the server and spec before use.

This template is validated offline by `crates/templates` and
`crates/cli/tests/agent_templates.rs`.
