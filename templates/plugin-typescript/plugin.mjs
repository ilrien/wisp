// Wisp tool/provider subprocess plugin (EVE-68 starter template).
//
// Built on the vendored `wisp_sdk.mjs` (same directory, Node standard
// library only): the SDK owns framing, handshake, dispatch, and
// fail-fast exits; this file registers the example methods.
//
// Methods:
//   tool/echo       -> success with the exact request params bytes
//   tool/wait       -> blocks until cancelled, then error -32000
//                      (an early `eve/cancel` settles the next wait
//                      at once; the child always stays alive)
//   provider/poll   -> scripted poll events (text, finish/stop,
//                      run_end; finish/cancelled once
//                      provider/cancel arrives)
//   provider/cancel -> arms the cancelled finish, acks {"cancelled":true}
import {
  CANCELLED_CODE,
  Plugin,
  SdkAbort,
  SdkError,
  decodeData,
} from "./wisp_sdk.mjs";

const plugin = new Plugin();

plugin.tool("tool/echo", (_plug, call) => {
  const params = call.params;
  if (typeof params !== "object" || params === null || !("data" in params)) {
    throw new SdkAbort();
  }
  return decodeData(params.data);
});

// Open `tool/wait` call ids, settled by the next `eve/cancel`
// notify. A notify with no open call arms the flag, so an early
// cancel settles the following wait at once (either pipe
// interleaving settles cooperatively).
const waitIds = [];
let waitArmed = false;

plugin.tool("tool/wait", (_plug, call) => {
  if (waitArmed) {
    waitArmed = false;
    throw new SdkError(CANCELLED_CODE, "cancelled");
  }
  waitIds.push(call.id);
  return null;
});

plugin.onNotify("eve/cancel", (plug, _params) => {
  if (waitIds.length > 0) {
    while (waitIds.length > 0) {
      plug.replyError(waitIds.shift(), CANCELLED_CODE, "cancelled");
    }
  } else {
    waitArmed = true;
  }
});

let polls = 0;
let providerCancelled = false;

plugin.tool("provider/poll", (_plug, call) => {
  const params = call.params;
  if (typeof params !== "object" || params === null || !("data" in params)) {
    throw new SdkAbort();
  }
  const raw = decodeData(params.data);
  const text = Buffer.from(raw).toString("utf8");
  if (!text.includes('"now_ms"')) throw new SdkError(-32602, "missing now_ms");
  polls += 1;
  if (providerCancelled) {
    providerCancelled = false;
    return Buffer.from('{"event":"finish","reason":"cancelled"}');
  }
  if (polls === 1) return Buffer.from('{"event":"text","data":"hello"}');
  if (polls === 2) return Buffer.from('{"event":"finish","reason":"stop"}');
  return Buffer.from('{"event":"run_end"}');
});

plugin.tool("provider/cancel", (_plug, _call) => {
  providerCancelled = true;
  return Buffer.from('{"cancelled":true}');
});

plugin.run();
