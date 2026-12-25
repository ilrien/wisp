# Declarative script plugins (skills `run`, v0)

## Scope

Skill tools stay descriptors by default. A tool that declares a `run:`
frontmatter field additionally names an executable script inside its
own skill directory, and `skills::run_skill_tool` executes it.
No build step, no registry import, no new manifest shape: the same
`SkillTool` the approval catalog already projects, now with an
executor. Implementation: `crates/skills/src/script.rs`.

## Declaration

In `tools/<name>.md` frontmatter (or a structured `tools:` item in
`SKILL.md`):

```md
---
name: summarize
description: Summarize release notes.
run: summarize.sh
---
```

`run` is a relative normal path (`summarize.sh`,
`scripts/summarize.sh`): never absolute, never containing `..` or
backslashes, at most 128 bytes. It resolves under the skill
directory. Symlinks are refused; the target must be a regular
file at parse time (missing or swapped targets are malformed skills
or runtime errors, never silent mis-execution); both checks are
pinned by `run_ref_symlink_targets_are_refused_at_parse_and_run`,
which refuses a symlinked target at parse, a directory named as
the script, and a real executable swapped for a symlink after
discovery. Parse-time checks are portable; the executable bit is
required at run time on Unix.

## Execution contract

*On the fixtures behind this section.* The exec'ing fixtures run under
one module-level lock. A full-workspace run intermittently failed two of
them with `ETXTBSY` on the script they had just written, in different
directories at the same moment; the mechanism was never identified, and
it did not reproduce in isolation or under synthetic load, only with the
whole tree competing. Serialising them is a mitigation the crate already
uses elsewhere (`lib.rs`'s install tests), not a diagnosed fix, and it
costs about a second — worth saying plainly, because a suite that hides
its own flakiness behind "only under load" is a suite nobody should
trust.

- Working directory is the skill directory. The environment is
  inherited: process env, including secrets, is visible to scripts
  by construction. Operators who run untrusted skills accept this.
- Params arrive as UTF-8 JSON on stdin (at most 1 MiB). The cap is
  checked **first** — before the tool is even resolved — so an
  oversize body is refused with the limit in the error and never
  reaches a spawn; it is refused, never silently truncated
  (`an_oversize_param_blob_is_refused_before_the_script_ever_starts`,
  which pins the 1 MiB, requires the refused call to leave no trace of
  a process, and reads a full 1 MiB back out of the script's stdin on
  the accepted side).
- Stdout (at most 1 MiB, matching the v0 frame cap) is the result
  bytes. Stderr is captured to `MAX_SCRIPT_STDERR_BYTES` (4 KiB) of
  *bytes read*, plus one overshoot byte the drainer keeps so a
  full pipe never blocks the child; it is then decoded
  `from_utf8_lossy`, so the excerpt a caller sees is not bounded by
  4 KiB of `String`: 4 KiB of invalid UTF-8 decodes to three bytes
  per replacement character (12 KiB observed). Pinned by
  `stderr_excerpt_is_a_lossy_decode_of_a_capped_byte_read`.
- Exit 0 succeeds. Any other exit fails with the code and stderr
  excerpt attached. Past the deadline (default 30 s, cap 600 s) the
  child is killed and the call fails as a timeout. The deadline is
  mandatory and bounded on both ends: a zero duration is refused
  rather than read as "no deadline", and so is anything past 600 s,
  both **before** the spawn — so an untrusted script is never run
  unwatched, and both refusals name the `1..=600s` range
  (`a_script_never_runs_without_a_bounded_deadline`, which pins both
  documented numbers, requires the refusals to leave no trace on disk,
  and runs a script under the documented maximum so the accepted side
  is covered too). On Unix the script
  runs in its own process group and timeout cleanup kills that ordinary
  descendant group before reaping the direct child; a descendant that
  deliberately creates a new session can still escape, so this is not
  a sandbox.
- Descendants that outlive the child holding its pipes open cannot
  hang the caller: pipes drain with a short reap grace (5 s), and the
  result is then marked truncated. The drainer posts a pipe's bytes
  only at EOF, so **truncation is per pipe and all-or-nothing**: a
  pipe that reaches EOF keeps its bytes, and the pipe held open past
  the grace contributes *nothing*, not a prefix. A script whose
  descendant holds stdout open yields an empty result, not a partial
  one. Pinned by `orphaned_descendant_marks_truncated_and_drops_its_pipe`.

## CLI

```sh
wisp skills run <skill> <tool> [skill-root] [--params <json>] [--timeout <secs>]
```

Result bytes go to stdout verbatim (they need not be UTF-8);
diagnostics go to stderr. Exit 0 on success, 1 on script failure,
2 on usage errors.

## CLI trust and deny gates (RD-27)

The argv entry points answer to the same authority model as the
session. A skill root inside the project follows the project's trust
decision: `/trust never` refuses `wisp skills list` and `wisp skills run`
for repo-local roots with the same wording the session uses
(`project untrusted: skills disabled (/trust always to load them)`),
while an explicit root outside the project is the operator's own choice
and is never project content. Before the script spawns, `wisp skills run`
checks policy headless: exact `policy.deny_tools` names
(`skill/<skill>/<tool>`) refuse the call before `run_skill_tool`
executes anything, exactly like a session's hard denies. Skill tool
params are freeform JSON by contract, so the argv gate applies the
exact-name denies and leaves schema validation to the script.

## Non-goals

- Long-running or interactive scripts (the deadline always applies).
- Windows script execution semantics (direct spawn needs a
  host-executable file; document the gap rather than emulating it).
- Approval grants: `allowed-tools` metadata and the approval catalog
  are unchanged; this crate adds execution, not authorization.
