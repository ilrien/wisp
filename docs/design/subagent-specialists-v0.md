# Declared subagent specialists and the delegation tool (v0)

Status: implemented for P2.12 subagent parity. The reference is
<https://eve.dev/docs/subagents>: declared specialists live under
`agent/subagents/<name>/` with a `description` and `model`, inherit
nothing from the root, and obey one rule worth quoting verbatim —
"Delegation isn't an approval boundary: protect sensitive tools with
`approval`, connection approval, or route and session authorization
wherever they can be called."

Wisp keeps its markdown-asset authoring convention instead of a
TypeScript directory tree: a specialist is a header directive in the
same `.wisp-chat/agents/<name>.md` file that already declares a named
worker brief and a remote agent. Delegation reuses the journaled
handoff coordinator and the supervised worker path
(`crates/subagents`, `fanoutlib`) rather than introducing a second
runner.

## Declaration

```markdown
# researcher
> @specialist: {"description": "Investigate ambiguous questions before the parent responds.", "model": "anthropic/claude-sonnet-4-5", "tools": ["tool/search", "tool/edit"], "skills": ["pdf"]}
---
You are a careful researcher. Cite files and line numbers.
```

- The file stem names the specialist (lowercased, same
  `[a-z0-9-_]{1,32}` rule as turn-marker agent names). Two declarations
  that resolve to the same case-insensitive name are a duplicate
  declaration and are refused with the reason named rather than
  silently shadowed.
- `description` is required: a nonempty single-line string of at most
  512 bytes. Missing or empty is refused with the reason named.
- `model` is optional, exactly `<provider>/<model>`. The provider name
  is normalized through the credential table and the model id is
  validated as a model id; anything else is refused.
- `tools` is optional: a JSON array of unique exact catalog tool names
  (the same validation as the existing `@tools:` header). Declaring it
  is the specialist's own allowlist; `[]` disables tools for the child.
  Omitting it means the child gets a fresh session's default catalog,
  never the parent's active agent selection or its runtime tool set.
- `skills` is optional: a JSON array of unique skill names. When
  declared, the child's discovered skill catalog is restricted to the
  listed skills; a declared skill the child cannot discover refuses
  the delegation.
- The body after `---` is the specialist's own instructions, capped at
  `MAX_AGENT_BRIEF_BYTES` (8 KiB). It is prepended as the child turn's
  first system message, never the parent's brief. The shared markdown
  asset parser requires a non-empty body, so v0 has no
  instructions-less specialist: an empty body is a malformed asset.
- Unknown fields, duplicate JSON keys, wrong JSON types, a second
  `@specialist:` header, a file that also declares `@remote:` or
  `@tools:`, and an over-cap or unknown-named declaration are kept
  listed with their reason and never callable or selectable.
- A specialist asset is listed by `/agents` as `[specialist]`; it is a
  delegation target, not a session turn brief, and `/agents <name>`
  refuses it.

## The delegation tool

`tool/agent` is an optional built-in, enabled only by the user-config
`tools.builtins = agent` entry, following the existing optional-builtin
catalog convention. Its arguments are one JSON object:

```json
{"agent": "researcher", "task": "Summarize how handoff journals settle."}
```

It runs through the ordinary catalog, hard-deny, approval, hook, and
journal path as every host tool: the parent's approval policy (and any
approval shape/rule naming `tool/agent`) decides whether the delegation
starts at all. The parse refuses unknown fields, duplicate keys, an
unknown or non-specialist agent name, an empty task, and a task over
the handoff input cap.

The tool then delegates through the existing supervised fan-out path
with one worker, launched as `wisp worker --agent <specialist>`:

1. The specialist is discovered and validated from the project's agent
   index before anything is spawned.
2. The per-session concurrent-child bound (4) is checked; a delegation
   that would exceed it is refused before any journal write.
3. `fanoutlib` journals the `Spawned` handoff request in the parent's
   `<root>/handoffs` journal, writes `ChildStarted` in the child's
   separate journal, and starts the child in its own session root with
   a `FreshContext` carrying only the task.
4. The child session re-validates the specialist, applies its own
   instructions and tool allowlist (and model, when declared), and
   serves the bounded turn. The coordinator counts output bytes,
   turns, tool calls, and events under `HandoffBudget::default()`
   (8 turns, 16 tool calls, 128 events, 16 KiB output, 64 KiB input)
   and writes exactly one terminal (`ChildCompleted` or `Failed`).
5. The tool reads the terminal from the child journal and returns one
   JSON object `{"agent", "child", "output"}`. A child that failed,
   died, or never started is recorded as its failure terminal and
   reported as a failed tool call naming the child and reason.

The nesting depth cap (`MAX_HANDOFF_DEPTH`) still applies: a child
that delegates again is refused past depth 4.

## What the child gets

| What | Parent | Declared specialist child |
| --- | --- | --- |
| Context | Its own transcript | `FreshContext` task only; no parent transcript |
| Session | Parent session | Own session root and own journal |
| Instructions | Parent system prompt and brief | Its own `@specialist` body, or none |
| Tools | Parent catalog and policy | Its own exact allowlist, else fresh default catalog |
| Model | Parent model | Its declared `<provider>/<model>`, else fresh default |
| Skills | Parent discovered skills | Its declared skills, else fresh default catalog |
| Sandbox | Operator workspace | Same ambient authority, same workspace |
| Approvals | Parent policy | Child policy path; no approval forwarding |
| Channels / schedules | Root only | Not available to a child |

"Nothing inherited from the root" holds for what the child is given:
the child is opened as a fresh session with its own brief, allowlist,
and context, and no parent conversation, agent selection, or tool
allowlist is copied into it. The child process is still an ordinary
`wisp worker` subprocess under the operator's ambient user authority
and the same project configuration as any fresh session — that is an
authority model, not a sandbox.

## Delegation is not an approval boundary

A parent approving `tool/agent` authorizes starting a child, nothing
more. The child runs with the operator's ambient authority: its own
tools pass through its own catalog, hard-deny, hook, and approval path
in the child session, and no parent approval is forwarded into it. An
operator who needs a sensitive tool gated must gate it in the policy
that applies where the child runs (user config approval shapes are
read by the child session too); model behavior alone is not a control.
The child's result returns to the parent as ordinary tool output and
enters the parent's journal as such.

## Not shipped

- No per-specialist sandbox, filesystem isolation, or separate network
  policy: the child is a subprocess with ambient user authority.
- No per-specialist connections, hooks, extensions, schedules, or
  channels; `@specialist` carries description, model, tools, skills,
  and instructions only.
- No `taskId` resume of an earlier child, no mid-run child messaging
  or cancellation tool, and no deferred/`tool: false` visibility;
  each delegation is one bounded turn.
- No `agent` root-copy built-in tool and no nested declaration tree:
  a child may delegate again only when `tools.builtins = agent` also
  reaches it, still under the depth cap.
- No dynamic capabilities, workspace peers, or remote-agent
  declarations inside a specialist declaration.

## Where the proof lives

- declaration parsing and validation: `crates/cli/src/agents.rs` tests
  (missing description, bad model, unknown field, duplicate header,
  duplicate names, tool/skill allowlist validation, over-cap body);
- tool catalog gating: `crates/cli/src/authority.rs` and
  `crates/config/src/lib.rs` tests (`tools.builtins = agent` enables
  `tool/agent` only when set);
- delegation execution and journal facts: `crates/cli/src/agent_tool.rs`
  tests plus `crates/cli/tests/agent_delegation.rs` against the real
  binary (child session opened, `Spawned` request and one terminal
  journaled, result returned, failure recorded and reported, concurrent
  child bound refused);
- child tool scope: the specialist allowlist is the child's advertised
  tool set, nothing from the parent root (`crates/cli/src/session.rs`
  test `a_delegated_specialist_advertises_exactly_its_own_allowlist`);
- approval gate: the delegation tool is cataloged and gated like every
  host tool; the authority matrix test pins the catalog entry behind
  `tools.builtins`.
