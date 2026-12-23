"""Minimal Wisp plugin SDK for Python (EVE-68 starter-template support).

Standard library only. Owns the v0 subprocess wire
(docs/design/plugin-protocol-v0.md): LF-delimited UTF-8 JSON, canonical
alphabetical output, strict base64 data envelopes, single opening
handshake, fail-fast exit 64 on malformed input, exit 0 on EOF.

The template registers tool/provider methods on a Plugin; the SDK
runs the loop. Handlers answer with bytes, raise SdkError for a
correlated plugin error, call `defer()` to leave a call open (a later
notify settles it via `reply()`/`reply_error()`), or raise SdkAbort
to fail fast like a malformed frame would.
"""

import base64
import json
import sys

PROTOCOL = "0.1.0"
# The other protocol label a host may offer. The wire accepts both:
# "0.1.0" (v0) and "1.0.0" (v1) mean the same framing. Comparing only
# the declared label killed a plugin at startup with exit 64 when the
# host offered v1 -- a silent plugin death instead of a named version
# mismatch.
ALSO_ACCEPTED_PROTOCOL = "1.0.0"
MAX_LINE = 1_048_576
UNKNOWN_METHOD_CODE = -32601
CANCELLED_CODE = -32000


class SdkError(Exception):
    """Correlated plugin error: answered, child stays alive."""

    def __init__(self, code, message):
        super().__init__(message)
        self.code = code
        self.message = message


class SdkAbort(Exception):
    """Fail-fast abort: the process exits with the given code."""

    def __init__(self, code=64):
        super().__init__(f"abort {code}")
        self.code = code


def encode_data(raw: bytes) -> str:
    return base64.b64encode(raw).decode("ascii")


def decode_data(value) -> bytes:
    if not isinstance(value, str):
        raise SdkAbort()
    try:
        return base64.b64decode(value, validate=True)
    except (ValueError, TypeError):
        raise SdkAbort()


class Call:
    """One incoming call: handlers answer with bytes, raise SdkError
    for a correlated error, or return None to defer (a later notify
    settles the id via `reply`/`reply_error`)."""

    def __init__(self, call_id, params):
        self.id = call_id
        self.params = params


class Plugin:
    def __init__(self):
        self.methods = {}
        self.notifies = {}

    def tool(self, name, handler=None):
        """Register a call handler: handler(plugin, call) -> bytes.
        Usable as `@plugin.tool("name")` or `plugin.tool("name", fn)`."""
        if handler is None:
            return lambda fn: self.tool(name, fn)
        self.methods[name] = handler
        return handler

    def on_notify(self, name, handler=None):
        """Register a notification handler: handler(plugin, params).
        Usable as `@plugin.on_notify("name")` or with fn."""
        if handler is None:
            return lambda fn: self.on_notify(name, fn)
        self.notifies[name] = handler
        return handler

    def emit(self, obj):
        sys.stdout.write(json.dumps(obj, sort_keys=True, separators=(",", ":")) + "\n")
        sys.stdout.flush()

    def reply(self, call_id, raw: bytes):
        self.emit(
            {"id": call_id, "jsonrpc": "2.0", "result": {"data": encode_data(raw)}}
        )

    def reply_error(self, call_id, code, message):
        self.emit(
            {
                "error": {"code": code, "message": message},
                "id": call_id,
                "jsonrpc": "2.0",
            }
        )

    def run(self):
        handshaked = False
        data = sys.stdin.buffer
        while True:
            line = data.readline(MAX_LINE + 1)
            if not line:
                return 0
            if line == b"\n" or line == b"\r\n":
                continue
            if len(line) > MAX_LINE or not line.endswith(b"\n"):
                return 64
            body = line[:-1]
            if body.endswith(b"\r"):
                body = body[:-1]
            if b"\n" in body or b"\r" in body:
                return 64
            try:
                text = body.decode("utf-8")
            except UnicodeDecodeError:
                return 64
            try:
                msg = json.loads(text)
            except (json.JSONDecodeError, ValueError):
                return 64
            if not isinstance(msg, dict):
                return 64
            if msg.get("jsonrpc") != "2.0":
                return 64
            method = msg.get("method")
            call_id = msg.get("id")
            if method == "eve/handshake":
                if handshaked or not isinstance(call_id, str):
                    return 64
                params = msg.get("params")
                if (
                    not isinstance(params, dict)
                    or (
                        params.get("protocol") != PROTOCOL
                        and params.get("protocol") != ALSO_ACCEPTED_PROTOCOL
                    )
                    or "data" in params
                ):
                    return 64
                handshaked = True
                self.emit(
                    {"id": call_id, "jsonrpc": "2.0", "result": {"protocol": PROTOCOL}}
                )
                continue
            if not handshaked:
                return 64
            if method is None:
                continue
            if call_id is None:
                handler = self.notifies.get(method)
                if handler is not None:
                    try:
                        handler(self, msg.get("params"))
                    except SdkAbort as abort:
                        return abort.code
                continue
            if not isinstance(call_id, str):
                return 64
            handler = self.methods.get(method)
            if handler is None:
                self.reply_error(call_id, UNKNOWN_METHOD_CODE, "unknown_method")
                continue
            try:
                raw = handler(self, Call(call_id, msg.get("params")))
            except SdkError as error:
                self.reply_error(call_id, error.code, error.message)
                continue
            except SdkAbort as abort:
                return abort.code
            if raw is None:
                # Deferred: a later notify settles this id.
                continue
            self.reply(call_id, raw)
