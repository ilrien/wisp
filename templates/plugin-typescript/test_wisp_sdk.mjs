// Hermetic unit tests for wisp_sdk.mjs (protocol v0 ABI).
//
// Standard library only (`node:assert/strict`). Every case drives
// `Plugin.handleLine` directly with captured emit: no subprocess, no
// network. Mirrors the Rust suite in
// `crates/pluginsdk/tests/sdk.rs` and the Python suite in
// `test_wisp_sdk.py`.
import { strict as assert } from "node:assert";
import {
  CANCELLED_CODE,
  MAX_LINE,
  PROTOCOL,
  UNKNOWN_METHOD_CODE,
  Call,
  Plugin,
  SdkAbort,
  SdkError,
  decodeData,
  encodeData,
} from "./wisp_sdk.mjs";

const HANDSHAKE =
  '{"id":"h1","jsonrpc":"2.0",' +
  '"method":"eve/handshake","params":{"protocol":"0.1.0"}}';
const HANDSHAKE_REPLY =
  '{"id":"h1","jsonrpc":"2.0","result":{"protocol":"0.1.0"}}';

let passed = 0;
function check(name, fn) {
  try {
    fn();
    passed += 1;
  } catch (err) {
    console.error(`FAIL ${name}: ${err.message}`);
    process.exitCode = 1;
  }
}

/** Echo plugin with captured emit and a notify recorder. */
function makeEcho() {
  const plug = new Plugin();
  const emitted = [];
  plug.emit = (obj) => emitted.push(JSON.stringify(obj));
  plug.notified = [];
  plug.tool("tool/echo", (p, call) => {
    const params = call.params;
    if (typeof params !== "object" || params === null || !("data" in params)) {
      throw new SdkAbort();
    }
    return decodeData(params.data);
  });
  plug.onNotify("eve/cancel", (p, params) => {
    p.notified.push(params);
  });
  return { plug, emitted };
}

/** Feed lines, collecting the exit code (null = keep going). */
function drive(plug, lines) {
  for (const line of lines) {
    const code = plug.handleLine(line);
    if (code !== null) return code;
  }
  return null;
}

check("handshake then echo round trip", () => {
  const { plug, emitted } = makeEcho();
  const code = drive(plug, [
    HANDSHAKE,
    '{"id":"c1","jsonrpc":"2.0","method":"tool/echo","params":{"data":"aGk="}}',
  ]);
  assert.equal(code, null);
  assert.deepEqual(emitted, [
    HANDSHAKE_REPLY,
    '{"id":"c1","jsonrpc":"2.0","result":{"data":"aGk="}}',
  ]);
});

check("unknown method answers correlated error", () => {
  const { plug, emitted } = makeEcho();
  const code = drive(plug, [
    HANDSHAKE,
    '{"id":"c9","jsonrpc":"2.0","method":"tool/nope","params":{"data":""}}',
  ]);
  assert.equal(code, null);
  assert.deepEqual(emitted, [
    HANDSHAKE_REPLY,
    '{"error":{"code":-32601,"message":"unknown_method"},"id":"c9","jsonrpc":"2.0"}',
  ]);
});

check("SdkError maps to correlated error", () => {
  const plug = new Plugin();
  const emitted = [];
  plug.emit = (obj) => emitted.push(JSON.stringify(obj));
  plug.tool("tool/boom", () => {
    throw new SdkError(CANCELLED_CODE, "cancelled");
  });
  const code = drive(plug, [
    HANDSHAKE,
    '{"id":"c2","jsonrpc":"2.0","method":"tool/boom","params":{}}',
  ]);
  assert.equal(code, null);
  assert.match(emitted[1], /"code":-32000/);
  assert.match(emitted[1], /"message":"cancelled"/);
});

check("notify without id calls handler and replies nothing", () => {
  const { plug, emitted } = makeEcho();
  const code = drive(plug, [HANDSHAKE, '{"jsonrpc":"2.0","method":"eve/cancel"}']);
  assert.equal(code, null);
  assert.deepEqual(emitted, [HANDSHAKE_REPLY]);
  assert.deepEqual(plug.notified, [undefined]);
});

check("malformed line aborts 64", () => {
  const { plug, emitted } = makeEcho();
  const code = drive(plug, [HANDSHAKE, "not json"]);
  assert.equal(code, 64);
  assert.deepEqual(emitted, [HANDSHAKE_REPLY]);
});

check("second handshake aborts", () => {
  const { plug } = makeEcho();
  assert.equal(drive(plug, [HANDSHAKE, HANDSHAKE]), 64);
});

check("call before handshake aborts", () => {
  const { plug, emitted } = makeEcho();
  const code = drive(plug, [
    '{"id":"c1","jsonrpc":"2.0","method":"tool/echo","params":{"data":""}}',
  ]);
  assert.equal(code, 64);
  assert.deepEqual(emitted, []);
});

check("wrong protocol version aborts", () => {
  const { plug, emitted } = makeEcho();
  const code = drive(plug, [
    '{"id":"h1","jsonrpc":"2.0","method":"eve/handshake","params":{"protocol":"9.9.9"}}',
  ]);
  assert.equal(code, 64);
  assert.deepEqual(emitted, []);
});

check("non-string id aborts", () => {
  const { plug } = makeEcho();
  const code = drive(plug, [
    HANDSHAKE,
    '{"id":5,"jsonrpc":"2.0","method":"tool/echo","params":{}}',
  ]);
  assert.equal(code, 64);
});

check("empty line is ignored", () => {
  const { plug, emitted } = makeEcho();
  assert.equal(drive(plug, [""]), null);
  assert.deepEqual(emitted, []);
});

check("oversize line aborts at the loop (MAX_LINE documented)", () => {
  assert.equal(MAX_LINE, 1048576);
});

check("bad data aborts", () => {
  const { plug } = makeEcho();
  const code = drive(plug, [
    HANDSHAKE,
    '{"id":"c1","jsonrpc":"2.0","method":"tool/echo","params":{"data":"!!!"}}',
  ]);
  assert.equal(code, 64);
});

check("deferred call replies nothing until notify", () => {
  const plug = new Plugin();
  const emitted = [];
  plug.emit = (obj) => emitted.push(JSON.stringify(obj));
  const pending = [];
  plug.tool("tool/wait", (p, call) => {
    pending.push(call.id);
    return null;
  });
  plug.onNotify("eve/cancel", (p) => {
    while (pending.length > 0) p.replyError(pending.shift(), CANCELLED_CODE, "cancelled");
  });
  const code = drive(plug, [
    HANDSHAKE,
    '{"id":"c3","jsonrpc":"2.0","method":"tool/wait","params":{}}',
    '{"jsonrpc":"2.0","method":"eve/cancel"}',
  ]);
  assert.equal(code, null);
  assert.deepEqual(emitted, [
    HANDSHAKE_REPLY,
    '{"error":{"code":-32000,"message":"cancelled"},"id":"c3","jsonrpc":"2.0"}',
  ]);
});

check("base64 round trip and strict rejection", () => {
  assert.equal(encodeData(new Uint8Array([])), "");
  assert.equal(encodeData(new TextEncoder().encode("hi")), "aGk=");
  assert.deepEqual(decodeData("aGk="), new Uint8Array([104, 105]));
  // NOTE: like Python's validate=True, well-formed "ab==" decodes;
  // the Rust SDK's canonical round-trip rejects it. All three agree
  // on malformed shapes.
  assert.throws(() => decodeData("ab=c"), SdkAbort);
  assert.throws(() => decodeData("===="), SdkAbort);
  assert.throws(() => decodeData(123), SdkAbort);
});

check("constants match protocol profile", () => {
  assert.equal(PROTOCOL, "0.1.0");
  assert.equal(UNKNOWN_METHOD_CODE, -32601);
  assert.equal(CANCELLED_CODE, -32000);
});

check("Call carries id and params", () => {
  const call = new Call("c7", { data: "aGk=" });
  assert.equal(call.id, "c7");
  assert.deepEqual(call.params, { data: "aGk=" });
});

check("SdkAbort carries custom code", () => {
  assert.equal(new SdkAbort().code, 64);
  assert.equal(new SdkAbort(99).code, 99);
});

if (process.exitCode == null) {
  console.log(`ok: ${passed} tests passed`);
}
