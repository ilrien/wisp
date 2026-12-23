# Wisp 8-hour soak PASS report (EVE-71 beta exit)

Per `docs/design/beta-exit-v0.md`: the real 8-hour wall-clock run,
launched detached via `dist/soak-8h.sh`; the green tail is the gate
evidence. This report is that evidence, collected for the full
28800s run.

## Reproduction

```sh
bash dist/soak-8h.sh /tmp/soak-8h.log   # run under nohup; goal stays open until the tail shows SOAK PASS
```

Built offline (`--locked`, vendored sources): `soak` plus the
`fixture-good` sibling it locates via `current_exe`, then
`exec "$SOAK" 28800`. No thresholds changed, no code changed for
this run (HEAD `5f7f6cab`).

## Result

```
[1792212373] SOAK PASS iters=3771 accepted=5784728
```

| Check | Evidence |
|---|---|
| Wall-clock | First iter stamp `1792183583` (2026-10-16 20:46:23 UTC) to `SOAK PASS` stamp `1792212373` (2026-10-17 04:46:13 UTC) = 28790s of iter stamps within the 28800s deadline (loop exits when `Instant::now() >= start + 28800s`; stamps mark iteration starts, so the span trails the deadline by the final iteration's runtime, ~10s) |
| Iterations | 3771 (`soak iter` lines), alternating `single-plugin-baseline` x1886 / `multi-plugin-slow-observer` x1885 |
| Breaches | 0 `SOAK FAIL` lines; all 3771 iters `overall: pass` (every verdict row green, including `rss_growth`, `idle_cpu`, `fds_flat`, `storage_within_budget`, `saturation_rejects`, `state_survives`, `snapshot_fails_safe`, `snapshot_publishes`, `observer_converges`, `clean_shutdown`, `missing_measurements`) |
| Accepted ops | 5784728 total across the run |
| Full log | `/tmp/soak-8h.log`, 128215 lines, 3.9M, sha256 `bc5c16a86ab51dba0f4445640db92c5340735eadfb39e2e38790799167ca8d0d` |

No iteration failed its declared thresholds, so per the design
("a breach is signal, never averaged away") there was nothing to
average away: the first breach would have exited nonzero
immediately, and none occurred.

## Relation to alpha-readiness Known limits

`docs/release/alpha-readiness.md` (EVE-51) records that "the
planned 8-hour scenarios have not run". That was true of that
run's snapshot; this report supersedes that limit with the
completed full-duration evidence above. The alpha-readiness
document itself is left untouched as the record of its run.
