# Wisp hosted web boundary design v0

Status: design contract only. Local `wisp web` (`docs/design/web-companion-v0.md`)
is loopback-only and single-operator; nothing in the current workspace implements
or exposes a hosted, multi-user, or remote server.

## Core rule

**No local loopback listener may be repurposed as a hosted listener.**

The local browser companion (`crates/cli/src/web.rs`) binds `127.0.0.1`,
prints a per-process bearer token in the URL fragment, assumes the browser operator
is the local OS user, and executes turns and subprocess plugins with ambient user
authority. Exposing that listener on a non-loopback interface, behind a naive
reverse proxy, or across multiple users would collapse authentication, OS
authority, secret isolation, and workspace boundaries.

A hosted deployment is a separate binary/service boundary built around six
independent contracts.

## 1. Authentication

- **Transport:** TLS is mandatory at the public edge; plaintext HTTP is refused
  outside local loopback development.
- **Identity & sessions:** operators authenticate via an explicit identity
  provider or deployment-issued credential into short-lived, revocable,
  `HttpOnly` + `SameSite=Strict` session cookies (or OAuth2/OIDC tokens).
- **No fragment secret:** URL-fragment per-process tokens (`/#<token>`) and
  `sessionStorage` bearer tokens are local-only mechanisms and MUST NOT be used
  in hosted mode.
- **CSRF & origin binding:** every state-changing route enforces an explicit
  origin check plus a per-session CSRF token bound to the authenticated identity.

## 2. Authority and isolation

- **No ambient host authority:** unlike local `wisp` (see
  `docs/design/safety-yolo-v0.md`), a hosted service MUST NOT execute model
  tools or subprocess plugins under the control-plane service user.
- **Per-tenant execution sandbox:** each workspace/run executes inside a dedicated
  OS-level isolation boundary (container, microVM, or dedicated unprivileged
  worker) with explicit CPU, memory, disk, wall-clock, and egress limits.
- **Separate read vs. write grants:** read-only observers (`History`,
  `SessionInfo`) cannot mint runs, answer approvals, mutate project sources, or
  branch sessions. Approval decisions require an explicit interactive operator
  role and are recorded with the authenticated actor's identity.

## 3. Tenancy and workspace boundaries

- **Explicit tenant scoping:** project discovery is strictly scoped to the
  authenticated tenant's assigned workspace roots. Directory traversal, symlink
  escapes across tenant directories, and host-wide filesystem browsing are
  refused.
- **Isolated journals & caches:** each tenant's session segments, `ui.outbox`,
  `ui.inbox`, `memory/facts.log`, and browser workspace preferences are stored
  under tenant-owned storage with independent quota accounting.
- **Budget & concurrency caps:** run concurrency, queue depth, and provider spend
  caps (`--max-budget-usd`) are enforced server-side per tenant before dispatch.

## 4. Secrets and provider credentials

- **Control-plane isolation:** provider API keys, OAuth refresh tokens, and
  `$HOME/.config/wisp/credentials.env` MUST NOT be mounted into untrusted tool
  sandboxes or readable by browser API routes.
- **Scoped credential brokerage:** provider requests either pass through a
  host-side proxy holding tenant-authorized keys or use short-lived scoped tokens.
- **Zero secret echo:** error payloads, `eve/session-events-v0` frames, and
  diagnostics strip or never include bearer keys, tokens, or env dumps.

## 5. Reconnect, replay, and recovery

- **Cursor resumption:** reconnect sends `(tenant, project, session, after)`
  and resumes over `eve/session-events-v0` without mutating journal truth.
- **Idempotent submission:** prompt submissions and approval answers carry
  client-generated idempotency keys so network retries never double-submit a
  prompt or double-apply an approval decision.
- **Fail-visible torn tails:** `RecoveryPending` and storage errors remain
  explicit recoverable/blocking states; a hosted relay never synthesizes or
  guesses missing journal prefixes.

## 6. Plugin and project trust

- **Default untrusted posture:** cloned or shared repositories start untrusted
  for repo-local hooks, contributed commands, named agents, and project plugins
  until an authorized tenant owner explicitly trusts them.
- **No arbitrary plugin upload/execution:** hosted workers only run
  administrator-vetted plugin bundles or explicitly isolated WASM/container
  substrates; ambient host binaries and arbitrary custom HTML/JS panels remain
  forbidden.
- **Auditable receipts:** every tool call, approval decision (including actor
  identity), cancellation, and branch operation remains an immutable journal or
  audit record.
