# Shell plugin v0 (`wisp-bash`)

First-party subprocess plugin executing user-approved shell commands
through the production plugin protocol. Single method `bash/run`;
the host approves every call through the `pluginapi` approval
gate before dispatch. The manifest advertises exactly that one method
(`manifest_matches_served_method`), and the plugin answers the shared
protocol conformance suite alongside the other first-party plugins
(`shared_conformance_suite`).

## Method

`bash/run {command, timeout_ms?, workdir?} -> stdout bytes`

The command's **stdin is at EOF**, never the plugin's protocol stream:
pinned by `a_command_reads_stdin_as_end_of_file_never_the_protocol_stream`,
which runs `cat`, `cat | wc -c`, and `read`, then a
`cat > /dev/null; echo DONE` that must *complete* inside a 700 ms
deadline rather than block to `-32021`. What the fixture holds is that
observable contract, not the `Stdio` variant — a piped stdin whose
unused write end is dropped looks identical from the command's side —
but `Stdio::inherit()`, which would expose the host's stream, fails it.

- `command`: non-empty string, `<= 32768` bytes. Executed as
  `/bin/sh -c <command>` with stdin `/dev/null`, environment
  inherited (documented, not scrubbed). The inheritance is
  `a_command_inherits_the_plugin_environment_unscrubbed`: `PATH` and
  `HOME` arrive verbatim and the command sees the whole host
  environment rather than an allowlist. **Scope of that fixture:** it
  pins inheritance, and an `env_clear()` mutation fails it. It does
  *not* pin the absence of name-based scrubbing, because proving that
  needs a planted secret-shaped variable and this suite does not set
  one — a filter on `*_KEY`/`*_TOKEN`/`*_SECRET` names would still
  pass. Stated here rather than left to look covered. The cap and the empty-command
  refusal are `-32013` and `-32602`
  (`malformed_and_bounds_map_to_taxonomy`, which also pins `-32011` for a
  relative or missing `workdir` and `-32601` for the unknown method).
- `timeout_ms`: integer `1..=300000`, default `30000`. The range is
  pinned behaviourally by
  `bash_timeout_ms_honours_both_ends_of_its_range_and_its_default`
  (`2..=300000` and `1..=299999` both fail it, and both ends are
  accepted rather than refused). **The default is pinned as a
  constant only**: wiring an omitted `timeout_ms` to the maximum still
  passes, because telling 30 s from 300 s behaviourally means waiting
  30 s. Past the
  deadline the whole process group is `SIGKILL`ed and the call
  fails `timeout` (`timeout_kills_and_plugin_survives`).
- `workdir`: optional absolute path to an existing directory; the
  child starts there. Relative or missing paths are refused
  (`echo_and_workdir_fixtures`).

## Cancellation

One call runs at a time on a worker thread; the main loop stays
on stdin so an `eve/cancel` notification (the supervisor's
`try_notify` cooperative signal) lands mid-call. Cancel sets a
flag first, then group-kills the stored pgid; the spawn path
re-checks the flag after storing, so no cancel is lost between
spawn and store. The in-flight call settles `-32022`, and any
call queued behind it settles `-32022` without running — the same
ladder as core's `CancelledBeforeStart`. Further calls while busy
queue FIFO; nothing is ever refused for being busy. Cancel wins
every tie (saturation, timeout, exit); saturation wins the rest.

**What is proven here, and what is not.** The in-flight half is
pinned, with the plugin's survival after a mid-call group kill
(`cancel_kills_inflight_call_and_plugin_survives`), along with timeout
and saturation taking their own codes and leaving the plugin usable
(`timeout_kills_and_plugin_survives`,
`saturation_is_reported_so_hosts_can_refuse_a_killed_build`).
The *queued-behind* half is **not observable from the public harness**,
and this clause previously read as though it were.
`Supervisor::call` takes `&mut self` and awaits its own correlated
response, so one handle can never have two calls in flight, and a
second `Supervisor` over the same binary spawns a second process
rather than queueing behind the first. The core half of the same ladder
*is* covered, one layer down, by the unstarted-work path
(`cancel_closes_admissions_and_settles_unstarted` in `supervise`).
Exercising the plugin's own FIFO would need a non-blocking call entry
or a raw-stdin handle; neither exists, so the claim stands as
documented intent rather than as a checked fact.

## Execution model

- The shell spawns as a **process-group leader** (the safe
  `CommandExt::process_group(0)`; the crate contains no `unsafe`
  block at all). Timeout and
  saturation kills target the negative pgid, so grandchildren
  (`sleep & wait` style) die with the shell. Killing only the
  direct child would orphan them; v0 does the full group kill
  (`timeout_cleans_grandchildren`).
- Output pumps run on threads into a bounded buffer
  (`MAX_OUTPUT_BYTES = 49152`, under the 64 KiB call budget).
  Past the cap the group is killed and the call succeeds with the
  capped prefix plus a trailing
  `\n[wisp-bash: output truncated at 49152 bytes]\n` marker
  (`saturation_caps_output_with_marker`). Stderr is merged into the
  same buffer with a
  `\n[stderr stream]\n` separator only when stderr is non-empty
  (`stderr_merges_once_under_one_separator`, which asserts the
  present half — a flood crossing the pump's 8 KiB read buffer
  returns stderr bytes under exactly one separator, so the
  one-shot `stderr_open` guard cannot regress into per-read
  emission; `echo_and_workdir_fixtures` pins the absent half). The
  stdout and stderr pumps share one buffer, so their relative order
  is racy and deliberately unspecified.
- `exit 0` returns the bytes; nonzero exit fails `exit-status(N)`
  carrying the first non-blank output lines sanitized to the
  frame layer's token alphabet (printable ASCII, no `"`/`\`),
  because error replies must encode as single-line frames
  (`nonzero_exit_reports_status` pins the code;
  `nonzero_exit_head_is_sanitized_for_the_frame_layer` pins the
  message). The sanitizing is load-bearing, not cosmetic: the frame
  layer rejects an error message holding `"`, `\`, or a byte outside
  32..=126, and this plugin's `reply` then drops the correlation and
  falls back to an uncorrelated `-32603 invalid_handler_output`. The
  head is also capped at 896 chars, and **a longer head does *not*
  downgrade** — this doc previously said it would. `head_line` runs
  every byte through `token_clean(.., 896)`, which caps the length
  *and* rewrites the alphabet, so the reply never reaches that
  layer's 1024-byte limit in the first place: a 20,000-char head
  still answers correlated `-32020` with a 912-byte message
  (`a_very_long_nonzero_exit_head_stays_correlated_and_bounded`). The
  call never blocks past `timeout_ms` plus a bounded reap.

## Errors

| Code   | Meaning                                              |
| ------ | ---------------------------------------------------- |
| -32601 | unknown method (anything but `bash/run`)             |
| -32602 | malformed params (empty command, bad range)     |
| -32013 | too-large (command over `MAX_COMMAND_BYTES`)       |
| -32011 | outside-root (`workdir` not absolute or missing)     |
| -32015 | io (spawn/kill/reap failure)                         |
| -32020 | nonzero exit (`exit-status(N): <head>`)               |
| -32021 | timeout (group killed, no output returned)           |

The `-32013` guard is `command.len() > MAX_COMMAND_BYTES`, so *over* is
literal: a command of exactly 32768 bytes is legal and runs, and only
32769 is refused. The old fixture only ever offered `32 * 1024 + 1`
as a literal, so the accepted side was untested and a `<` turned into
`<=` would have passed it while refusing a real command; the value was
unpinned too, so halving the cap would have made this table wrong with
every fixture still green
(`a_command_of_exactly_the_cap_runs_and_one_byte_over_is_too_large`, which
also checks the refusal names the bound). The refusal message carries
the limit, so an operator who is turned away can see which one.

-32021` returns **nothing** the command printed before the kill, not a
prefix of it (`a_timed_out_call_returns_no_output_even_after_printing_some`).
The existing timeout fixture runs `sleep 30`, which prints nothing, so
it proves the deadline fires but cannot tell "output discarded" from
"there was none".

This is the one clause worth defending hardest, because returning the
partial output is the tempting change: it looks like progress, and a
host that renders it has no way to know the command was cut off
mid-write. A truncated compile error, a half-written file, or a partial
test run would all read as a finished answer. Discarding costs a
re-run, which is cheap; returning costs a wrong conclusion, which is
not.

Saturation is the deliberate opposite: a command that floods output and
is killed reports *saturation* with a capped body, so a host can refuse
it explicitly rather than infer it.
| -32022 | cancelled (supervisor `eve/cancel`, group killed)      |

## What this is not

- Not a sandbox: the command runs with the plugin's uid, env, and
  filesystem access. Approval-before-dispatch is the safety
  boundary; containment is explicitly out of scope.
- Not a TTY: no pty, no interactive input, no signal forwarding
  past the group kill.
- The group kill is Unix-only; elsewhere it is a counted no-op, so
  the timeout arm answers `-32015 "reap failed after kill"` instead
  of `-32021`, and the post-kill reap is bounded by the call's own
  timeout instead of hanging.
- Tests execute only controlled local fixtures (`echo`, `exit`,
  `sleep`, `yes`-style floods); they never run untrusted
  repository commands and never touch user data.
