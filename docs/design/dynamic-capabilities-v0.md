# Dynamic capabilities v0 — the declarative per-call resolution rule

Status: implemented contract (eve.dev parity, Phase 4.7 slice). Additive over
the session turn loop in `crates/cli/src/session.rs` and the durable journal
in `crates/looplib`. Eve's `defineDynamic(fn)` resolves model, tools, skills,
and instructions at runtime before every ordinary model call. The **owner
decision (2026-12-30)** is the Rust-native shape, the same posture as
[`code-mode-v0.md`](code-mode-v0.md): no JavaScript runtime, no authored
functions, no embedded interpreter — a host-evaluated declarative rule with
its own small grammar, offline-testable, with every decision journaled.

## Claim

A project may declare dynamic capability rules as markdown assets under
`.wisp-chat/dynamics/*.md`. Before an ordinary model call on a submitted
turn, the host evaluates the enabled rules against a closed set of named
inputs and, on the first match, applies that rule's declared targets to the
call: a model override, tool allow/deny changes to the advertised set, a
skill allowlist, and an instruction fragment. A rule that matches but whose
target cannot be validated fails closed — the session is unchanged and the
reason is journaled. Each evaluated decision writes one durable
`eve/dynamic-resolution-v0` fact naming the rule and the choice. With no
declarations present, turns are byte-for-byte unchanged.

## Declaration form and discovery

A declaration is a markdown file under the project's `.wisp-chat/dynamics/`
directory, following the repo's frontmatter convention (`---` delimited
`key: value` lines, as schedules, skills, commands, agents, and hooks use):

```markdown
---
name: long-turn-fast-model
priority: 10
when: turn.bytes >= 120 ; model.provider == mock
model: mock/mock-model-2
tools_deny: tool/shell
skills: release-notes
instructions: Prefer short, concrete answers for long requests.
description: Route long mock turns to the fast model without the shell
---

Operator notes only; this prose is never executed.
```

### Discovery rules

1. `.wisp-chat/dynamics/` under the project root. A missing directory is an
   empty rule set, not an error.
2. Every regular file whose name ends in `.md` is a candidate. A directory,
   a symlink, a hidden file (leading `.`), and any other extension are not
   discovered.
3. Files are read in sorted path order. Discovery collects valid rules and
   invalid files; an invalid file never partially applies.
4. Two files declaring the same `name` is a discovery error naming the rule
   and both paths; neither enters the rule set.
5. Frontmatter grammar mirrors the hooks/schedules assets: `key: value`
   lines between a leading `---` line and a closing line that is exactly
   `---`; blank lines and `#` comment lines are ignored; duplicate keys,
   unknown fields, a line without `:`, invalid field names, and unterminated
   quotes are refused; single- and double-quoted scalar values are unquoted
   with backslash/`''` escapes; CRLF is normalised to LF.
6. Body: operator notes, bounded at 8192 bytes. It is never parsed as code
   and never affects resolution.
7. Project trust `never` skips loading declared rules (like declared hooks
   and skills): the rule set is empty and no fact is written.

The file name is a convention only: the declared `name` is the identity.

### Fields

| field | required | rule |
| --- | --- | --- |
| `name` | yes | 1..=64 bytes of `[A-Za-z0-9._-]`; unique in the project |
| `when` | yes | `*` (unconditional) or 1..=8 condition clauses joined by `;` (conjunction); see [grammar](#rule-grammar) |
| `priority` | no | integer in `-1000..=1000`, default `0`; higher runs first |
| `model` | no | `<provider>/<model>` or `<model>` (same provider as the live selection), each bounded 1..=128 bytes with no whitespace or control characters |
| `tools_allow` | no | comma-separated tool names, 1..=8 entries, each 1..=64 bytes of `[A-Za-z0-9_./-]` |
| `tools_deny` | no | comma-separated tool names, 1..=8 entries, same rule; a name may not appear in both `tools_allow` and `tools_deny` |
| `skills` | no | comma-separated skill names, 1..=8 entries, each 1..=64 bytes of `[A-Za-z0-9._-]`; an exact allowlist for the turn |
| `instructions` | no | one line, 1..=240 bytes, no control characters; appended to this turn's user context |
| `description` | no | one line, at most 200 bytes |
| `enabled` | no | `true` (default) or `false`; a disabled rule is listed and validated, and never matches |

At least one target field (`model`, `tools_allow`, `tools_deny`, `skills`,
`instructions`) is required. A rule with no target would resolve to nothing;
the parser refuses it.

## Rule grammar

Conditions are evaluated left to right as a conjunction. The `when` value is
either `*` (always matches) or clauses separated by `;`; each clause is
`<input> <op> <value>`:

- **Inputs** (closed vocabulary, all read at the model-call seam):
  - `turn.text` — the submitted turn's expanded request text (after
    `@mention` expansion, before context envelopes), the `request` value in
    `ChatSession::run_turn_with_pump`.
  - `turn.bytes` — the byte length of `turn.text`.
  - `session.id` — the session's id (`AgentLoop::session_id`, default `chat`
    or the `WISP_SESSION_ID` launch seam).
  - `project.name` — the final path component of the project directory
    (`ChatSession::project_dir`).
  - `model.provider` — the live provider name before resolution (for a
    virtual selection, `virtual`).
  - `model.model` — the live model id before resolution.
  - `caller.channel` — the channel conversation key when the turn arrived
    through the channel host (`WISP_CHANNEL_CONVERSATION`, set by
    `ChannelHost`'s exec runner from `ChannelTurn::conversation`), otherwise
    the empty string.
- **Operators** (closed set): `==`, `!=`, `contains`, `starts-with` for string
  inputs; `==`, `!=`, `<`, `<=`, `>`, `>=` for `turn.bytes`. Applying a
  numeric operator to a string input, or a string operator to `turn.bytes`,
  or a non-numeric right side to `turn.bytes`, is a parse error.
- **Values**: the remainder of the clause after the operator, trimmed;
  matching single or double quotes are stripped with the same escapes the
  frontmatter unquoting uses. At most 128 bytes, no control characters.
  There is no regex, no glob, no arithmetic, no negation operator, no
  nested expression, no OR, and no loop.

No condition may reference anything else: there is no environment, clock,
filesystem, network, or tool output input in v0.

## Selectable targets (only what is real in the tree today)

| target | effect for the resolved turn | seam |
| --- | --- | --- |
| `model` | The turn's provider/model pair is switched for the resolved model call and the follow-up rounds it seeds; the journaled `eve/turn-provider-v0` records the resolved pair and the exec final result reports it. The provider must build through the existing credential/contributed-provider seam (`ChatSession::source_for`); otherwise the rule fails closed. | `ChatSession::run_turn_with_pump` after `resolve_turn_provider`/`early_provider`; follow-up chain uses the resolved pair |
| `tools_allow` | Adds the named catalog tools to the provider-facing advertised set for the turn (this is how a deferred-shaping tool can be surfaced for this turn without changing session state). A policy-`Deny` tool is never advertised. The catalog and approval gate are unchanged: these are advertised names, not new authority. | effective `Vec<provider::ToolDef>` passed to `stream_turn_with_history` and `history_budget` |
| `tools_deny` | Removes the named catalog tools from the provider-facing advertised set for the turn. The approval gate and executor still catalog them; the model is simply not offered them. | same effective `Vec<provider::ToolDef>` |
| `skills` | Sets the exact skill allowlist consulted by `eve__search` / `eve__skill` for the turn; a skill outside the set is refused by the existing executor message. Restored at the next `begin_turn`. | `catalog_tools.allowed_skills` (`crates/cli/src/catalog_tools.rs`) |
| `instructions` | Appends a bounded `<dynamic-instructions>` fragment after the composed turn context, for this turn and the follow-up rounds seeded from it. | `context` in `ChatSession::run_turn_with_pump` |

Every target name is validated against the live tree before anything is
applied: the provider must resolve through `source_for`, every tool name must
exist in the merged tool catalog, and every skill name must exist in the
discovered skill catalog.

## Evaluation point

Resolution runs once per submitted turn in `ChatSession::run_turn_with_pump`,
after the request text is expanded and before the turn's provider is resolved,
its context built, and its first provider request sent. It is evaluated only
when the session has a live provider (a demo/echo or providerless turn makes
no ordinary model call). The resolved target set stays in force for that
turn's follow-up rounds and is cleared at the next `begin_turn`.

The evaluation point is the same seam that decides the model
(`resolve_turn_provider` / `early_provider`) and the advertised tools
(`tool_defs` passed to `stream_turn_with_history`), so a matched rule
actually changes what the request carries.

## Precedence and ordering

Enabled rules are sorted by `priority` descending, then by `name` ascending
(byte order). The first rule whose conditions all hold wins — first match, not
merge. Disabled rules never match. Deterministic across machines and runs
because only declared `priority` and `name` order the set.

With no matching rule the session is unchanged. When declarations exist (enabled
rules or invalid files), a `no-match` decision or a discovery error is
journaled; when no declaration files exist at all, no fact is written and
existing turns are unchanged.

## Fail-closed behaviour

- A malformed declaration file makes the whole rule set invalid: no rule is
  applied, the decision is `error`, and the reason names the offending file and
  field. The session proceeds unchanged with its baseline model, tools, skills,
  and no instruction fragment.
- A matched rule whose target fails validation (unknown provider, tool not in
  the catalog, skill not in the discovered catalog) is an `error` decision:
  **none** of that rule's targets are applied (atomic), and the journal fact
  carries the reason. No fallback to a lower-priority rule happens on a target
  error — the first match is the decision, and its failure is fail-closed.
- A rule error never crashes the turn and never widens authority.
- Journal write failure for the decision fact is surfaced as a session
  message, and the resolution itself still applies only after validation; a
  failed fact write doesn't retarget the turn.

## Journal fact

`eve/dynamic-resolution-v0` rides the existing `EventKind::Custom` envelope
owned by the loop plugin (`crates/looplib/src/lib.rs`), so protocol v0 wire
identities stay untouched. It is appended and committed immediately before
the turn's provider request, one record per evaluated turn.

Payload (compact JSON, at most 4096 bytes):

```json
{"rule":"long-turn-fast-model","outcome":"matched","model":"mock/mock-model-2","tools_allow":[],"tools_deny":["tool/shell"],"skills":["release-notes"],"instructions":"Prefer short, concrete answers for long requests.","reason":null}
```

- `rule` is the matched rule name, or `null` for `no-match`/`error`.
- `outcome` is `matched`, `no-match`, or `error`.
- `model` is the chosen `<provider>/<model>` (or `<model>` when the rule kept
  the current provider), or `null`.
- `tools_allow` / `tools_deny` are the rule's lists (empty arrays when none).
- `skills` is the chosen exact allowlist or `null`; `instructions` is the
  fragment text or `null`.
- `reason` is the fail-closed reason on an `error` decision, otherwise `null`.

This is the auditable wisp-advanced record: it names which rule fired and
exactly what it chose, durable beside the turn it affected.

## Bounds

| bound | value |
| --- | --- |
| declaration file | 32768 bytes |
| rule name | 64 bytes |
| conditions per rule | 8 |
| condition value | 128 bytes |
| tools per list | 8, each 64 bytes |
| skills per list | 8, each 64 bytes |
| instruction fragment | 240 bytes |
| description | 200 bytes |
| notes body | 8192 bytes |
| resolution fact payload | 4096 bytes |

No loops, no iteration over unbounded ranges, no expressions, no arbitrary
code, no network or filesystem access from a rule. Evaluation is linear in
the number of rules (bounded by discovery) and constant per clause.

## Honest limits and explicitly not shipped

- **No authored functions.** Wisp does not evaluate JavaScript or any other
  authored code (`defineDynamic(fn)`): rules are data only. No user functions,
  no closures, no computed values from a conversation or from tool output.
- **No `ctx.memo`.** There is no memo cache across calls; each evaluated turn
  resolves from the same bounded inputs and the same declarations. Add a
  durable memo contract separately if needed.
- **No network fetch inside a rule.** No HTTP, no provider call, no remote
  data lookup; the inputs are exactly the closed vocabulary above.
- **No per-tenant partitioning.** Until route auth carries principals into the
  session, `caller.channel` is the channel conversation key the host already
  knows; session HTTP API requests have no user/tenant principal field, so a
  rule cannot partition by authenticated identity. `route_auth-v0` verifies
  credentials but does not forward a principal to the loop.
- **No subagent target.** Selecting a subagent specialist or changing
  delegation targets from a dynamic rule is not shipped; subagent specialists
  keep their own declarations (`docs/design/subagent-specialists-v0.md`).
- **No tool-result or message mutation.** A rule selects advertised
  capabilities before the call; it cannot edit history, tool arguments, or
  results.
- **No durable cross-turn selection.** A resolved model/tool/skill/instruction
  choice applies to the turn it resolved; the next submitted turn resolves
  again from the base session selection.
- **No new CLI command.** Declarations live under `.wisp-chat/dynamics/`; the
  decision is readable in the session journal/export.
- **No isolation claim.** The session retains its existing ambient authority
  posture (`docs/design/safety-yolo-v0.md`).

## Regression coverage (shipped with the implementation)

- `crates/cli/src/dynamics.rs`: declaration parsing and refusals (unknown
  fields, duplicate names, invalid clauses, target bounds), condition
  evaluation over every closed input and operator, precedence order, first
  match, disabled rules, invalid-file fail-closed, and fact JSON shapes.
- `crates/cli/tests/dynamics.rs` (offline, shipped binary + loopback mock
  provider): a matched rule swaps the request model for a marked session and
  the provider request really carries it; a rule removes/adds tools from the
  advertised set; a rule chooses a skill allowlist and the executor enforces
  it; a rule whose target fails validation leaves the request unchanged and
  journals the reason; multiple rules resolve by priority; the
  `eve/dynamic-resolution-v0` fact records the rule and choice; a project
  with no declarations produces no fact and the baseline request.
