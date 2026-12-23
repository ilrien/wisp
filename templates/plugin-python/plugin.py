#!/usr/bin/env python3
"""Wisp tool/provider subprocess plugin (EVE-68 starter template).

Built on the vendored `wisp_sdk` (same directory, standard library
only): the SDK owns framing, handshake, dispatch, and fail-fast
exits; this file registers the example methods.

Methods:
  tool/echo       -> success with the exact request params bytes
  tool/wait       -> blocks until cancelled, then error -32000
                     (an early `eve/cancel` settles the next wait
                     at once; the child always stays alive)
  provider/poll   -> scripted poll events (text, finish/stop, run_end;
                     finish/cancelled once provider/cancel arrives)
  provider/cancel -> arms the cancelled finish, acks {"cancelled":true}
"""

import sys

from wisp_sdk import CANCELLED_CODE, Plugin, SdkAbort, SdkError, decode_data

plugin = Plugin()


@plugin.tool("tool/echo")
def echo(plug, call):
    params = call.params
    if not isinstance(params, dict) or "data" not in params:
        raise SdkAbort()
    return decode_data(params["data"])


# Open `tool/wait` call ids, settled by the next `eve/cancel` notify.
# A notify with no open call arms the flag, so an early cancel
# settles the following wait at once (either pipe interleaving
# settles cooperatively).
_wait_ids = []
_wait_armed = False


@plugin.tool("tool/wait")
def wait(plug, call):
    global _wait_armed
    if _wait_armed:
        _wait_armed = False
        raise SdkError(CANCELLED_CODE, "cancelled")
    _wait_ids.append(call.id)
    return None


@plugin.on_notify("eve/cancel")
def cancelled(plug, params):
    global _wait_armed
    if _wait_ids:
        while _wait_ids:
            plug.reply_error(_wait_ids.pop(0), CANCELLED_CODE, "cancelled")
    else:
        _wait_armed = True


_provider_polls = 0
_provider_cancelled = False


@plugin.tool("provider/poll")
def poll(plug, call):
    global _provider_polls, _provider_cancelled
    params = call.params
    if not isinstance(params, dict) or "data" not in params:
        raise SdkAbort()
    if b'"now_ms"' not in decode_data(params["data"]):
        raise SdkError(-32602, "missing now_ms")
    _provider_polls += 1
    if _provider_cancelled:
        _provider_cancelled = False
        return b'{"event":"finish","reason":"cancelled"}'
    if _provider_polls == 1:
        return b'{"event":"text","data":"hello"}'
    if _provider_polls == 2:
        return b'{"event":"finish","reason":"stop"}'
    return b'{"event":"run_end"}'


@plugin.tool("provider/cancel")
def provider_cancel(plug, call):
    global _provider_cancelled
    _provider_cancelled = True
    return b'{"cancelled":true}'


if __name__ == "__main__":
    sys.exit(plugin.run())
