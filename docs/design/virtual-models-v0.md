# Virtual models v0: one name, many physicals

A virtual model is a selectable name that picks a physical
`(provider, model)` pair for each turn. Pi's shape
(`docs/virtual-models.md` in Pi 1.4.0): the operator selects one
model, a router maps it to a physical pair per request, and the
transcript keeps selection and dispatch apart — the selection is
journaled once, every answer records the physical pair that wrote
it.

Wisp v0 differs in one structural way: Pi's routers are extension
code that runs before every request; Wisp's routers are
**declarations** — a config block naming routes and a built-in
policy. No plugin RPC per request, no router code to supervise,
and the route for a turn is reproducible from the config plus the
journal. A code-router extension point stays possible (an additive
protocol method, which the ABI rules already allow); v0 does not
build it.

## Config

New key family in the user config file (project-layer `virtual.*`
is ignored — see Trust):

```text
virtual.auto.routes = openai/gpt-5-mini, anthropic/claude-haiku-4-5
virtual.auto.policy = round-robin
```

- `virtual.<name>.routes`: 1–16 `provider/model` pairs, comma
  separated, in priority order. Names normalize the way provider
  names do (`lm-studio` → `lm_studio`), so both spellings route.
  A pair whose provider is itself contributed (a plugin name)
  routes to the plugin's driver; a pair naming another virtual is
  refused (Pi: a virtual model cannot route to another virtual
  model).
- `virtual.<name>.policy`: `fallback` (default) or `round-robin`.
  Unknown policies fail the config load loudly — a router that
  silently means something else is worse than no router.
- `<name>`: 1–64 chars, `[a-z0-9-_]`, normalized like a provider
  name. `virtual.<name>` with no `.routes` is an error naming the
  name; duplicates follow the existing duplicate-key rule.

## Selection

`/model virtual <name>` selects a virtual model. `virtual` is a
reserved provider name: it never resolves credentials, never
fetches a catalog, and never appears in `known_providers`. The
live slot holds the selection (`name = "virtual"`, `model =
<name>`) with an unroutable marker source; streaming the marker
directly fails closed — every turn site resolves first.

Typed selection only in v0: the model picker does not offer
virtuals (follow-up, alongside `wisp models virtual/<name>`).
Resuming a session whose virtual is gone refuses with the name
(Pi falls back to the last physical; Wisp fails closed so a
missing router can never silently become a different model).

## Routing

Resolution runs once per user turn, at the two turn-launch sites,
before any socket opens:

- `fallback`: the first route whose source builds (credentials
  resolve, plugin spawns). Deterministic and debuggable.
- `round-robin`: the route at `counter % routes.len()`,
  advancing past unbuildable routes one full scan. The counter
  lives in session memory and restarts at zero on resume — the
  journal records each landing, so replay stays truthful without
  persisting the counter.

When no route builds, the turn fails before sending anything,
naming the virtual and every route's reason. Continuations inside
one turn (tool follow-ups) stay on the routed pair: resolution
happens once per launch, which is Pi's sticky rule for
`continuation`/`retry` without any extra state.

A routed turn sets a transient `routed` pair on the session; the
status line shows the landing while the turn runs and the
selection again after — Pi's `auto • high → gpt-5 • medium`
footer, in Wisp's readout. The selection is never rewritten by a
route.

## Journal form

`CallUsage` gains `via: Option<String>` and the ledger schema
bumps to v2:

- `model` stays "as sent to the provider" — the physical id, so
  pricing (keyed by model id) and every existing consumer keep
  working untouched.
- `via` carries the virtual selection name, omitted when direct.
- `parse` accepts v1 (→ `via: None`) and v2. Old journals keep
  their usage; only newly routed turns carry `via`.

`wisp usage` renders `via → model` for routed calls. The
compaction summary path never routes (summaries stay on the live
physical pair), so usage-first journaling is unaffected.

## Cost attribution

Cost is priced by the physical model id, exactly as today —
`cost_estimate_usd_micro` never sees the virtual name. Per-model
cost grouping (`/usage`, `wisp usage`) groups by physical id;
`via` is a second dimension for the operator, not a pricing
input.

## Trust

- Virtual blocks are read from the user layer only. A project
  config cannot reroute turns: routes name providers, but the
  credential check still runs per route, and a route to a
  provider with no credentials is skipped (fallback) or scanned
  past (round-robin), never silently dropped to a different
  credential.
- A route naming an unknown provider fails the turn naming the
  route — never a guess, never a default model.
- The marker source fails closed if streamed: an unresolved
  virtual is a loud internal error, not a request to nowhere.

## Compatibility

- Additive: no provider-protocol change, no registry change, no
  picker-shape change. `CallUsage` v1 lines still parse.
- `virtual` becomes a reserved provider name. An operator with a
  provider literally named `virtual` (custom endpoint) keeps
  working for direct use — reservation only affects `/model
  virtual <name>` selection and route building, where a bare
  `virtual` pair is refused as ambiguous.
- Exec/headless paths do not route in v0: `wisp exec --provider
  virtual` fails naming session-only routing. The turn
  functions take the resolved level and pair from the session;
  no argv surface changes.

## Follow-ups (not v0)

- Picker rows for virtuals; `wisp models virtual/<name>`.
- Router state on the branch (Pi's `state`): v0 policies are
  stateless by design.
- Per-turn policy input from the thinking level (Pi passes the
  virtual level to the router).
- A code-router extension point (`router/route` additive method).
- Persisting the round-robin counter across resume.
