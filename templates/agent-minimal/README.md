# agent-minimal template

The smallest honest Wisp project skeleton: project docs plus one asset of
each authoring kind, each in the format the shipped parsers accept.

```sh
cp -R templates/agent-minimal/. your-project/
cd your-project
wisp hooks list .
wisp schedules list .
wisp skills list .wisp-chat/skills
wisp chat
```

What ships:

- `AGENTS.md` — the project doc Wisp reads at session start.
- `.wisp-chat/agents/assistant.md` — a named worker brief.
- `.wisp-chat/skills/project-context/SKILL.md` — a skill manifest.
- `.wisp-chat/schedules/daily-summary.md` — a static schedule
  (`0 9 * * 1-5`, fired by the foreground `wisp schedules run`).
- `.wisp-chat/hooks/project-notes.md` — a hook declaration shipped
  `enabled: false`; enable it only when a loadout plugin contributes
  hook `project-notes` with class `advisory`.
- `.wisp-chat/memory/project.md` — a file-provider memory slot.

This template is validated offline by `crates/templates` and
`crates/cli/tests/agent_templates.rs`.
