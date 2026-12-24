# File-discovery responsiveness budgets (v0)

Status: measured quiet-host baseline and declared CI thresholds for file
discovery at repository scale (readiness tasklist order 4, RD-31 and RD-34).
This is a debug-build baseline from one dedicated runner, not a comparative
benchmark or a release SLA.

## Dataset and harness

`python3 scripts/file-discovery-perf.py --binary target/debug/wisp` builds a
fresh temporary Git repository with 6,000 files and 8,388,000 bytes (8.0 MiB)
of ASCII text: 20 files at the root and 5,980 under `src/` (5,973 base files,
two search-target files, and five narrow-pane search files). A `.gitignore`,
a generated ignored file, and an ignored `*.ignored` file sit beside the 6,000
visible files; all 6,000 visible files are staged in Git.

The probe measures the real debug binary:

- **CLI search**: wall clock of one `wisp exec -- /find --files perf-needle-target`
  process with a fresh session root, including process startup. The needle is
  only in the tail target files, so the search reads the whole fixture.
- **TUI cold launch**: spawn to the first ready `Enter to send` frame in a
  fresh 44×16 tmux pane.
- **Keystroke to frame**: one typed character to the rendered composer frame
  in the same pane.
- **Pane search**: Enter on `/find --files pN` to the visible result line in
  44×16.
- **Picker open**: type `@src`, then measure the `/` keystroke that switches
  the mention picker from the directory candidate to the 5,980-file `src/`
  menu.
- **Transcript replay**: a 25-turn demo session opened in 44×16 to the
  resumed-session frame.

The harness polls `tmux capture-pane` at about 5 ms intervals, so pane
latencies include tmux capture and polling overhead. The workflow
`.github/workflows/file-discovery-perf.yml` builds the debug CLI and the
`wisp-fs`/`wisp-bash`/`wisp-git` companions, waits for the one-minute load
average to fall below 0.5 after the build, and then runs the probe. It is
`workflow_dispatch` rather than a push job so the measurement is not competing
with the workspace gates.

## Quiet-host baseline · 2026-12-24

Run `51596167250` at revision `fe555376`, GitHub Actions `ubuntu-latest`
(Linux 7.0.0-1024-azure, x86-64, 4 logical CPUs, AMD EPYC 9V74, 16,366,600 KiB
memory, tmux 3.6, git 2.56.1). Load average was 0.48/0.60/0.27 before and
0.44/0.59/0.27 after the run.

| Metric | Samples (ms) | Median | p95 / max | Declared median budget |
| --- | --- | --- | --- | --- |
| CLI `/find --files` including startup (7) | 167.3, 168.3, 168.9, 170.0, 173.2, 183.4, 268.4 | 170.0 ms | 268.4 ms | 250 ms |
| 44×16 submit-to-visible search (5) | 191.6, 191.7, 192.5, 193.1, 193.9 | 192.5 ms | 193.9 ms | 300 ms |
| 44×16 mention picker open over 5,980 files (5) | 19.5, 19.5, 19.7, 19.8, 19.9 | 19.7 ms | 19.9 ms | 150 ms |
| TUI cold launch (5) | 38.0, 38.3, 38.4, 39.2, 96.9 | 38.4 ms | 96.9 ms | 150 ms |
| Keystroke to rendered frame (5) | 4.5, 4.6, 4.6, 4.7, 5.7 | 4.6 ms | 5.7 ms | 50 ms |
| 25-turn transcript replay (3) | 53.9, 54.6, 55.0 | 54.6 ms | 55.0 ms | 300 ms |

Peak child RSS observed across the CLI runs was 19,744 KiB on Linux
(`RUSAGE_CHILDREN`). The fixture recorded 6,000 files, 5,980 under `src/`,
and 8,388,000 bytes (8.0 MiB).

Two changes from the audit baseline matter for these numbers. Mention
completion now asks Git once per batch of up to 256 candidates
(`git check-ignore --no-index -z --stdin`) instead of spawning one
`git check-ignore` process per candidate; the web picker also defers
survivability checks until after ranking and truncation. The sparse-tree
coding-loadout preflight now checks the shipped `wisp-fs`/`wisp-bash`/`wisp-git`
binary names rather than looking for package names and spawning `cargo` on
every session start. Before that preflight fix, an earlier run observed a
248.2 ms CLI median and 372,836 KiB peak child RSS.

Median budgets are deliberately on the median rather than the tail: shared
CI runners occasionally show a single tail sample (the CLI 268.4 ms sample
and cold-launch 96.9 ms sample above) without changing the baseline. The
workflow fails if any median exceeds its declared budget.

## Deterministic regression run in CI

The wall-clock probe runs on demand. Every push runs the scale-free regression
cases in the workspace suite:

- `narrow_mention_picker_batches_git_ignore_checks_into_one_git_call` opens the
  picker in a 44×16 pane over 80 files and asserts exactly one `git
  check-ignore` invocation.
- `the_mention_picker_hides_git_ignored_files` covers `.gitignore` and
  `.git/info/exclude` filtering for terminal completion.
- `web_mentions_list_both_sources_and_refuse_unknown_references` covers Git
  ignore filtering and quote round-tripping for the browser composer picker.
- `repository_search_reports_worktree_lines_and_excludes_ignored_and_secret_files`
  and `bare_wisp_cancels_a_repository_search_and_accepts_the_next_query` cover
  `/find --files` results, ignored/binary/secret exclusions, and Escape
  cancellation in a 44×16 pane.
- The coding-session loopback fixture checks `tool/search` results and
  exclusions through the model's correlated tool result.

## Scope and open limits

These are Linux x86-64 debug-build measurements in tmux. Release builds,
other platforms, and live/paid provider flows are outside this baseline.
Bounded tool/fleet capacity and its quiet-host fleet repeat remain covered by
the fleet/soak gates and the open item in `docs/audit-2026-11-26.md`; this
budget closes the file-discovery and picker latency portion of RD-31.
