const COMMON = [
  "READ-ONLY AUDIT of a Rust workspace at /home/dev/Dev/wisp (project wisp, 33 crates, offline, rust-version 1.95, toolchain 1.97.1).",
  "",
  "First: read .pi-glla/audit-loop/findings.md (about 121 lines; every entry is already checked off) and DO NOT re-report anything listed there.",
  "",
  "RULES: max about 35 tool calls; if you approach the limit, STOP and report what you have.",
  "Do NOT write or edit files. Do NOT run cargo build/test/clippy (too slow); static reading and grep only.",
  "Ignore vendor/ and dist/site/.",
  "",
  "HUNT ONLY FOR real problems: bugs and panics reachable from real input; broken flows; dead code;",
  "swallowed errors; doc-vs-code drift; security holes (path traversal, TOCTOU, symlink, unbounded",
  "allocation, injection, XSS, fail-open where it should fail closed); resource and state bugs (leaked",
  "fds, cursor drift, durability ordering); gates that can pass vacuously; test gaps that let a real bug through.",
  "NOT style nits. NOT speculative refactors.",
  "",
  "OUTPUT FORMAT, one block per finding, strongest first:",
  "### [SEVERITY] [FIX] one-line title",
  "- Location: path:line[, path:line]",
  "- Evidence: quoted 1-6 line snippet",
  "- Why it matters: one or two sentences naming the concrete failure",
  "- Suggested change: one sentence",
  "",
  "SEVERITY is BLOCKER (build or release broken, gate can be fooled, or security hole) | HIGH (real bug,",
  "data loss, fail-open) | MEDIUM | LOW.",
  "If a finding is a real trade-off with two reasonable answers, mark it [DECIDE] and state both sides and what each costs.",
  "",
  "REPORT CAP about 150 lines. If you find nothing real, say so plainly; inventing findings or padding is a FAILURE.",
  "",
  "End with exactly:",
  "## BLOCKERS",
  "(none) or what you could not inspect and why."
].join("\n");

const LEDGER_NOTE = "Also skim the '### [' headings in .pi-glla/reviews/survey-core.md, survey-plugin.md, survey-surface.md and survey-quality.md and avoid those.";

const SESSION_TURN = [
  "SUBSYSTEM: session turn execution and provider v0 ABI shapes (feature 'R1 model follow-up turns', commit 52b75122).",
  "Scope: crates/wisp-cli/src/session.rs, crates/wisp-cli/src/turn.rs, crates/wisp-provider/src/ (lib.rs, provider.rs, shapes.rs and siblings),",
  "crates/wisp-provider/tests/matrix.rs, crates/wisp-provider/tests/provider.rs, crates/wisp-cli/tests/coding_session.rs, docs/design/model-followup-v0.md.",
  "",
  "Start with git show 52b75122 --stat, then read docs/design/model-followup-v0.md and verify every claim in it against the code.",
  "",
  "Focus: follow-up turn accumulation and history growth (unbounded memory, duplicated or reordered history);",
  "request and response shape validation; tool-call round-tripping across turns; sequence and cursor arithmetic;",
  "error paths that lose or duplicate conversation content; cancellation and deadline handling; and any place a",
  "multi-turn loop can spin forever or silently drop a turn. Check whether the matrix tests actually pin what the doc claims."
].join("\n");

const WEB_DEPTH = [
  "SUBSYSTEM: web workbench depth (feature 'R2 web depth: multi-root discovery, chat streaming, session attach', commit 0bf94a56).",
  "Scope: crates/wisp-cli/src/web.rs (about 531 lines changed), crates/wisp-web/src/lib.rs (about 298 lines changed),",
  "docs/design/web-depth-v0.md, and web-related files under crates/wisp-cli/tests/.",
  "",
  "Start with git show 0bf94a56 --stat, then read docs/design/web-depth-v0.md and verify every claim in it against the code.",
  "",
  "Focus: HTTP request parsing and validation; streaming or SSE framing and flush behavior; request routing and path or query parsing;",
  "unbounded reads and allocations; multi-root discovery (directory traversal, symlink escape, scan cost); session attach and lifecycle",
  "and locking across roots; JSON serialization of untrusted model or provider text into served HTML or JS (XSS); and any panic path",
  "reachable from a request. A prior fix (1f359edf) repaired the request-line parser and the index content type; check for OTHER similar",
  "shape-validation bugs in the same file."
].join("\n");

const GOAL_LEDGER = [
  "SUBSYSTEM: goal ledger and session orchestration (feature 'R3 session orchestration: goal ledger, /goal, durable checkpoints', commit a8681d7f).",
  "Scope: crates/wisp-goals/src/lib.rs (new, 932 lines), the goal-related parts of crates/wisp-cli/src/session.rs (about 491 lines changed),",
  "crates/wisp-cli/src/main.rs, crates/wisp-cli/src/command_registry.rs, crates/wisp-cli/tests/, docs/design/goal-ledger-v0.md, docs/roadmap.md.",
  "",
  "Start with git show a8681d7f --stat.",
  "",
  "Focus: durable checkpoint and ledger write atomicity (create_new, temp plus rename, 0600 permissions, fsync ordering);",
  "ledger parse and append corruption tolerance; state-machine transitions that can be left half-applied; resume and replay correctness;",
  "validation of user-supplied goal text and ids (injection into file paths, unbounded growth, control bytes); CLI argument parsing;",
  "and concurrency where two sessions or two roots touch one ledger. Look for a fail-OPEN where a corrupt or missing ledger should fail loudly."
].join("\n");

const EVALS_GATES = [
  "SUBSYSTEM: evals corpus, license gate, and build or release scripts (features 'R4 evals' commit 4d0cf4ba and 'R5 license' commit a8c9446f).",
  "Scope: crates/wisp-eval/ (src, examples/record_corpus.rs, tests/corpus.rs, fixtures/*.eval), crates/wisp-cli/tests/eval.rs,",
  "the wisp eval action in crates/wisp-cli/src/main.rs and crates/wisp-cli/src/command_registry.rs, crates/wisp-m0/tests/license_gate.rs,",
  "the root Cargo.toml and every crates/*/Cargo.toml, scripts/verify.sh, scripts/test-gates.sh, scripts/clippy-build-scripts.sh,",
  "scripts/check-ledger-attribution.sh, dist/*.sh, templates/plugin-rust/ and templates/plugin-typescript/.",
  "",
  "Start with git show 4d0cf4ba --stat and git show a8c9446f --stat.",
  "",
  "Focus: does the eval corpus gate actually validate the committed fixtures, or can it pass vacuously (empty set, silently skipped,",
  "wrong fixture path, fixtures read from a directory that is not shipped)? Is the license gate complete (every crate, the correct",
  "license expression, would it actually FAIL on a missing or wrong license field)? Do dist/*.sh and scripts/*.sh stay cwd-safe, offline,",
  "--locked, profile-correct, and fail closed on ambiguity? Does check-ledger-attribution.sh have holes that would let a false",
  "'fixed in hash' claim pass (a cited commit that touches an unrelated file, or an empty file list)? Do the template test wrappers'",
  "documented relative defaults match their code?"
].join("\n");

const REST = [
  "SUBSYSTEM: the crates no other auditor covers: wisp-core, wisp-loop, wisp-supervise, wisp-install, wisp-plugin-wasm, wisp-skills,",
  "wisp-bash, wisp-git, wisp-config, wisp-hooks, wisp-mcp, wisp-fs, wisp-subagents, wisp-tasks, wisp-commands, wisp-observe, wisp-soak, wisp-fleet,",
  "wisp-share, wisp-templates. Scope: those crates' src/ and tests/ directories, plus docs/development.md, docs/testing.md and docs/community/.",
  LEDGER_NOTE,
  "",
  "Your scope is wide, so prioritize by size and risk: (1) wisp-core, wisp-loop, wisp-supervise (durable state, cursors, quota, deadlines);",
  "(2) wisp-install, wisp-plugin-wasm, wisp-skills (untrusted input and subprocess boundaries); (3) wisp-bash, wisp-git (shell and VCS",
  "boundaries, command injection); (4) a quick pass over each remaining small crate.",
  "",
  "NOTE: docs/community/plugin-guide.md is GATE-PINNED by crates/wisp-community tests; quoted frames, limits and codes are asserted there.",
  "If you propose editing that file you MUST flag the pin explicitly.",
  "",
  "Focus: subprocess spawning and argument passing (shell metacharacters, ambient-authority claims versus docs); secret and credential file",
  "permissions; unbounded reads and allocations; fail-open defaults; durability ordering; and doc-vs-code drift in docs/development.md and",
  "docs/testing.md (do the documented commands, gates, toolchain and MSRV still match scripts/ and Cargo.toml?)."
].join("\n");

const results = await runs.all([
  { key: "session-turn", agent: "scout", task: SESSION_TURN + "\n\n" + COMMON },
  { key: "web-depth", agent: "scout", task: WEB_DEPTH + "\n\n" + COMMON },
  { key: "goal-ledger", agent: "scout", task: GOAL_LEDGER + "\n\n" + COMMON },
  { key: "evals-license-gates", agent: "scout", task: EVALS_GATES + "\n\n" + COMMON },
  { key: "rest-of-workspace", agent: "scout", task: REST + "\n\n" + COMMON }
]);

return results;
