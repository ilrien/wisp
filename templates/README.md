# Starter templates

Plain directories to copy into your own workspace; nothing here is
published, downloaded, or executed by the repo.

## Agent / project templates

| Template | What it is | Validate after copying |
|---|---|---|
| [`agent-minimal`](agent-minimal/) | Project doc plus one asset of each kind: agent brief, skill, schedule, disabled hook declaration, memory slot | `wisp hooks list .`, `wisp schedules list .`, `wisp skills list .wisp-chat/skills` |
| [`agent-coding`](agent-coding/) | Coding starter: worker + reviewer + `@specialist` briefs, skill, schedule, disabled hook declaration, memory slot, OpenAPI connection with a local spec | same commands, plus `/agents` and `/tools` in `wisp chat` |
| [`agent-skill`](agent-skill/) | The official `wisp` skill manifest for coding agents working on a Wisp project | `wisp skills list <root after copying to .wisp-chat/skills/wisp>` |

Install the official skill into a project:

```sh
wisp skills install templates/agent-skill .wisp-chat/skills
```

Copy a project template:

```sh
cp -R templates/agent-minimal/. your-project/
```

## Plugin templates

| Template | Language |
|---|---|
| [`plugin-python`](plugin-python/) | Python (stdlib only) |
| [`plugin-rust`](plugin-rust/) | Rust (zero dependencies, builds offline) |
| [`plugin-typescript`](plugin-typescript/) | TypeScript/Node (built-ins only) |

Each plugin template carries its own `test.sh`. The whole set is gated
offline by `crates/templates` (`EVE-47`); the agent templates are gated
by `crates/templates/tests/agent_templates.rs` plus
`crates/cli/tests/agent_templates.rs`.
