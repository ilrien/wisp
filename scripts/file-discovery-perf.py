#!/usr/bin/env python3
"""Measure file discovery and mention-picker responsiveness on a large fixture.

This probe builds a temporary 6,000-file Git repository with about 8 MB of
text, then measures the real debug CLI and a 44x16 fullscreen pane:

* cold TUI launch to the first ready frame,
* single-key echo latency (keystroke to visible frame),
* a headless `/find --files` search including process startup,
* submitting `/find --files` in the 44x16 pane and waiting for the result,
* typing the `/` that opens the 6,000-entry mention picker in that pane,
* reopening a session with a multi-turn transcript.

It is intended to run on a quiet runner (`workflow_dispatch`) and prints
one JSON document plus a human-readable summary. `tmux`, `git`, and
`python3` are required.
"""

import argparse
import json
import os
import platform
import resource
import shlex
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

FILE_COUNT = 6000
TEXT_BYTES = 8 * 1024 * 1024
WIDTH, HEIGHT = 44, 16
CLI_NEEDLE = "perf-needle-target"
PTY_NEEDLES = [f"p{index}" for index in range(1, 6)]
PICKER_MARKER = "file-0000.txt"
REPLAY_NEEDLE = "replay-marker-25"
REPLAY_TURNS = 25
ROOT_FILES = 20
TARGET_FILES = 2
BASE_FILES = FILE_COUNT - ROOT_FILES - TARGET_FILES - len(PTY_NEEDLES)
SRC_FILES = FILE_COUNT - ROOT_FILES


def percentile(samples, fraction):
    ordered = sorted(samples)
    if not ordered:
        return 0.0
    rank = max(0, min(len(ordered) - 1, int(round(fraction * (len(ordered) - 1)))))
    return ordered[rank]


def summary(samples):
    return {
        "samples_ms": [round(sample, 1) for sample in samples],
        "min_ms": round(min(samples), 1),
        "median_ms": round(statistics.median(samples), 1),
        "p95_ms": round(percentile(samples, 0.95), 1),
        "max_ms": round(max(samples), 1),
    }


def clean_env(home, extra=None):
    original_home = os.environ.get("HOME", "")
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        "HOME": str(home),
        "LANG": os.environ.get("LANG", "C.UTF-8"),
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_CONFIG_GLOBAL": str(home / "missing-gitconfig"),
        "RUSTUP_HOME": os.environ.get(
            "RUSTUP_HOME", os.path.join(original_home, ".rustup")
        ),
        "CARGO_HOME": os.environ.get(
            "CARGO_HOME", os.path.join(original_home, ".cargo")
        ),
    }
    if extra:
        env.update(extra)
    return env


def run_checked(argv, cwd=None, env=None, timeout=120):
    result = subprocess.run(
        argv,
        cwd=cwd,
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=timeout,
    )
    if result.returncode != 0:
        raise RuntimeError(
            f"command failed ({result.returncode}): {argv}\n"
            f"stdout: {result.stdout.decode(errors='replace')[-2000:]}\n"
            f"stderr: {result.stderr.decode(errors='replace')[-2000:]}"
        )
    return result


def write_fixture(root, git_env):
    project = root / "project"
    project.mkdir(parents=True)
    run_checked(["git", "init", "--quiet"], cwd=project, env=git_env)
    (project / ".gitignore").write_text("generated/\n*.ignored\n", encoding="utf-8")
    generated = project / "generated"
    generated.mkdir()
    (generated / "search-hit.generated").write_text(
        "generated file that must stay out of mention results\n", encoding="utf-8"
    )
    source = project / "src"
    source.mkdir()
    per_file = TEXT_BYTES // FILE_COUNT
    pad_line = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789\n"
    pad_block = pad_line * 24

    def file_body(extra=""):
        head = f"{extra}\n" if extra else ""
        padding = pad_block[: max(0, per_file - len(head))]
        return head + padding

    root_count = ROOT_FILES
    target_count = TARGET_FILES
    pty_count = len(PTY_NEEDLES)
    base_count = BASE_FILES
    assert base_count > 0
    total_bytes = 0
    for index in range(root_count):
        body = file_body()
        total_bytes += len(body)
        (project / f"root-{index:03}.txt").write_text(body, encoding="utf-8")
    for index in range(base_count):
        body = file_body()
        total_bytes += len(body)
        (source / f"file-{index:04}.txt").write_text(body, encoding="utf-8")
    for index in range(target_count):
        body = file_body(CLI_NEEDLE)
        total_bytes += len(body)
        (source / f"zz-target-{index + 1:02}.txt").write_text(body, encoding="utf-8")
    for index, needle in enumerate(PTY_NEEDLES, start=1):
        body = file_body(needle)
        total_bytes += len(body)
        (source / f"zz-pty-{index}.txt").write_text(body, encoding="utf-8")
    (project / "local.ignored").write_text("ignored\n", encoding="utf-8")
    run_checked(["git", "add", "-A"], cwd=project, env=git_env)
    tracked = run_checked(
        ["git", "ls-files", "-z"], cwd=project, env=git_env, timeout=60
    ).stdout
    entries = [entry for entry in tracked.split(b"\0") if entry]
    visible = len([entry for entry in entries if entry != b".gitignore"])
    return project, {
        "files": FILE_COUNT,
        "src_files": SRC_FILES,
        "bytes": total_bytes,
        "visible_git_files": visible,
    }


def measure_cli(binary, project, root, home, repeats):
    env = clean_env(home)
    warmup_root = root / "cli-warmup"
    run_checked(
        [
            str(binary),
            "exec",
            "--session-root",
            str(warmup_root),
            "--",
            f"/find --files {CLI_NEEDLE}",
        ],
        cwd=project,
        env=env,
        timeout=60,
    )
    samples = []
    for index in range(repeats):
        session = root / f"cli-session-{index}"
        started = time.perf_counter()
        result = run_checked(
            [
                str(binary),
                "exec",
                "--session-root",
                str(session),
                "--",
                f"/find --files {CLI_NEEDLE}",
            ],
            cwd=project,
            env=env,
            timeout=60,
        )
        elapsed_ms = (time.perf_counter() - started) * 1000.0
        output = result.stdout.decode(errors="replace")
        if "src/zz-target-01.txt:1:" not in output or CLI_NEEDLE not in output:
            raise RuntimeError(f"CLI search output missing expected hit:\n{output[-2000:]}")
        samples.append(elapsed_ms)
    peak_rss = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
    return summary(samples), peak_rss


def tmux(*args, check=True):
    return subprocess.run(
        ["tmux", *args],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=30,
        check=check,
    )


def capture(session):
    result = subprocess.run(
        ["tmux", "capture-pane", "-p", "-t", session],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=10,
    )
    if result.returncode != 0:
        return ""
    return result.stdout


def wait_for(session, needle, timeout=30.0, absent=False):
    deadline = time.perf_counter() + timeout
    while True:
        pane = capture(session)
        matched = needle in pane
        if matched != absent:
            return pane
        if time.perf_counter() >= deadline:
            raise RuntimeError(
                f"timed out waiting for {needle!r} (absent={absent}) in pane:\n{pane}"
            )
        time.sleep(0.005)


def send_literal(session, text):
    tmux("send-keys", "-t", session, "-l", text)


def type_text(session, text, delay=0.015):
    for character in text:
        send_literal(session, character)
        time.sleep(delay)


def send_key(session, key):
    tmux("send-keys", "-t", session, key)


def start_pane(session, cwd, binary, env, extra_args=()):
    assignments = " ".join(
        f"{key}={shlex.quote(value)}" for key, value in sorted(env.items())
    )
    args = " ".join(shlex.quote(str(arg)) for arg in extra_args)
    script = (
        f"cd {shlex.quote(str(cwd))} || exit; saved_mode=$(stty -g); export saved_mode; "
        f"env {assignments} {shlex.quote(str(binary))} tui {args}; status=$?; "
        '[ "$(stty -g)" = "$saved_mode" ] || status=99; '
        'printf "__WISP_EXIT__%d__" "$status"; sleep 300'
    )
    tmux(
        "new-session",
        "-d",
        "-s",
        session,
        "-x",
        str(WIDTH),
        "-y",
        str(HEIGHT),
        "-c",
        str(cwd),
        "sh",
        "-c",
        script,
    )


def stop_pane(session):
    tmux("kill-session", "-t", session, check=False)
    deadline = time.perf_counter() + 5.0
    while time.perf_counter() < deadline:
        probe = tmux("has-session", "-t", session, check=False)
        if probe.returncode != 0:
            return
        time.sleep(0.02)


def pty_env(root, home):
    scratch = root / "pty-scratch"
    scratch.mkdir(exist_ok=True)
    return clean_env(
        home,
        {
            "WISP_HISTORY_FILE": str(scratch / "history.txt"),
            "WISP_CREDENTIALS_FILE": str(scratch / "credentials.env"),
        },
    )


def measure_cold_launch(binary, root, home, repeats):
    env = pty_env(root, home)
    # Warm the profile once with a launch that is not a sample.
    warm_dir = root / "launch-warm"
    warm_dir.mkdir()
    (warm_dir / "note.txt").write_text("ready\n", encoding="utf-8")
    session = f"wisp-perf-warm-{os.getpid()}"
    start_pane(session, warm_dir, binary, env)
    try:
        wait_for(session, "Enter to send")
    finally:
        stop_pane(session)
    samples = []
    for index in range(repeats):
        launch_dir = root / f"launch-{index}"
        launch_dir.mkdir()
        (launch_dir / "note.txt").write_text("ready\n", encoding="utf-8")
        session = f"wisp-perf-launch-{index}-{os.getpid()}"
        started = time.perf_counter()
        start_pane(session, launch_dir, binary, env)
        try:
            wait_for(session, "Enter to send")
        finally:
            stop_pane(session)
        samples.append((time.perf_counter() - started) * 1000.0)
    return summary(samples)


def measure_keystrokes(binary, root, home, repeats):
    env = pty_env(root, home)
    project = root / "stroke-proj"
    project.mkdir()
    (project / "note.txt").write_text("ready\n", encoding="utf-8")
    session = f"wisp-perf-stroke-{os.getpid()}"
    start_pane(session, project, binary, env)
    samples = []
    try:
        wait_for(session, "Enter to send")
        candidates = list("zqjxkvwy0123456789")
        for index in range(repeats):
            pane = capture(session)
            marker = next(
                (candidate for candidate in candidates if candidate not in pane),
                candidates[index % len(candidates)],
            )
            started = time.perf_counter()
            send_literal(session, marker)
            wait_for(session, marker, timeout=10.0)
            samples.append((time.perf_counter() - started) * 1000.0)
            send_key(session, "BSpace")
            wait_for(session, marker, timeout=10.0, absent=True)
    finally:
        stop_pane(session)
    return summary(samples)


def measure_pty_search(binary, project, root, home, repeats):
    env = pty_env(root, home)
    session = f"wisp-perf-search-{os.getpid()}"
    start_pane(session, project, binary, env)
    samples = []
    try:
        wait_for(session, "Enter to send")
        for index, needle in enumerate(PTY_NEEDLES[:repeats], start=1):
            query = f"/find --files {needle}"
            type_text(session, query)
            wait_for(session, needle, timeout=15.0)
            started = time.perf_counter()
            send_key(session, "Enter")
            wait_for(session, f"zz-pty-{index}.txt:1:", timeout=20.0)
            samples.append((time.perf_counter() - started) * 1000.0)
    finally:
        stop_pane(session)
    return summary(samples)


def measure_picker(binary, project, root, home, repeats):
    env = pty_env(root, home)
    samples = []
    for index in range(repeats):
        shutil.rmtree(project / ".wisp-chat", ignore_errors=True)
        session = f"wisp-perf-picker-{index}-{os.getpid()}"
        start_pane(session, project, binary, env)
        try:
            wait_for(session, "Enter to send")
            type_text(session, "@src")
            wait_for(session, "@src/", timeout=15.0)
            started = time.perf_counter()
            send_literal(session, "/")
            wait_for(session, f"@src/{PICKER_MARKER}", timeout=20.0)
            samples.append((time.perf_counter() - started) * 1000.0)
        finally:
            stop_pane(session)
    return summary(samples)


def measure_replay(binary, root, home, repeats):
    env = pty_env(root, home)
    samples = []
    for index in range(repeats):
        project = root / f"replay-{index}"
        project.mkdir()
        (project / "note.txt").write_text("ready\n", encoding="utf-8")
        session_root = project / ".wisp-chat"
        for turn in range(1, REPLAY_TURNS + 1):
            prompt = REPLAY_NEEDLE if turn == REPLAY_TURNS else f"replay-turn-{turn}"
            result = run_checked(
                [
                    str(binary),
                    "exec",
                    "--demo",
                    "--session-root",
                    str(session_root),
                    "--",
                    prompt,
                ],
                cwd=project,
                env=env,
                timeout=60,
            )
            if turn == REPLAY_TURNS and REPLAY_NEEDLE not in result.stdout.decode(
                errors="replace"
            ):
                raise RuntimeError("demo transcript marker missing from exec output")
        session = f"wisp-perf-replay-{index}-{os.getpid()}"
        started = time.perf_counter()
        start_pane(session, project, binary, env)
        try:
            wait_for(session, "Resumed session", timeout=30.0)
        finally:
            stop_pane(session)
        samples.append((time.perf_counter() - started) * 1000.0)
    return summary(samples)


def environment_report():
    loadavg = os.getloadavg()
    cpu_model = ""
    try:
        with open("/proc/cpuinfo", encoding="utf-8") as handle:
            for line in handle:
                if line.startswith("model name"):
                    cpu_model = line.split(":", 1)[1].strip()
                    break
    except OSError:
        pass
    mem_total_kib = None
    try:
        with open("/proc/meminfo", encoding="utf-8") as handle:
            for line in handle:
                if line.startswith("MemTotal:"):
                    mem_total_kib = int(line.split()[1])
                    break
    except OSError:
        pass
    git_version = subprocess.run(
        ["git", "--version"], capture_output=True, text=True, check=False
    ).stdout.strip()
    tmux_version = subprocess.run(
        ["tmux", "-V"], capture_output=True, text=True, check=False
    ).stdout.strip()
    return {
        "revision": os.environ.get("GITHUB_SHA", "local"),
        "platform": platform.platform(),
        "machine": platform.machine(),
        "logical_cpus": os.cpu_count(),
        "cpu_model": cpu_model,
        "mem_total_kib": mem_total_kib,
        "loadavg": [round(value, 2) for value in loadavg],
        "git": git_version,
        "tmux": tmux_version,
    }


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", required=True, help="path to the built wisp binary")
    parser.add_argument("--repeats", type=int, default=7)
    parser.add_argument("--pty-repeats", type=int, default=5)
    parser.add_argument("--budget-cli-ms", type=float, default=None)
    parser.add_argument("--budget-pty-search-ms", type=float, default=None)
    parser.add_argument("--budget-picker-ms", type=float, default=None)
    parser.add_argument("--budget-launch-ms", type=float, default=None)
    parser.add_argument("--budget-keystroke-ms", type=float, default=None)
    parser.add_argument("--budget-replay-ms", type=float, default=None)
    args = parser.parse_args()
    binary = os.path.abspath(args.binary)
    if not os.path.isfile(binary):
        raise SystemExit(f"binary not found: {binary}")
    for tool in ("tmux", "git"):
        if shutil.which(tool) is None:
            raise SystemExit(f"required tool not on PATH: {tool}")

    environment = environment_report()
    with tempfile.TemporaryDirectory(prefix="wisp-file-discovery-perf-") as temp:
        root = Path(temp)
        home = root / "home"
        home.mkdir()
        git_env = clean_env(home)
        project, fixture = write_fixture(root, git_env)
        fixture["bytes_mib"] = round(fixture["bytes"] / (1024 * 1024), 2)

        cli, peak_rss = measure_cli(binary, project, root, home, args.repeats)
        launch = measure_cold_launch(binary, root, home, args.pty_repeats)
        keystroke = measure_keystrokes(binary, root, home, args.pty_repeats)
        pty_search = measure_pty_search(binary, project, root, home, args.pty_repeats)
        shutil.rmtree(project / ".wisp-chat", ignore_errors=True)
        picker = measure_picker(binary, project, root, home, args.pty_repeats)
        replay = measure_replay(binary, root, home, min(3, args.pty_repeats))

    after_load = [round(value, 2) for value in os.getloadavg()]
    environment["loadavg_after"] = after_load
    measurements = {
        "cli_find_files": cli,
        "tui_cold_launch": launch,
        "tui_keystroke_to_frame": keystroke,
        "tui_pty_search_submit_to_result": pty_search,
        "tui_picker_open": picker,
        "tui_transcript_replay": replay,
    }
    budgets = {
        "cli_find_files": args.budget_cli_ms,
        "tui_cold_launch": args.budget_launch_ms,
        "tui_keystroke_to_frame": args.budget_keystroke_ms,
        "tui_pty_search_submit_to_result": args.budget_pty_search_ms,
        "tui_picker_open": args.budget_picker_ms,
        "tui_transcript_replay": args.budget_replay_ms,
    }
    failures = []
    for name, budget in budgets.items():
        if budget is not None and measurements[name]["median_ms"] > budget:
            failures.append(
                f"{name}: median {measurements[name]['median_ms']} ms exceeds budget {budget} ms"
            )
    report = {
        "environment": environment,
        "fixture": fixture,
        "measurements": measurements,
        "budgets_ms": {key: value for key, value in budgets.items() if value is not None},
        "peak_child_rss_kib": peak_rss,
        "method": {
            "cli": "wall clock of one debug `wisp exec -- /find --files` process, fresh session root",
            "pty": f"{WIDTH}x{HEIGHT} tmux pane; tmux capture-pane polling at ~5 ms",
            "picker": f"@src then measured '/' opening the {SRC_FILES}-file src directory menu",
            "replay": f"{REPLAY_TURNS}-turn demo session opened in a 44x16 pane to the resumed-session frame",
        },
        "failures": failures,
    }
    print("=== file discovery responsiveness ===")
    print(json.dumps(report, indent=2, sort_keys=True))
    if failures:
        for failure in failures:
            print(f"BUDGET FAIL: {failure}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
