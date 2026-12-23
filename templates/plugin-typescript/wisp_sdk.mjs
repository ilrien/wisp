// Minimal Wisp plugin SDK for Node (EVE-68 starter-template support).
//
// Standard library only (`node:readline`, `node:process`, Buffer).
// Owns the v0 subprocess wire
// (docs/design/plugin-protocol-v0.md): LF-delimited UTF-8 JSON,
// strict base64 data envelopes, single opening handshake, fail-fast
// exit 64 on malformed input, exit 0 on EOF.
//
// The template registers tool/provider methods on a Plugin; the SDK
// runs the loop. Handlers answer with a Buffer, throw SdkError for a
// correlated plugin error, return null to defer (a later notify
// settles the id via `reply`/`replyError`), or throw SdkAbort to
// fail fast like a malformed frame would.
import readline from "node:readline";

export const PROTOCOL = "0.1.0";
// The other protocol label a host may offer. The wire accepts both:
// "0.1.0" (v0) and "1.0.0" (v1) mean the same framing. Comparing only
// the declared label killed a plugin at startup with exit 64 when the
// host offered v1 -- a silent plugin death instead of a named version
// mismatch.
export const ALSO_ACCEPTED_PROTOCOL = "1.0.0";
export const MAX_LINE = 1_048_576;
export const UNKNOWN_METHOD_CODE = -32601;
export const CANCELLED_CODE = -32000;

/** Correlated plugin error: answered, child stays alive. */
export class SdkError extends Error {
  constructor(code, message) {
    super(message);
    this.code = code;
  }
}

/** Fail-fast abort: the process exits with the given code. */
export class SdkAbort extends Error {
  constructor(code = 64) {
    super(`abort ${code}`);
    this.code = code;
  }
}

export function encodeData(raw) {
  return Buffer.from(raw).toString("base64");
}

export function decodeData(value) {
  if (typeof value !== "string") throw new SdkAbort();
  let raw;
  try {
    raw = Buffer.from(value, "base64");
  } catch {
    throw new SdkAbort();
  }
  // Strict canonical spelling (no whitespace, correct padding),
  // matching Python's validate=True and the Rust SDK's round-trip.
  if (raw.toString("base64") !== value) throw new SdkAbort();
  return new Uint8Array(raw);
}

/** One incoming call; return null from a handler to defer it. */
export class Call {
  constructor(id, params) {
    this.id = id;
    this.params = params;
  }
}

export class Plugin {
  constructor() {
    this.methods = new Map();
    this.notifies = new Map();
  }

  /** Register a call handler: handler(plugin, call) -> Uint8Array|null. */
  tool(name, handler) {
    this.methods.set(name, handler);
    return handler;
  }

  /** Register a notification handler: handler(plugin, params). */
  onNotify(name, handler) {
    this.notifies.set(name, handler);
    return handler;
  }

  emit(obj) {
    process.stdout.write(JSON.stringify(obj) + "\n");
  }

  reply(id, raw) {
    this.emit({
      id,
      jsonrpc: "2.0",
      result: { data: encodeData(raw) },
    });
  }

  replyError(id, code, message) {
    this.emit({ error: { code, message }, id, jsonrpc: "2.0" });
  }

  handleLine(line) {
    // Note: readline decodes stdin as UTF-8 lossily, so invalid
    // bytes surface as U+FFFD and still fail the JSON parse below.
    if (line === "") return null;
    let body = line;
    if (body.endsWith("\r")) body = body.slice(0, -1); // CRLF
    if (body.includes("\r")) return 64;
    let msg;
    try {
      msg = JSON.parse(body);
    } catch {
      return 64;
    }
    if (typeof msg !== "object" || msg === null || Array.isArray(msg)) return 64;
    if (msg.jsonrpc !== "2.0") return 64;
    const method = msg.method;
    const id = msg.id ?? null;
    if (method === "eve/handshake") {
      if (this.handshaked || typeof id !== "string") return 64;
      const params = msg.params;
      if (
        typeof params !== "object" ||
        params === null ||
        (params.protocol !== PROTOCOL &&
          params.protocol !== ALSO_ACCEPTED_PROTOCOL) ||
        "data" in params
      ) {
        return 64;
      }
      this.handshaked = true;
      this.emit({ id, jsonrpc: "2.0", result: { protocol: PROTOCOL } });
      return null;
    }
    if (!this.handshaked) return 64;
    if (method == null) return null;
    if (id === null) {
      const handler = this.notifies.get(method);
      if (handler !== undefined) {
        try {
          handler(this, msg.params);
        } catch (err) {
          if (err instanceof SdkAbort) return err.code;
          throw err;
        }
      }
      return null;
    }
    if (typeof id !== "string") return 64;
    const handler = this.methods.get(method);
    if (handler === undefined) {
      this.replyError(id, UNKNOWN_METHOD_CODE, "unknown_method");
      return null;
    }
    let raw;
    try {
      raw = handler(this, new Call(id, msg.params));
    } catch (err) {
      if (err instanceof SdkError) {
        this.replyError(id, err.code, err.message);
        return null;
      }
      if (err instanceof SdkAbort) return err.code;
      throw err;
    }
    if (raw === null || raw === undefined) return null; // deferred
    this.reply(id, raw);
    return null;
  }

  run() {
    const rl = readline.createInterface({
      input: process.stdin,
      terminal: false,
    });
    rl.on("line", (line) => {
      // readline strips the LF terminator, so the wire frame is
      // content bytes + 1: content must fit below MAX_LINE.
      if (Buffer.byteLength(line, "utf8") > MAX_LINE - 1) {
        process.exitCode = 64;
        rl.close();
        return;
      }
      const code = this.handleLine(line);
      if (code !== null) {
        process.exitCode = code;
        rl.close();
      }
    });
    rl.on("close", () => {
      if (process.exitCode == null) process.exitCode = 0;
    });
  }
}
