# Web depth (0bf94a56) — audit findings

Scope read: `crates/wisp-web/src/lib.rs` (1066), `crates/wisp-web/src/view.rs` (645),
`crates/wisp-cli/src/web.rs` (746), `crates/wisp-cli/src/main.rs:40-100,2332-2450`,
`crates/wisp-cli/src/session.rs:869-875,1221-1282,4038-4050`, `docs/design/web-depth-v0.md`,
`crates/wisp-core/src/segments.rs:106-132,294-350,1156-1200`, `crates/wisp-core/src/versioning.rs:52-57`.
No web integration test files exist under `crates/wisp-cli/tests/`; all web coverage is inline
(`web.rs:325-742`, `wisp-web/src/lib.rs:749-1058`). Prior-fix families already in the ledger
(`after=0` panic, submit-failed, connection deadline, request line/index content type) were
re-verified as fixed and are not re-reported.

### [MEDIUM] [FIX] multi-root discovery follows symlinks, so a served (and written) session journal can live outside the sessions root
- Location: crates/wisp-cli/src/web.rs:50, crates/wisp-cli/src/web.rs:61
- Evidence:
```rust
if !path.is_dir() || !path.join("segments").exists() {
    continue;
}
...
let session = ChatSession::open(&path, live.clone())
```
- Why it matters: `is_dir`/`exists` follow links and `entry.path()` is never canonicalized or
  checked against the root, so `sessions/x -> /home/u/other/segments` (or `x -> ../beta`) is
  discovered as a servable session: every read route reads outside the root and `POST
  /api/v1/prompt` appends turns to a journal outside the operator's chosen root. A link to a
  sibling session dir additionally opens a second owner of one journal. The rest of the tree
  refuses linked trees (wisp-install `copy_dir` 0d42113e) and wisp-fs does openat2 root scoping,
  so this is an inconsistency, not house style.
- Suggested change: skip entries whose `entry.file_type()?.is_symlink()` is true (or canonicalize
  and require the target to stay under the canonicalized root) before opening.

### [MEDIUM] [FIX] one unopenable child directory kills the entire workbench at bind, so every other session is unreachable
- Location: crates/wisp-cli/src/web.rs:61-63, crates/wisp-cli/src/web.rs:719-724
- Evidence:
```rust
let session = ChatSession::open(&path, live.clone())
    .map_err(|error| ServiceError::new("session-open-failed", error))?;
```
```rust
Err(error) => { eprintln!("web session failed: {error}"); std::process::exit(1); }
```
- Why it matters: the same discovery pass skips an invalid id with a stderr notice
  (web.rs:57-59) but aborts the whole process for a child whose journal is corrupt, foreign
  (`replay_session_dir` -> `ForeignSession`, segments.rs:340-342), or whose session kernel lock
  is already held by a concurrent `wisp exec` on that root. One bad directory therefore takes
  down sessions that opened fine, and the doc's stated policy for a bad child is
  "skipped with a stderr notice, never an error" (docs/design/web-depth-v0.md:33-40).
- Suggested change: `eprintln!` the failure and `continue` like the id-skip path, so only an
  empty servable set is fatal.

### [MEDIUM] [FIX] request-line and header caps are enforced after an unbounded `read_line`, so the limit is post-hoc
- Location: crates/wisp-web/src/lib.rs:282-285, crates/wisp-web/src/lib.rs:299-307
- Evidence:
```rust
reader.read_line(&mut request_line)...
if request_line.is_empty() || request_line.len() > MAX_REQUEST_BYTES { ... }
...
for _ in 0..MAX_HEADERS { reader.read_line(&mut line)...; if line.len() > 8192 { ... } }
```
- Why it matters: `BufRead::read_line` grows the String until `\n` or EOF, so the 64 KiB and
  8 KiB caps only reject what was already allocated; a peer that never terminates a line can
  force unbounded growth inside the 5s `REQUEST_DEADLINE` window (one connection, one String)
  and OOM the single-threaded daemon. This is the same "validate after the unbounded read"
  shape the skills fix (25f3ef80) removed, in the same request path.
- Suggested change: read with `read_until(b'\n', &mut Vec<u8>)` and fail as soon as the cap is
  exceeded, using the same bounded-read bar as `read_capped`.

### [MEDIUM] [DECIDE] a submit holds the session mutex and the one transport thread for a whole turn, so the browser cannot cancel or poll
- Location: crates/wisp-cli/src/web.rs:227-234, crates/wisp-web/src/lib.rs:210-215
- Evidence:
```rust
fn submit(&self, session: &str, text: &str) -> Result<CommandReceipt, ServiceError> {
    let mut locked = self.lock(session)?;
    locked.submit_web(text)...
```
- Why it matters: `submit_web` runs the turn synchronously (including `!command`, which spawns a
  shell with ambient authority), and `Workbench::serve` handles one connection at a time on one
  thread. So for the duration of a turn every other route — including `/api/v1/cancel` and
  `/api/v1/sessions` for *other* roots — blocks, and the client's 5s write/read deadline expires
  with no answer. The per-session lock in the doc ("serializes commands onto each behind its own
  lock", docs/design/web-depth-v0.md:42-46) buys nothing while the transport is serial. Sides:
  (a) `try_lock` on read/cancel routes returning 409/503 "busy" costs a new error code and
  client handling but no new concurrency; (b) per-session worker threads plus a small accept pool
  cost real concurrency and lock-ordering review, and make the single-owner journal rule harder
  to keep provable.
- Suggested change: decide (a) or (b) explicitly and pin the chosen policy in a test, because
  today the doc's per-session serialization and the actual global serialization disagree.

### [MEDIUM] [FIX] `/api/v1/session` rebuilds and re-serializes the entire unbounded transcript on every poll
- Location: crates/wisp-web/src/view.rs:418, crates/wisp-cli/src/web.rs:100-140, crates/wisp-cli/src/web.rs:159-178
- Evidence:
```rust
pub fn lines(&self) -> &[ChatLine] { &self.lines }
```
```rust
let transcript = session.view.lines().iter().map(|line| TranscriptLine { text: line.text.clone(), ... })
```
- Why it matters: the view has no line window (the TUI windowing was retired with the TUI), so
  every streamed token appends forever; each poll clones the whole transcript into a
  `SessionState`, `json_escape`s it, and writes one unbounded body that also races the 5s write
  deadline. `list_sessions` compounds it: it builds the full `SessionState` for every session on
  every poll just to read `id`/`high_water`/`phase`/`status`. A long session makes the page grow
  without limit and the daemon re-serialize megabytes per poll.
- Suggested change: cap or window `ChatView::lines` at a documented bound (or add a
  `summary_only` projection for `list_sessions`), and note the bound in the design doc.

### [LOW] [FIX] header overflow and duplicate `Content-Length` are not failed closed
- Location: crates/wisp-web/src/lib.rs:299-320
- Evidence:
```rust
for _ in 0..MAX_HEADERS { ...read_line...; if line == "\r\n" || line == "\n" { break; } ... }
headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
```
- Why it matters: a request with more than 32 headers and no blank line exits the loop normally,
  so the remaining header bytes are consumed as the request body — a POST can parse header text
  as form values instead of being refused. Duplicate `Content-Length` silently takes the last
  value, where the provider header parser (9eac0110) deliberately fails closed on duplicates.
  Not exploitable for smuggling because every response is `Connection: close` on a fresh
  connection, so the blast radius is "garbage in, odd 400/404 out".
- Suggested change: treat `MAX_HEADERS` exhaustion without a blank line as `Err("too many headers")`
  and refuse a repeated `content-length`, matching the provider parser.

### [LOW] [FIX] a non-numeric `after=` is laundered into "replay from the beginning", leaving the service's `invalid-request` arm dead
- Location: crates/wisp-web/src/lib.rs:358, crates/wisp-cli/src/web.rs:191-199
- Evidence:
```rust
let after = query_value(query, "after").and_then(|value| value.parse().ok());
```
- Why it matters: a client typo (`?after=abc`) silently becomes "from the beginning" and returns a
  full-journal page instead of the 400 the adapter documents; and because `SequenceError` has only
  `Reserved` and `Exhausted` (versioning.rs:52-57) while `Sequence::new(u64::MAX)` is valid, the
  `Err(error) => invalid-request` arm in the adapter is unreachable from HTTP — the explicit-error
  contract for cursors is documented but not actually enforced anywhere.
- Suggested change: parse `after` into `Result<Option<u64>, _>` in the transport and answer 400 on
  a non-numeric cursor, or drop the unreachable arm and say cursors are best-effort.

### [LOW] [FIX] the design doc's transport-test claim is not backed by tests, and the commit subject advertises streaming that does not exist
- Location: docs/design/web-depth-v0.md:118-124, crates/wisp-web/src/lib.rs:499-510
- Evidence:
```
- Transport: new routes escape JSON, cap bodies, and bind
  loopback-only (same harness as the existing routes).
```
- Why it matters: only the JSON escaping is asserted (`read_view_routes_render_byte_exact_json`);
  no test exercises `MAX_REQUEST_BYTES`/the body cap or asserts that `bind` lands on 127.0.0.1, so
  two of the three claimed guarantees are gate-free. Separately, the commit subject says "chat
  streaming, session attach" while the doc lists real-time push as a non-goal and the transport
  writes exactly one `Content-Length` body per response — no SSE, no chunked, no attach path
  exists, so a reader auditing by commit subject will look for framing bugs that are not there.
- Suggested change: add the two missing transport assertions and correct the subject/design text to
  "polling views" so the framing surface is not overstated.

Checked and clean (no finding): no path is built from request input — routes are exact-match
string comparisons, so no traversal; no reflection of the request path into a response header, so
CRLF in the target cannot inject; all served text is `textContent`-only in the page and
`json_escape`d (quotes, backslash, control chars) into `application/json` under `nosniff`, so
model/provider text does not reach HTML/JS; the body allocation is bounded by `content-length`
capped at 64 KiB with `read_exact` failing short bodies closed; percent-decoding handles a
truncated `%XX` and bad hex by passing bytes through; `write!` uses `write_all` semantics so
short writes are not a silent truncation; session ids are validated by `valid_checkpoint_name`
(1..=64 of `[A-Za-z0-9._+-]`, session.rs:869-875) which matches the doc and cannot contain a
separator, and `read_dir` never yields `.`/`..`; checkpoint names are names-only with no bytes on
the wire; poisoned locks report `session-lock-failed` per session as documented; the four new read
views are all `GET`, all `?session=`-addressed and answer `404 not-found` for unknown ids.

## BLOCKERS
(none)
