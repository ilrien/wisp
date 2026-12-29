#!/usr/bin/env python3
"""Deterministic hook fixture for hook-dispatch tests.

Answers `hook/pre_tool` with a deny carrying argv[1] as the reason;
ignores every other frame. The verdict JSON is base64'd into
`result.data`, the shape `supervisor.call` decodes before the chain
parses the reply.
"""
import base64
import json
import sys

reason = sys.argv[1] if len(sys.argv) > 1 else "veto"


def emit(obj):
    sys.stdout.write(json.dumps(obj, separators=(",", ":")) + "\n")
    sys.stdout.flush()


handshake = sys.stdin.readline()
emit({"id": "h1", "jsonrpc": "2.0", "result": {"protocol": "0.1.0"}})
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        frame = json.loads(line)
    except ValueError:
        continue
    method = frame.get("method")
    if method == "hook/pre_tool":
        verdict = json.dumps(
            {"verdict": "deny", "reason": reason}, separators=(",", ":")
        )
        data = base64.b64encode(verdict.encode()).decode()
    elif method == "hook/post_tool":
        data = base64.b64encode(b"{}").decode()
    else:
        continue
    emit({"id": frame.get("id"), "jsonrpc": "2.0", "result": {"data": data}})
