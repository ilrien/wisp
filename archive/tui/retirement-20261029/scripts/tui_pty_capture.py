#!/usr/bin/env python3
"""Capture the shipped binary's raw pty output, for the terminal-parity audit.

`docs/reviews/tui-parity-audit.md` asks what escape sequences the
fullscreen surface puts on the wire. The tmux captures in
`scripts/tui_parity_capture.sh` read the *rendered* pane, so they
cannot answer it: a terminal consumes OSC 52 and OSC 133 as
directives and never paints them, so both are invisible in a pane
capture. This drives the real binary on a real pty and reads the
bytes the terminal would receive.

    scripts/tui_pty_capture.py [out-dir] [--raw PATH]

It sets up its own scratch directory and its own scripted provider,
runs the shipped binary against it, and writes into `<out-dir>`:

  live-raw-escapes.txt  the census: every escape sequence family the
                        surface put on the wire. The families are stable
                        across re-runs and OSC 52 arrives exactly once;
                        the OSC 133 count moves with the repaint timing,
                        so a re-run reproduces the families and the
                        control, not the exact zone count.

`--raw PATH` additionally writes the raw pty bytes, with the control
bytes spelled out, to PATH. It is the evidence the census is read
off, and it is *not* byte-stable: the surface repaints as the
provider streams, so the exact byte count and the cursor positions
move with the host's timing. It is written for inspection, not as a
cited capture, so it is not written into the reviews directory by
default.

The census is what a reader checks for `ESC]133;`, and it carries a
positive control — the surface's `/copy` writes OSC 52 to stdout, so
a census that shows OSC 52 proves the capture sees OSC sequences at
all, which is what makes the OSC 133 count meaningful. Grouping the
CSI sequences into families (SGR, cursor position, erase, mode) is
what makes the census stable: the individual cursor positions move
with the streaming, the families do not.

The line surface's piped bytes are a contract
(`docs/design/plain-cli-v0.md`), so this never runs it: the pty is
the fullscreen surface only.
"""

from __future__ import annotations

import fcntl
import os
import pty
import re
import select
import shutil
import struct
import subprocess
import sys
import tempfile
import termios
import time

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(HERE)
WISP = f"{REPO}/target/debug/wisp"
FIXTURE = f"{REPO}/crates/cli/tests/fixtures/mock_provider.py"
PORT = int(os.environ.get("EVE_PARITY_PORT", "8931"))

# The frames the surface writes for one turn: the operator's message,
# the assistant's reply, a tool call, the approval it asks for, and
# the call's result.
PROMPT = "look at the project and run the tests"

# The escape sequences this looks for, and what each one means. A
# census that shows none of them is a capture that failed; the file
# says so rather than reading as an absence.
WATCHED = {
    "\x1b]133;": "OSC 133 — the terminal's prompt zone (both emit it)",
    "\x1b]52;": "OSC 52 — the clipboard write (Wisp's /copy emits it)",
}

ESCAPE = re.compile(rb"\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b\[[0-9;?]*[a-zA-Z]|\x1b[()][A-Z0-9]")

# What each CSI final byte means, so the census reads as a description
# of the wire rather than a list of numbers.
CSI_NAMES = {
    "H": "cursor position",
    "m": "SGR (colour and attributes)",
    "h": "set a mode",
    "l": "reset a mode",
    "J": "erase in display",
    "K": "erase in line",
    "A": "cursor up",
    "B": "cursor down",
    "C": "cursor forward",
    "D": "cursor back",
    "r": "set scrolling region",
}


def render(chunk: bytes) -> str:
    """The bytes a reader can see: escapes spelled out, nothing dropped."""
    out = chunk.replace(b"\x1b", b"<ESC>").replace(b"\x07", b"<BEL>")
    return out.decode("utf-8", "replace")


def drive(root: str, port: int, script: list[tuple[bytes, str, float]]) -> bytes:
    """Run the surface on a pty, send each scripted keystroke, collect the bytes.

    Each step sends its keystrokes and then waits for a marker to
    appear in the bytes received since. Waiting for the marker is what
    makes the capture a function of what the surface did: a fixed
    sleep would send the next keystroke into whatever state the
    surface happened to be in.
    """
    pid, fd = pty.fork()
    if pid == 0:  # pragma: no cover - the child never returns
        env = dict(os.environ)
        env.update(
            HOME=f"{root}/home",
            TERM="xterm-256color",
            EVE_CREDENTIALS_FILE=f"{root}/credentials.env",
            EVE_PROVIDER_OPENAI_API_KEY="key",
            EVE_PROVIDER_OPENAI_BASE_URL=f"http://127.0.0.1:{port}/v1",
        )
        os.chdir(f"{root}/project")
        # The fullscreen surface by name: a bare `wisp` is the plain
        # prompt loop, and this capture is of the fullscreen one.
        os.execve(WISP, ["wisp", "tui"], env)

    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 100, 0, 0))
    out = bytearray()

    def pump(seconds: float) -> None:
        end = time.time() + seconds
        while time.time() < end:
            ready, _, _ = select.select([fd], [], [], 0.1)
            if not ready:
                continue
            try:
                chunk = os.read(fd, 65536)
            except OSError:
                return
            if not chunk:
                return
            out.extend(chunk)

    def plain() -> bytes:
        """The bytes seen so far with the escape sequences removed.

        The surface writes a line word by word, with a cursor
        position between the words, so the words a reader sees are
        not contiguous in the raw stream. A marker is matched against
        the text, not against the bytes.
        """
        return ESCAPE.sub(b"", bytes(out))

    def wait_for(marker: str, seconds: float) -> bool:
        """Read until the marker shows up in the text seen so far."""
        needle = marker.encode()
        end = time.time() + seconds
        while time.time() < end:
            if needle in plain():
                return True
            pump(0.2)
        return needle in plain()

    for keys, marker, settle in script:
        if keys:
            try:
                os.write(fd, keys)
            except OSError:
                break
        if marker and not wait_for(marker, 30.0):
            print(f"the surface never showed {marker!r}", file=sys.stderr)
        pump(settle)
    pump(2.0)
    try:
        os.close(fd)
    except OSError:
        pass
    try:
        os.waitpid(pid, 0)
    except ChildProcessError:
        pass
    return bytes(out)


def census(stream: bytes) -> list[tuple[str, int, str]]:
    """Every escape sequence in the stream, grouped into families.

    A CSI sequence's final byte is its kind: `ESC[12;34H` and
    `ESC[1;1H` are both cursor positioning. An OSC sequence's kind
    is the command number after `ESC]`: `ESC]52;c;...` is OSC 52.
    Grouping there is what makes the census stable across runs.
    """
    order: list[tuple[str, str]] = []
    counts: dict[tuple[str, str], int] = {}
    for match in ESCAPE.finditer(stream):
        seq = match.group(0)
        if seq.startswith(b"\x1b]"):
            number = seq[2:].split(b";")[0].decode("latin1")
            kind = f"OSC {number}"
            detail = "the clipboard write" if number == "52" else (
                "the terminal's prompt zone" if number == "133" else ""
            )
        elif seq.startswith(b"\x1b["):
            final = seq[-1:].decode("latin1")
            kind = f"CSI {final}"
            detail = CSI_NAMES.get(final, "")
        else:
            kind = "ESC " + repr(seq[1:])
            detail = ""
        key = (kind, detail)
        if key not in counts:
            order.append(key)
            counts[key] = 0
        counts[key] += 1
    return [(kind, counts[(kind, detail)], detail) for kind, detail in order]


def scratch() -> str:
    """A scratch home, project and credential store for the surface."""
    root = tempfile.mkdtemp(prefix="wisp-pty-capture.")
    os.makedirs(f"{root}/home")
    os.makedirs(f"{root}/project")
    with open(f"{root}/project/README.md", "w", encoding="utf-8") as handle:
        handle.write("hello project\n")
    credentials = f"{root}/credentials.env"
    with open(credentials, "w", encoding="utf-8") as handle:
        handle.write("")
    os.chmod(credentials, 0o600)
    with open(f"{root}/catalog-openai.json", "w", encoding="utf-8") as handle:
        handle.write('{"ids":["mock-model"]}\n')
    return root


def main(argv: list[str]) -> int:
    args = argv[1:]
    raw_path: str | None = None
    if "--raw" in args:
        index = args.index("--raw")
        if index + 1 >= len(args):
            print(f"usage: {argv[0]} [out-dir] [--raw PATH]", file=sys.stderr)
            return 2
        raw_path = args[index + 1]
        del args[index : index + 2]
    if len(args) > 1:
        print(f"usage: {argv[0]} [out-dir] [--raw PATH]", file=sys.stderr)
        return 2
    out = args[0] if args else f"{REPO}/docs/reviews"
    os.makedirs(out, exist_ok=True)

    if not os.access(WISP, os.X_OK):
        print(f"the binary is not built: cargo build -p wisp-cli ({WISP})", file=sys.stderr)
        return 2

    root = scratch()
    provider = subprocess.Popen(
        [sys.executable, FIXTURE, str(PORT)],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    try:
        time.sleep(1.0)
        stream = drive(
            root,
            PORT,
            [
                (b"", "Ask anything", 0.5),  # the start card paints
                (PROMPT.encode() + b"\r", "y allow for this session", 0.5),
                # The fixture scripts three tool calls and each one asks
                # for its own approval, so the surface has to be told
                # "yes" three times before the turn settles.
                (b"y\r", "deny: allow fs/write", 0.5),
                (b"y\r", "allow fs/write", 0.5),
                (b"y\r", "Allthreecallsaredone", 0.5),
                (b"/copy\r", "copy: copied", 0.5),  # the control: OSC 52 on the wire
            ],
        )
    finally:
        provider.terminate()
        try:
            provider.wait(timeout=5)
        except subprocess.TimeoutExpired:  # pragma: no cover
            provider.kill()
        shutil.rmtree(root, ignore_errors=True)

    if raw_path:
        with open(raw_path, "w", encoding="utf-8") as handle:
            handle.write("# The shipped binary's raw pty bytes, escapes spelled out.\n")
            handle.write("# Produced by scripts/tui_pty_capture.py; see the report's\n")
            handle.write('# "Reproducing the captures" section.\n')
            handle.write(f"# bytes: {len(stream)}\n\n")
            handle.write(render(stream))

    seen = census(stream)
    # The CSI counts move with the host's timing — the surface repaints
    # as the provider streams, and how many repaints fit in the window
    # depends on how fast the machine is. The *families* do not move,
    # and the OSC counts are exact: the surface writes OSC 52 once per
    # /copy and wraps the transcript's user and assistant entries in
    # OSC 133 zones on every repaint. So the census reports the CSI
    # families as present-or-absent and the OSC families with their
    # exact counts, which is what makes this file byte-reproducible.
    with open(f"{out}/live-raw-escapes.txt", "w", encoding="utf-8") as handle:
        handle.write("# Every escape sequence family the shipped binary put on the\n")
        handle.write("# wire. Produced by scripts/tui_pty_capture.py.\n")
        handle.write("#\n")
        handle.write("# The surface is the fullscreen one, driven for one turn, then\n")
        handle.write("# told to /copy. The /copy is the control: it is the one command\n")
        handle.write("# that writes an OSC, so a census that shows OSC 52 proves the\n")
        handle.write("# capture reads OSC sequences off the wire at all — which is what\n")
        handle.write("# makes the OSC 133 count evidence rather than a missing capture.\n")
        handle.write("#\n")
        handle.write("# The CSI families are listed as present. Their counts are not:\n")
        handle.write("# the surface repaints as the provider streams, so how many\n")
        handle.write("# repaints land in the capture window depends on the host's\n")
        handle.write("# timing. The families themselves do not vary. OSC 52 arrives\n")
        handle.write("# exactly once per /copy; the OSC 133 count moves with how many\n")
        handle.write("# repaints fit in the capture window.\n")
        handle.write(f"#\n# families: {len(seen)}\n\n")
        for kind, count, detail in seen:
            if kind.startswith("OSC"):
                handle.write(f"{count:6d}  {kind:10s}  {detail}\n")
            else:
                handle.write(f"     -  {kind:10s}  {detail}\n")
        handle.write("\n# The two the audit asks about:\n")
        for kind, meaning in (
            ("OSC 133", WATCHED["\x1b]133;"]),
            ("OSC 52", WATCHED["\x1b]52;"]),
        ):
            hits = sum(count for name, count, _ in seen if name == kind)
            handle.write(f"#   {kind:10s} {hits:6d}   {meaning}\n")

    print(f"captured {len(stream)} bytes, {len(seen)} escape families")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
