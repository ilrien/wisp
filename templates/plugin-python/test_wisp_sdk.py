"""Hermetic unit tests for wisp_sdk (protocol v0 ABI).

Standard library only (`unittest`, `io`, `sys`). Every case drives
`Plugin.run` over in-memory pipes: no subprocess, no network, no
interpreter beyond this one. Mirrors the Rust SDK suite in
`crates/pluginsdk/tests/sdk.rs`.
"""

import io
import sys
import unittest

from wisp_sdk import (
    CANCELLED_CODE,
    MAX_LINE,
    PROTOCOL,
    UNKNOWN_METHOD_CODE,
    Call,
    Plugin,
    SdkAbort,
    SdkError,
    decode_data,
    encode_data,
)

HANDSHAKE = (
    '{"id":"h1","jsonrpc":"2.0",'
    '"method":"eve/handshake","params":{"protocol":"0.1.0"}}\n'
)
HANDSHAKE_REPLY = '{"id":"h1","jsonrpc":"2.0","result":{"protocol":"0.1.0"}}\n'


def make_echo():
    """Echo plugin with a notify recorder, like the Rust test Echo."""
    plug = Plugin()
    plug.notified = []

    @plug.tool("tool/echo")
    def echo(plug, call):
        params = call.params
        if not isinstance(params, dict) or "data" not in params:
            raise SdkAbort()
        return decode_data(params["data"])

    @plug.on_notify("eve/cancel")
    def cancelled(plug, params):
        plug.notified.append(params)

    return plug


def drive(plug, text):
    """Run the loop over `text`, returning (exit_code, output_text)."""
    raw = text.encode("utf-8")
    stdin = io.TextIOWrapper(io.BytesIO(raw), encoding="utf-8")
    stdout = io.StringIO()
    old_in, old_out = sys.stdin, sys.stdout
    sys.stdin, sys.stdout = stdin, stdout
    try:
        code = plug.run()
    finally:
        sys.stdin, sys.stdout = old_in, old_out
    return code, stdout.getvalue()


class LoopTests(unittest.TestCase):
    def test_handshake_then_echo_round_trip(self):
        call = (
            '{"id":"c1","jsonrpc":"2.0","method":"tool/echo",'
            '"params":{"data":"aGk="}}\n'
        )
        code, out = drive(make_echo(), HANDSHAKE + call)
        self.assertEqual(code, 0)
        self.assertEqual(
            out,
            HANDSHAKE_REPLY
            + '{"id":"c1","jsonrpc":"2.0","result":{"data":"aGk="}}\n',
        )

    def test_unknown_method_answers_correlated_error(self):
        call = (
            '{"id":"c9","jsonrpc":"2.0","method":"tool/nope",'
            '"params":{"data":""}}\n'
        )
        code, out = drive(make_echo(), HANDSHAKE + call)
        self.assertEqual(code, 0)
        self.assertEqual(
            out,
            HANDSHAKE_REPLY
            + '{"error":{"code":-32601,"message":"unknown_method"},'
            + '"id":"c9","jsonrpc":"2.0"}\n',
        )

    def test_sdk_error_maps_to_correlated_error(self):
        plug = Plugin()

        @plug.tool("tool/boom")
        def boom(plug, call):
            raise SdkError(CANCELLED_CODE, "cancelled")

        call = '{"id":"c2","jsonrpc":"2.0","method":"tool/boom","params":{}}\n'
        code, out = drive(plug, HANDSHAKE + call)
        self.assertEqual(code, 0)
        self.assertIn('"code":-32000', out)
        self.assertIn('"message":"cancelled"', out)

    def test_notify_without_id_calls_handler_and_replies_nothing(self):
        plug = make_echo()
        code, out = drive(plug, HANDSHAKE + '{"jsonrpc":"2.0","method":"eve/cancel"}\n')
        self.assertEqual(code, 0)
        self.assertEqual(out, HANDSHAKE_REPLY)
        self.assertEqual(plug.notified, [None])

    def test_malformed_line_aborts_64(self):
        code, out = drive(make_echo(), HANDSHAKE + "not json\n")
        self.assertEqual(code, 64)
        self.assertEqual(out, HANDSHAKE_REPLY)

    def test_second_handshake_aborts(self):
        code, _ = drive(make_echo(), HANDSHAKE + HANDSHAKE)
        self.assertEqual(code, 64)

    def test_call_before_handshake_aborts(self):
        call = (
            '{"id":"c1","jsonrpc":"2.0","method":"tool/echo",'
            '"params":{"data":""}}\n'
        )
        code, out = drive(make_echo(), call)
        self.assertEqual(code, 64)
        self.assertEqual(out, "")

    def test_wrong_protocol_version_aborts(self):
        bad = (
            '{"id":"h1","jsonrpc":"2.0","method":"eve/handshake",'
            '"params":{"protocol":"9.9.9"}}\n'
        )
        code, out = drive(make_echo(), bad)
        self.assertEqual(code, 64)
        self.assertEqual(out, "")

    def test_empty_input_exits_zero_silently(self):
        code, out = drive(make_echo(), "")
        self.assertEqual(code, 0)
        self.assertEqual(out, "")

    def test_unterminated_final_line_aborts(self):
        code, _ = drive(make_echo(), '{"id":"h1"')
        self.assertEqual(code, 64)

    def test_oversize_line_aborts(self):
        code, _ = drive(make_echo(), "x" * (MAX_LINE + 1) + "\n")
        self.assertEqual(code, 64)

    def test_bad_data_aborts(self):
        call = (
            '{"id":"c1","jsonrpc":"2.0","method":"tool/echo",'
            '"params":{"data":"!!!"}}}\n'
        )
        code, _ = drive(make_echo(), HANDSHAKE + call)
        self.assertEqual(code, 64)

    def test_deferred_call_replies_nothing_until_notify(self):
        plug = Plugin()
        pending = []

        @plug.tool("tool/wait")
        def wait(plug, call):
            pending.append(call.id)
            return None

        @plug.on_notify("eve/cancel")
        def cancelled(plug, params):
            while pending:
                plug.reply_error(pending.pop(0), CANCELLED_CODE, "cancelled")

        script = (
            HANDSHAKE
            + '{"id":"c3","jsonrpc":"2.0","method":"tool/wait","params":{}}\n'
            + '{"jsonrpc":"2.0","method":"eve/cancel"}\n'
        )
        code, out = drive(plug, script)
        self.assertEqual(code, 0)
        self.assertEqual(
            out,
            HANDSHAKE_REPLY
            + '{"error":{"code":-32000,"message":"cancelled"},'
            + '"id":"c3","jsonrpc":"2.0"}\n',
        )


class CodecTests(unittest.TestCase):
    def test_base64_round_trip_and_strict_rejection(self):
        self.assertEqual(encode_data(b""), "")
        self.assertEqual(encode_data(b"hi"), "aGk=")
        self.assertEqual(decode_data("aGk="), b"hi")
        self.assertEqual(decode_data(""), b"")
        # NOTE: "ab==" decodes under validate=True (it is
        # well-formed for one byte); the Rust SDK's extra canonical
        # round-trip rejects it. Both accept everything encoders emit
        # and agree on every malformed shape below.
        with self.assertRaises(SdkAbort):
            decode_data("ab=c")
        with self.assertRaises(SdkAbort):
            decode_data("====")
        with self.assertRaises(SdkAbort):
            decode_data(123)

    def test_constants_match_protocol_profile(self):
        self.assertEqual(PROTOCOL, "0.1.0")
        self.assertEqual(UNKNOWN_METHOD_CODE, -32601)
        self.assertEqual(CANCELLED_CODE, -32000)

    def test_direct_registration_form(self):
        plug = Plugin()

        def handler(plug, call):
            return b"ok"

        returned = plug.tool("tool/direct", handler)
        self.assertIs(returned, handler)
        self.assertIn("tool/direct", plug.methods)

    def test_call_carries_id_and_params(self):
        call = Call("c7", {"data": "aGk="})
        self.assertEqual(call.id, "c7")
        self.assertEqual(call.params, {"data": "aGk="})


if __name__ == "__main__":
    unittest.main()
