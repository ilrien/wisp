# agent-skill template

The official `wisp` skill manifest for coding agents working on a Wisp
project: where the authoring assets live, which shipped commands list
and validate them, and the honest limits (ambient authority, foreground
scheduler, project trust).

Install it into a project:

```sh
wisp skills install templates/agent-skill .wisp-chat/skills
wisp skills list .wisp-chat/skills
```

The manifest is validated offline by `crates/templates/tests/agent_templates.rs`
with the `skills` crate's own parser.
