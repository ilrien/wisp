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
  loopback inside the container) — set at `docker create`.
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
docker create --name wisp-sbx-<pid>-<n> --network none --workdir /workspace \
  --env HOME=/tmp --env PATH=<fixed> --volume <root>:/workspace \
  <image> /bin/sh -c "sleep infinity"
docker start <name>
docker inspect --format {{.State.Running}} <name>
docker exec --workdir /workspace --env HOME=/tmp --env PATH=<fixed> \
  <name> /bin/sh -c <command>
docker rm --force <name>
```

The image must provide `/bin/sh` and `sleep`.

## Lifecycle and failure paths

1. **Create** on the first shell call (`create`, then `start`, then
   `inspect` confirming `true`). Any non-zero exit or a non-`true`
   inspect is a hard failure: the call fails with a `sandbox docker:`
   error, no host shell runs, and any half-started container is removed.
2. **Exec** each shell call through `docker exec` with the same wall
   clock and output caps the host shell uses (`ShellLimits`; truncation
   markers and the `exit <code>` / timed-out verdict format are shared
   with the host path). Control operations (`create`, `start`,
   `inspect`, `rm`) are bounded at 30 seconds and 8 KiB.
3. **Stop** with `docker rm --force <name>` when the session ends
   normally, fails, or is cancelled: the close path journals the
   `stopped` fact, and the engine also removes the container from its
   own destructor as a backstop (best-effort if the journal is already
   closed). Removal is idempotent and the stopped fact is journaled once
   per created container. A failed removal is reported and journaled as
   `removed: false`, never silently swallowed.

## Journaled lifecycle facts (`eve/sandbox-lifecycle-v0`)

Every container lifecycle step is a session journal custom frame under
the schema `eve/sandbox-lifecycle-v0`, one JSON object per frame, in
order: `created` → `exec` → `settled` → `stopped` (repeated for each
exec).

| Event | Payload fields |
|---|---|
| `created` | `v`, `event":"created"`, `container`, `image`, `network":"none"` |
| `exec` | `v`, `event":"exec"`, `container`, `command` (excerpt) |
| `settled` | `v`, `event":"settled"`, `container`, `verdict` (`exit N` or the error) |
| `stopped` | `v`, `event":"stopped"`, `container`, `removed` (bool), optional `error` |

## Driver seam and tests

`crates/cli/src/docker_sandbox.rs` owns the driver seam: a
`DockerDriver` trait that runs one argv, with the production driver
(`std::process::Command`) and a scripted driver used by the offline
gates. Gate tests never need a Docker daemon: they pin the exact argv
shape (image, `--network none`, the project bind, workdir, minimal env),
the exec output/exit mapping, fail-closed create failure with no host
fallback, cleanup on normal end and cancel, and the journaled lifecycle
order. A real-daemon smoke test exists only as an `#[ignore]`d
env-guarded test and is never part of the default gate.

## Not shipped in v0 (honest gaps)

- **No credential brokering.** Secrets are not injected, proxied, or
  forwarded; the provider does not act as a firewall.
- **No network allow-lists** — the only policy is `--network none`.
- **No image building, pulling, or preparation templates.**
- **No per-tool or per-call container** — one container per session.
- **No container resource limits** (cpu/memory/pids) beyond the daemon
  defaults; no seccomp/landlock profile beyond Docker's defaults.
- **No loadout/plugin containment** — loadout subprocesses stay on the
  host with ambient user authority.
- **No Windows/macOS Docker-in-Docker guarantees** — the provider shells
  out to the `docker` CLI and requires a reachable daemon.
