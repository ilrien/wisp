## EVE-24 review round 2 — cooperative-cancellation delta (read-only)

Scope: `crates/bash/src/main.rs` (reader + worker + `Msg::Line/Eof/Done`), `crates/bash/src/lib.rs` (`CancelState`/`dispatch_with`/cancel-wins), `crates/bash/tests/sh.rs` (`cancel_kills_inflight_call_and_plugin_survives`), `docs/design/shell-plugin-v0.md` (Cancellation + `-32022` row). Round-1 (`eve24-review.md`, BLOCKERS none) still applies; prior P1 (`-32013` row) and P2 (`Ok(Err)` joins) appear closed in this tree.

### 1. No lost cancel — holds
- Correct: flag-first `CancelState::cancel()` (SeqCst store, then lock `pid` and `kill_group`) plus store-then-recheck `set_pid()` (store under lock, reread flag, kill on true) covers the spawn/store race either way. Either order ends with a group kill.
- Correct: pre-spawn cancel cannot strand a kill. Idle (`busy: None`, `pending` empty) cancel takes `None` and drains nothing; no flag persists. The next call starts from `CancelState::new()`, so a stale cancel never kills a future pid. Queued-cancel drains `pending` with per-id `-32022` without running. `pending`-nonempty implies `busy.is_some()` by construction, so no orphan queue.
- Correct: delivery path is non-blocking. `Supervisor::call` scopes the stdin write lock before `await_response` (`wisp-supervise/src/lib.rs:567`ff), and `ChildControl::try_notify` uses `try_lock` and returns `false` instead of waiting (`:354`). The test's `assert!(control.try_notify(...))` is therefore meaningful, sent after pid-file sync when stdin is free.

### 2. No deadlock — holds
- Correct: handshake stdin guard is block-scoped and drops before the reader thread locks stdin (`main.rs` handshake block); reader owns stdin, main owns dispatch/stdout thereafter.
- Correct: single `mpsc<Msg>` multiplexes `Line/Eof/Done`, so a slow call never stalls cancel delivery. Pumps are joined in `lib.rs` on every settle path before `Done` is sent (`Ok(Ok)`, `Ok(Err)`, and timeout-after-reap all `join` both pumps); `Done` therefore implies pumps are gone. Main never joins (detached workers, `process::exit` termination), so no join-cycle.
- Correct: EOF-with-busy sets `eof=true` and stays in `recv`; each `Done` pops `pending` and only `exit(0)`s when `busy` is empty and `eof` is set. Pending drains rather than strands. (`rx.recv() Err` arm is dead code while main holds a `tx` clone, but harmless.)

### 3. Exactly-once settle + protocol edges — holds
- Correct: cancel keeps `busy=Some(running)` and only flags+kills; the reply comes once via the worker's `Done` (`dispatch_with` → `is_cancelled` → `cancelled()` `-32022`). Queued ids each get one immediate `-32022` reply with their own `id` and are popped. No double-reply path.
- Correct: cancel wins ties in `lib.rs` (`is_cancelled` checked before saturated/success on the fast path and before saturated/timeout on the slow path); saturation wins the rest, as specced.
- Correct: unknown method is checked before the busy check (`!METHODS.contains → unknown_method()`), so `-32601` replies immediately even while busy and never queues.
- Correct: second handshake is fatal. Post-handshake loop matches only `Call` / `Event(cancel)` / `Event(ignore)`; `Payload::Handshake` (or `Response`) falls into `_ => exit(64)`.
- Correct: `-32022` literal `"cancelled: supervisor requested cancel"` is non-empty, short (~38 B), all bytes `32..=126` minus `"`/`\`, satisfying `framing.rs:token(_,1024)`; same alphabet as `unknown_method`.

### 4. Cancel test genuinely distinct from timeout — holds
- Correct: `timeout_ms: 60000` with supervisor deadline `20s`, asserting `-32022` (not `-32021`) and `elapsed < 15s`, so neither the plugin timeout nor the supervisor deadline can have tripped. Promptness proves cancel.
- Correct: only controlled fixtures (`sleep 60 & echo $! > pid.txt; wait`, `echo resumed`) in a `temp_dir` workspace; pid-file `yield_now` sync (10 s bound) proves in-flight before `try_notify`; bounded `yield_now` reap watch (15 s) accepts Z-or-gone; `Supervisor::call` runs on a worker thread while `try_notify` uses the lock-free `ChildControl` handle (no test-side mutex deadlock); survival proved by post-cancel `echo resumed`.

## Review
- Correct: as listed above, with evidence per item.
- Fixed (by delta, no action): round-1 P1 spec `-32013` row now present; `Ok(Err)` waiter path now joins both pumps.
- Finding: none. `No issues found.`
- Merge verdict: OK

BLOCKERS: none