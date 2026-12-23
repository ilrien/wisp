# Git plugin v0 (`wisp-git`)

First-party subprocess plugin for read-only repository
inspection through the production plugin protocol. Three methods
— `git/status`, `git/diff`, `git/log` — all bounded, all
structured, none capable of changing identity, branches, or
remote state: the plugin only ever runs `status`, `diff`, and
`log` and never passes config-writing flags
(`no_git_invocation_carries_a_config_flag_or_a_network_subcommand`).

**What argv hygiene cannot reach: the repository's own config.** Git
reads `.git/config` while running, so a repository can set
`core.fsmonitor`, `core.pager`, `core.sshCommand` or `credential.helper`
and have `status`, `diff` and `log` invoke them — none of which this
plugin passes on the command line, and none of which it can prevent by
refusing flags. A repository-configured monitor that outlives the direct
child and holds the pipes is a real case rather than a hypothetical one.

What bounds it is the call deadline, not the argv: the plugin reports
`-32021` with the deadline as the stated cause rather than hanging or
returning a partial result
(`a_configured_helper_cannot_defeat_the_call_deadline`). So the honest
posture is a bounded wait, not containment — a repository can still make
these calls slow, and a caller that configures git on untrusted
repositories should treat the timeout as the limit of what is promised.

Both halves are pinned, and the second is observed rather than
inspected. The operation surface is fixed by
`manifest_matches_served_methods`; the flags are caught at the boundary
by pointing the plugin at a stand-in git that records its own argv and
reading back every invocation. A wrapper, an environment variable, or a
helper that prepends a flag would all be caught there and none would be
caught by reading the call sites.

Config-writing flags (`-c`, `--global`, `--system`) are the ones that
matter. Any of them lets an invocation rewrite the user's git
configuration — an alias, a credential helper, a `core.pager` that runs
something — and that change is persistent, outlives the process, and
applies to every later git command the user runs. It is also the natural
first thing to add to a plugin that wants to look up a default branch or
a pager setting, so it is the change most likely to arrive by accident.
Network subcommands (`fetch`, `pull`, `push`, `clone`) are checked in
the same pass: all of them reach a remote, and this project ships no
network distribution of any kind.

## Invocation

`wisp-git <absolute-git-binary>`: the git path is an argv, never
resolved via `PATH` inside the plugin (tests locate it through
`PATH`; production hosts pin it). Every call takes an absolute
`repo` path to an existing directory; anything else is refused
before any process spawns.

Every spawn sets `GIT_OPTIONAL_LOCKS=0` (status never refreshes
the index), `GIT_TERMINAL_PROMPT=0` (never prompts for
credentials), and passes `--no-pager`. Stdin is `/dev/null`.

The index half is the load-bearing one and is asserted
(`a_status_call_never_refreshes_the_index`): git refreshes by
renaming a lock file over `.git/index`, so a refresh replaces the
index even when the bytes are identical, and that replacement is what
the test watches for. The read-only snapshot in the other tests does
not cover it — it checks `HEAD`, branch, remotes, and global config,
none of which an index refresh moves. The test runs a bare
`git status` over the same staled cache first and requires it to
replace the index, so the fixture cannot quietly stop being able to
provoke a refresh.

## Methods

`git/status {repo} -> header + porcelain body`

- Runs `git status --porcelain=v1 -z --untracked-files=all
  --branch`, NUL-split and re-emitted newline-delimited.
- First line is a header:
  `branch=<name|detached> upstream=<name|none> ahead=N behind=M
  conflicts=N`, where `conflicts` counts unmerged (`U`-bearing)
  entries. Rename entries keep porcelain's `old -> new` shape.
- Body capped at `MAX_OUTPUT_BYTES = 32768`; past the cap the
  call succeeds with the capped prefix plus a trailing
  `\n[wisp-git: output truncated at 32768 bytes]\n` marker.
  The prefix is a prefix of the rendered body, so the header line is
  first and always survives, and the cut stops at a line boundary:
  a capped status drops a whole porcelain entry rather than half a
  filename. The delivered body is therefore at most the cap,
  with the marker budgeted inside it,
  (`every_verb_caps_its_output_at_max_output_bytes`, which pins the
  constant, floods `status` with untracked files, and checks the
  capped prefix against it).

`git/diff {repo, staged?, path?} -> unified diff`

- Runs `git diff --no-color --no-ext-diff --no-textconv [--cached]
  [-- path]`. `--no-textconv` is load-bearing: without it a
  repository-configured textconv driver would run as code.
  `staged` defaults false; `path`, when given, is one literal
  pathspec. The plugin emits `--` before it, so a caller-supplied
  value that looks like an option is inert — `--stat` or `--cached`
  passed as `path` selects nothing rather than switching git's output
  mode (`a_diff_path_is_literal_and_cannot_become_a_git_option`).
  The value is passed through verbatim, so git's own pathspec rules
  still apply; note these are not shell rules, since git's `*`
  matches across directories.
- Same 32768-byte cap and truncation marker, and here "capped
  prefix" is literal: one commit whose subject is longer than the
  cap has no interior newline to cut back to, so the reply is
  byte-for-byte the head of what git printed, then the marker.

`git/log {repo, limit?} -> oneline list`

- Runs `git log --format=%H %s -n <limit>`, `limit` default 20,
  range `1..=100`. One `OID subject` line per commit; same cap
  and marker (a single huge subject can trip it). Both ends of the
  range and the default are pinned by
  `git_log_honours_its_default_and_accepts_both_range_ends` on a
  26-commit repo: omitting `limit` returns 20, `1` returns one
  commit, `100` returns all 26 — the outside of the range is covered
  separately by `bounds_and_taxonomy`, and between them an
  off-by-one range or a default wired to the maximum cannot pass.
  The cap on this verb is covered by
  `every_verb_caps_its_output_at_max_output_bytes`, which trips it
  with a single oversized subject as the doc describes.

## Errors

`-32010` is one code for two conditions an operator has to tell apart,
so the message distinguishes them: `repo missing: <path>` when the
path is not a directory, refused **before any git runs**; and
`not-a-repo: <path>` when the path exists but is not a repository,
detected by spawning git and reading back exit 128/129 (or a signal)
with "git repository" on stderr. Both paths are folded to the frame
token alphabet and capped at 400 chars like every other diagnostic
here (`not_found_distinguishes_a_missing_path_from_a_non_repository`,
which also pins that the split is the same for all three verbs).

| Code   | Meaning                                              |
| ------ | ---------------------------------------------------- |
| -32601 | unknown method                                       |
| -32602 | malformed params (bad limit, bad flag, `timeout_ms` out of range) |

`repo` is optional and names the project directory: an absolute path, or
a path relative to the plugin's working directory (the project the host
launched it in). Omitted, it defaults to that working directory, so
`git/status` can be called with no parameters at all. A model is never
told the absolute path, so the default and the relative form are the only
spellings it can produce; a path that does not exist is `-32010`
not-found.
| -32010 | not-found, two distinguishable causes (see above)     |
| -32015 | io (spawn/kill/reap failure)                         |
| -32020 | git-failed (`git failed(N): <token-safe head>`)      |
| -32021 | timeout (child killed, bounded reap)                 |

All three verbs take an optional integer `timeout_ms`, default
`30000`, range `1..=300000`. Outside the range it is refused as
`-32602` malformed params — a bad deadline is never reported as a
timeout, and never reaches git. `1` is inside the range and is
accepted even though a real command may then exceed it, which is why
the lower-bound assertion is that `1` is *not* refused rather than
that it times out
(`git_timeout_ms_honours_its_range_and_default`). Past the deadline
the child is killed and the call answers `-32021`.

Exit diagnostics reuse the `wisp-bash` lesson: stderr heads are
sanitized to the frame token alphabet, because raw newlines fail
`Frame::validate` and surface as `-32603`. The caller-controlled repo
path is sanitized on the same two `-32010` branches
(`not-a-repo` after the spawn, `repo missing` before it), because a
directory named `qu"ote` is legal and its name reached the message
raw until `a_hostile_repo_path_still_answers_not_found` pinned it.
A raw control byte never arrives — the params parser refuses it as
`-32602 raw control in string` — so a newline reaches the plugin only
as the `\n` escape, which decodes to the byte the frame cannot carry.

## What this is not

- Not a sandbox and not a mutator: read-only verbs only; the
  approval gate is the boundary. Workdir-scoped reads still run
  with the plugin's uid.
- No commit/hash/branch/remote commands in v0 (`log` shows OIDs
  but takes no revisions; `diff` takes no revisions; there is no
  `show`, `checkout`, `fetch`, or `push`).
- No cancellation events in v0: every git verb completes inside
  the call deadline (default 30 s); supervisor-escalated kill
  remains the backstop. The objective's fixture list needs no
  cancel semantic.
- Tests build only temporary repositories under `temp_dir` with
  repo-local test identity (`-c` flags on the fixture commands,
  never `--global`) and assert `HEAD`, branch, remotes, and
  global config are unchanged by plugin calls.
