# Opt-in Docker sandbox provider (v0)

Status: shipped behind an explicit flag. The default sandbox level stays
`off` and the product's honesty posture is unchanged: **Wisp is not a
sandbox — run untrusted repos in a container**. This provider is the
opt-in container path for `tool/shell` and `!` shell escapes only.

## Level, flags, configuration

| Surface | Shape |
|---|---|
| Sandbox level | `--sandbox docker` (fourth level; `off`, `workspace`, `read-only` unchanged) |
| Image flag | `--sandbox-image <image>` on `wisp exec` |
| Image env | `WISP_SANDBOX_IMAGE` (used when `--sandbox-image` is absent) |
| Network policy env | `WISP_SANDBOX_NETWORK` — only `none` (deny-all) is accepted; the default is `none` |
| Idle window env | `WISP_SANDBOX_IDLE_SECS` — seconds of session idleness before the container is stopped (default 900; `0` disables the idle stop) |
| Default level | still `off`; nothing changes for sessions that do not pass `--sandbox docker` |

There is no image default. Without `--sandbox-image` and without
`WISP_SANDBOX_IMAGE`, the first shell call fails closed with an error
naming both ways to configure an image. The image is never pulled or
built: it must already exist in the local Docker daemon.

## What the Docker level contains

- **`tool/shell` and `!` shell escapes** run inside a Docker container:
  `docker exec` runs `/bin/sh -c <command>` with workdir `/workspace`.
  The host `sh -c` path is not used and there is no silent fallback to
  it.
- **Container network is `none`** (deny-all egress and ingress except
  loopback inside the container) — set at `docker create`. The policy is
  parsed by `NetworkPolicy::parse`: `none` is the default and the only
  accepted value; any other value (an allow-list or host network) is
  refused with an error saying only `none` ships and network allow-lists
  are not shipped.
- **Project mount:** the project root is bind-mounted at `/workspace`
  read-write (the container shell may write build output into it). The
  container is created lazily on the first shell call and reused for the
  rest of the session.
- **Child environment is minimal and explicit:** the `docker exec` argv
  passes only `HOME=/tmp` and a fixed `PATH`
  (`/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin`). No
  host environment variable is forwarded, no host credentials file is
  read by the provider, and no host secret is injected. The image's own
  baked environment is whatever the image ships.
- **What the host still does:** `tool/edit`, `/edit`, previews, and the
  workspace path checks stay on the host resolver exactly as they are
  today (`workspace`-style canonical target + symlink/hardlink refusal).
  Reads, `@mentions`, provider calls, and journal writes stay in the host
  process. Loadout subprocess tools (`bash/run`, `fs/*`, plugins) remain
  ambient and are **not** moved into the container in v0; the Docker
  level contains the host shell only, exactly as `workspace` does.

### Container argv (v0)

```
docker image inspect --format {{.Id}} <image>
docker create --name wisp-sbx-<pid>-<n> --network none --workdir /workspace \
  --env HOME=/tmp --env PATH=<fixed> --volume <root>:/workspace \
  <image> /bin/sh -c "sleep infinity"
docker start <name>
docker inspect --format {{.State.Running}} <name>
docker exec --workdir /workspace --env HOME=/tmp --env PATH=<fixed> \
  <name> /bin/sh -c <command>
docker stop <name>
docker rm --force <name>
```

The image must provide `/bin/sh` and `sleep`.

## Lifecycle and failure paths

1. **Prepare** (session-open preparation step): when the Docker level is
   active and an image is configured, `wisp exec` confirms the image is
   already present in the local daemon with
   `docker image inspect --format {{.Id}} <image>` and journals a
   `prepared` fact. The provider never pulls or builds images: a missing
   image fails closed at prepare with an error saying so, and no
   container is created. With no image configured, prepare is a no-op
   and the refusal stays at the first shell call with the same
   `--sandbox-image` / `WISP_SANDBOX_IMAGE` hint as before.
2. **Create** on the first shell call (`create`, then `start`, then
   `inspect` confirming `true`). Any non-zero exit or a non-`true`
   inspect is a hard failure: the call fails with a `sandbox docker:`
   error, no host shell runs, and any half-started container is removed.
3. **Exec** each shell call through `docker exec` with the same wall
   clock and output caps the host shell uses (`ShellLimits`; truncation
   markers and the `exit <code>` / timed-out verdict format are shared
   with the host path). Control operations (`image inspect`, `create`,
   `start`, `inspect`, `stop`, `rm`) are bounded at 30 seconds and 8 KiB.
4. **Idle stop and resume:** after a turn settles, the session sweeps
   the idle window (default 900 seconds from the last shell call, set
   by `WISP_SANDBOX_IDLE_SECS`; `0` disables it) through a clock seam.
   When the window has elapsed the container is stopped with
   `docker stop <name>` and an `idle_stopped` fact is journaled; the
   next shell call resumes the same container with `docker start` plus
   the `inspect` confirmation and journals `resumed`. A failed stop is
   reported and journaled as `stopped: false` and the container stays
   running. A failed resume (start error or a non-`true` inspect) is
   fail-closed: the dead container is removed, the state is cleared, the
   call fails with a `sandbox docker:` error and never falls back to
   the host shell; the following call creates a fresh container.
5. **Delete / `onSessionEnd`:** `docker rm --force <name>` runs at
   session end — normal end, a failed or cancelled turn, an idle-stopped
   container, and the engine's destructor as a backstop for abnormal
   exits (best-effort if the journal is already closed). The close path
   journals the `stopped` fact; removal is idempotent and the stopped
   fact is journaled once per created container. A failed removal is
   reported and journaled as `removed: false`, never silently swallowed.

## Journaled lifecycle facts (`eve/sandbox-lifecycle-v0`)

Every container lifecycle step is a session journal custom frame under
the schema `eve/sandbox-lifecycle-v0`, one JSON object per frame, in
order: `prepared` → `created` → `exec` → `settled` → `idle_stopped` →
`resumed` → `stopped` (repeated for each exec; `idle_stopped` and
`resumed` appear only when the idle window fires).

| Event | Payload fields |
|---|---|
| `prepared` | `v`, `event":"prepared"`, `image`, `network:"none"` |
| `created` | `v`, `event":"created"`, `container`, `image`, `network":"none"` |
| `exec` | `v`, `event":"exec"`, `container`, `command` (excerpt) |
| `settled` | `v`, `event":"settled"`, `container`, `verdict` (`exit N` or the error) |
| `idle_stopped` | `v`, `event":"idle_stopped"`, `container`, `stopped` (bool), optional `error` |
| `resumed` | `v`, `event":"resumed"`, `container` |
| `stopped` | `v`, `event":"stopped"`, `container`, `removed` (bool), optional `error` |

## Driver seam and tests

`crates/cli/src/docker_sandbox.rs` owns the driver seam: a
`DockerDriver` trait that runs one argv, with the production driver
(`std::process::Command`) and a scripted driver used by the offline
gates. Gate tests never need a Docker daemon: they pin the exact argv
shape (image, `--network none`, the project bind, workdir, minimal env),
the exec output/exit mapping, fail-closed create failure with no host
fallback, cleanup on normal end and cancel, the prepare step ordering
and facts, the idle window (manual clock) stop and resume, network
policy parsing, and the journaled lifecycle order. A real-daemon smoke
test exists only as an `#[ignore]`d env-guarded test and is never part
of the default gate.

## Not shipped in v0 (honest gaps)

- **No credential brokering.** Secrets are not injected, proxied, or
  forwarded (no env-name injection either); the provider does not act
  as a firewall.
- **No network allow-lists** — the only policy is `--network none`;
  `WISP_SANDBOX_NETWORK` accepts only `none` and refuses anything else.
- **No image building, pulling, or preparation templates beyond the
  local-image inspection prepare step.** Nothing builds or pulls an
  image, and `eve build` prep does not ship.
- **No Vercel, just-bash, or host sandbox providers.** Hosted execution
  is a standing non-goal; the only provider is the opt-in Docker one.
- **No per-tool or per-call container** — one container per session.
- **No container resource limits** (cpu/memory/pids) beyond the daemon
  defaults; no seccomp/landlock profile beyond Docker's defaults.
- **No loadout/plugin containment** — loadout subprocesses stay on the
  host with ambient user authority.
- **No Windows/macOS Docker-in-Docker guarantees** — the provider shells
  out to the `docker` CLI and requires a reachable daemon.
