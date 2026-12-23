# wisp repo — agent handoff index

Audience: the agent maintaining this repo from 2026-12-22 onwards, evolving it into a
general-purpose open-source TypeScript wisp runtime. Read the docs in this directory before
touching anything; they state facts and open questions. **Nothing consumer-internal belongs in
this public repo** — the consumer codebase stays proprietary; keep its surfaces, schemas, policies, and paths
out of public docs, code, and history.

| doc | what it holds |
| --- | --- |
| `handoff-wisp.md` | repo state, direction, open questions, rules that bite, open asks |
| `environment.md` | toolchains, gates baseline, sandbox quirks, machine facts |

Quick state: GitHub `ilrien/wisp` **public**, checkout `~/dev/projects/wisp`, branch `main`,
fast-forward only from now on (one fresh single-commit root lands with the takeover). MIT, Copyright (c) 2026 ilrien.
