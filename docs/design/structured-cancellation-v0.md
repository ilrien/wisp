# Structured cancellation and escalation v0 (EVE-17)

Cancellation is a session-wide ladder, not a bare kill. When cancel
fires, the session **stops admissions**, **signals started work**,
**settles unstarted requests** without touching a child, **drains**
in-flight work against a deadline, and **terminates** what remains —
recording durable outcome-unknown for every started unit whose effects
can no longer be observed. A fixture that ignores cancel still reaches
bounded termination through escalation.

## The ladder

1. **Close admissions.** `admit` refuses from here with
   `AdmissionClosed`. No new work enters after cancel, so the drain set
   is fixed and finite
   (`cancel_closes_admissions_and_settles_unstarted`, which also requires
   the units already queued to settle and nothing to be signalled).
2. **Settle unstarted.** Every queued-but-undispatched unit settles
   immediately as `CancelledBeforeStart`: it never touched a child, so
   its effects are known-absent, never unknown. No I/O, no waiting
   (`cancel_closes_admissions_and_settles_unstarted` pins the *variant*,
   not just the count: two queued units both read
   `CancelledBeforeStart`, so a session that did nothing is not
   reported as one whose work is unobservable). An idle cancel is empty
   and refuses an unknown plugin
   (`idle_cancel_is_empty_and_unknown_plugins_refused`).
3. **Signal started.** Each in-flight unit's child gets one
   `eve/cancel` notification naming the work id. Delivery is
   best-effort and non-blocking (a contended pipe lock skips to
   escalation rather than hanging cancel). v0 plugins ignore unknown
   notifications by protocol design — the signal is an affordance for
   cooperative plugins, never a guarantee. Cooperative plugins answer
   by settling the pending call and exiting.
4. **Drain with a deadline.** Cancel polls for in-flight completion up
   to `drain_deadline`. Workers that finish in time record their own
   outcomes; cancel never steals a completed unit.
5. **Terminate leftovers.** Every unit still in-flight past the drain
   is killed (direct child, blocking reap for the true status) and
   recorded as `UnknownAfterCancel`: started, effect unobservable.
   Exactly one outcome per unit — cancel steals the in-flight entry,
   so a late worker return is discarded, never double-recorded
   (`ignored_cancel_escalates_to_bounded_kill_and_durable_unknown`
   compares the worker's own return against the stolen unknown, and
   persists the Unknown terminal so it survives reopen). At the journal
   level the same rule is enforced: an abandoned unknown refuses a
   later terminal rather than gaining a second one
   (`abandon_unknown_is_idempotent_but_refuses_terminal`).

## Outcome → journal rule

- `CancelledBeforeStart`: never dispatched; the owner may drop the
  admission or abort it — effects are known-absent.
- `Completed` / `Failed`: the plugin settled the call; journal
  normally (EVE-12 settlement).
- `UnknownAfterCancel`: effects unobservable by construction. The
  owner must declare it with `abandon_unknown` and persist it with
  `settle_unknown`: the Unknown terminal survives reopen and
  reconciliation, so a cancelled call can never be mistaken for
  never-started.
- `SupervisionFailed`: the child died on its own mid-call; EVE-16
  semantics already apply (exit status carried).

## Bounds

Cancel is bounded by `drain_deadline` plus one kill-and-reap per
leftover (a killed child reaps promptly). Cancel never blocks on the
supervisor lock: signal and terminate use pre-distributed child
controls (cached at admit), so a worker blocked inside a long call
cannot stall cancellation. The only pacing loops are 1 ms production
polls (drain, grace), which no test timing depends on.

## Platform limits (explicit)

- **Escalation kills the whole process group, not just the direct
  child.** Each supervised child is put in its own process group at
  spawn, and every kill path signals the group
  (`rustix::process::kill_process_group`, a safe API — the workspace
  still forbids `unsafe`, and nothing here needs it). So a plugin that
  double-forks does *not* detach grandchildren beyond reach **on that
  path**: they die with the plugin
  (`shutdown_kills_the_plugins_whole_process_group`, which records a
  forked grandchild's pid and requires it gone). *An earlier draft of
  this document* said v0 terminated direct children only and that group
  termination was future hardening "never claimed" — true when written,
  and stale once supervision adopted descendant-aware kill. The sentence
  above is the second correction: the first over-corrected by dropping
  the graceful path entirely.
- The guarantee is a property of the *kill* path, not of shutdown. A
  plugin that exits on its own — the cooperative branch, the ordinary end
  of a plugin's life — is reaped inside the grace window and its group is
  never signalled, so a double-forking plugin that finished leaves its
  grandchildren running with the user's uid, environment, and
  descriptors after `shutdown_all` returns. The doc previously claimed a
  finished fan-out leaves no descendant behind; that is true of
  escalation and false of the graceful path, and the false half was
  invisible to every fixture
  (`a_cooperatively_exiting_plugin_leaves_its_orphan_descendant_running`
  — the same fork, the opposite report, and the grandchild still running
  at the end; the kill-branch fixture above pins the other end of the
  same switch, so neither test passes either way).
- The group is signalled only while the child is still running, so a
  reaped pid can never have its group id recycled into someone else's
  process. Read that as a safety net, not as a measured branch: a
  cooperative exit is reaped before any kill path runs, so the guard's
  false branch is only reachable in the dying-but-unreaped window, and
  what the suite actually pins is the branch split above.
- Cooperative cancel needs a plugin that observes notifications; v0
  protocol plugins ignore them by design and always take the
  escalation path. The `cancel-ack` fixture mode proves the cooperative
  branch (`cooperative_plugin_drains_through_cancel`); `ignore-eof`
  proves the escalation branch
  (`ignored_cancel_escalates_to_bounded_kill_and_durable_unknown`).
- `Drop` on the session kills leftovers best-effort; explicit
  `cancel` + `shutdown_all` is the complete teardown (kill, reap,
  outcomes recorded).
