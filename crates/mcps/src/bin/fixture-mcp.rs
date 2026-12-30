//! Fixture MCP server (stdio) for `mcps` tests. Argv-driven,
//! std-only, no sleeps except the bounded `slow` park (the client
//! deadline always fires first; the client SIGKILLs the group).
//!
//! Usage: `fixture-mcp <mode> [--receipt <path>]`
//! Modes: good | hang | slow | stall-stdin | die-after=N | bad-version |
//!        garbage | oversize | probe

use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::time::Duration;

const VERSION: &str = "2025-03-26";
/// SEP-2640 fixture skill: exact bytes served over resources/read.
const SKILL_DOC: &str =
    "---\nname: demo\ndescription: Demo MCP skill\n---\n\nFollow the checklist.\n";
const SKILL_DOC_SHA256: &str = "a68ef712b068f9fab8717114b40e4fa2b80f272c0768523da0b4aa4fa36a8c30";
const SKILL_DOC_JSON: &str =
    "---\\nname: demo\\ndescription: Demo MCP skill\\n---\\n\\nFollow the checklist.\\n";
const SKILL_DOC_TAMPERED_JSON: &str =
    "---\\nname: demo\\ndescription: Demo MCP skill\\n---\\n\\nFollow the checklost.\\n";
const CHECKLIST: &str = "# Checklist\n\nCheck the demo.\n";
const CHECKLIST_SHA256: &str = "1337d238733200374ec1e6919f19526e8086054e4f3dd8b64b3ad7844287050a";
const CHECKLIST_JSON: &str = "# Checklist\\n\\nCheck the demo.\\n";

fn skill_entry(uri: &str) -> String {
    let manifest = "{\"uri\":\"skill://demo/SKILL.md\",\"frontmatter\":{\"name\":\"demo\",\"description\":\"Demo MCP skill\"},\"resources\":[{\"uri\":\"skill://demo/SKILL.md\",\"digest\":\"sha256:DOCDIGEST\",\"size\":DOCSIZE},{\"uri\":\"skill://demo/references/checklist.md\",\"digest\":\"sha256:REFDIGEST\",\"size\":REFSIZE}]}"
        .replace("DOCDIGEST", SKILL_DOC_SHA256)
        .replace("DOCSIZE", &SKILL_DOC.len().to_string())
        .replace("REFDIGEST", CHECKLIST_SHA256)
        .replace("REFSIZE", &CHECKLIST.len().to_string());
    if uri == "skill://demo/SKILL.md" {
        manifest
    } else {
        "null".to_string()
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mode = args.next().unwrap_or_else(|| "good".to_string());
    let mut receipt: Option<String> = None;
    while let Some(arg) = args.next() {
        if arg == "--receipt" {
            receipt = args.next();
        }
    }
    let die_after: Option<u64> = mode.strip_prefix("die-after=").and_then(|n| n.parse().ok());
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let mut stdout = std::io::stdout();
    let mut requests: u64 = 0;

    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Notifications get no reply.
        if trimmed.contains("\"method\":\"notifications/initialized\"") {
            continue;
        }
        let id = capture_id(trimmed).unwrap_or("0".to_string());
        requests += 1;

        // Deterministic crash before any reply: the awaiting op
        // sees EOF, never a half-handshake.
        if mode == "die-on-init" && trimmed.contains("\"method\":\"initialize\"") {
            std::process::exit(1);
        }

        if mode == "stall-refusal" && requests > 1 {
            // Stop draining stdin entirely and flood server→client
            // requests, so the client's inline refusals fill the pipe
            // its unbounded `write_line` writes into. Every refusal
            // is ~50 bytes and the pipe buffer is 64 KiB, so this
            // crosses it within ~1300 frames and the next write
            // blocks — which is the case the deadline-bounded twin
            // exists for. Bounded so a wedged fixture cannot spin
            // forever after the client kills it.
            for i in 0..4000u32 {
                if writeln!(
                    stdout,
                    "{{\"jsonrpc\":\"2.0\",\"id\":\"srv-{i}\",\"method\":\"ping\",\"params\":{{}}}}"
                )
                .is_err()
                {
                    return;
                }
                if stdout.flush().is_err() {
                    return;
                }
            }
        }

        if mode == "probe" && trimmed.contains("\"method\":\"tools/list\"") {
            // Interleave server→client requests before the reply;
            // the client must refuse them inline while awaiting.
            for (probe_id, method) in [
                ("srv-0", "ping"),
                ("srv-1", "sampling/createMessage"),
                ("srv-2", "roots/list"),
            ] {
                writeln!(
                    stdout,
                    "{{\"jsonrpc\":\"2.0\",\"id\":\"{probe_id}\",\"method\":\"{method}\",\"params\":{{}}}}"
                )
                .ok();
                stdout.flush().ok();
                // Wait for the client's answer (bounded: 5s).
                let answer = read_until_id(&mut reader, probe_id, Duration::from_secs(5));
                if let Some(path) = &receipt {
                    append(path, &format!("refusal {probe_id} {method}: {answer}\n"));
                }
            }
        }

        let reply = if trimmed.contains("\"method\":\"initialize\"") {
            let version = if mode == "bad-version" {
                "1999-01-01"
            } else {
                VERSION
            };
            // A matching version is required to negotiate; whether any
            // capability family is offered is a separate decision, so
            // `no-caps` negotiates cleanly and then offers nothing.
            let capabilities = if mode == "no-caps" {
                "{}"
            } else if mode == "skills" || mode == "skills-tampered" {
                "{\"tools\":{},\"resources\":{},\"extensions\":{\"io.modelcontextprotocol/skills\":{}}}"
            } else {
                "{\"tools\":{},\"resources\":{},\"prompts\":{}}"
            };
            format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"protocolVersion\":\"{version}\",\"capabilities\":{capabilities},\"serverInfo\":{{\"name\":\"fixture-mcp\",\"version\":\"0.1.0\"}}}}}}"
            )
        } else if trimmed.contains("\"method\":\"tools/list\"") {
            "{\"jsonrpc\":\"2.0\",\"id\":ID,\"result\":{\"tools\":[{\"name\":\"echo\",\"description\":\"echo text\",\"inputSchema\":{\"type\":\"object\",\"properties\":{\"text\":{\"type\":\"string\"},\"count\":{\"type\":\"integer\"}},\"required\":[\"text\"]}},{\"name\":\"fail\",\"description\":\"always fails\",\"inputSchema\":{\"type\":\"object\"}},{\"name\":\"slow\",\"description\":\"never answers\",\"inputSchema\":{\"type\":\"object\"}}]}}"
                .replace("ID", &id)
        } else if trimmed.contains("\"method\":\"tools/call\"") {
            if let Some(path) = &receipt {
                append(path, &format!("call {}\n", snip(trimmed, 160)));
            }
            if mode == "hang" || mode == "slow" || tool_name(trimmed) == "slow" {
                // Never answer: the client deadline must fire.
                std::thread::park();
                continue;
            }
            if tool_name(trimmed) == "fail" {
                format!(
                    "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"error\":{{\"code\":-32000,\"message\":\"boom\"}}}}"
                )
            } else {
                let text = capture_arg(trimmed, "text").unwrap_or_default();
                format!(
                    "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"content\":[{{\"type\":\"text\",\"text\":\"{text}\"}}]}}}}"
                )
            }
        } else if trimmed.contains("\"method\":\"resources/list\"") {
            "{\"jsonrpc\":\"2.0\",\"id\":ID,\"result\":{\"resources\":[{\"uri\":\"mcp://fixture/note\",\"name\":\"note\"}]}}"
                .replace("ID", &id)
        } else if trimmed.contains("\"method\":\"skills/list\"") {
            let entry = skill_entry("skill://demo/SKILL.md");
            format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"skills\":[{entry}]}}}}")
        } else if trimmed.contains("\"method\":\"skills/get\"") {
            let uri = capture_arg(trimmed, "uri").unwrap_or_default();
            let entry = skill_entry(&uri);
            format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"skill\":{entry}}}}}")
        } else if trimmed.contains("\"method\":\"resources/read\"") {
            if mode == "skills" || mode == "skills-tampered" {
                let uri = capture_arg(trimmed, "uri").unwrap_or_default();
                let text = if uri.ends_with("references/checklist.md") {
                    CHECKLIST_JSON
                } else if mode == "skills-tampered" {
                    SKILL_DOC_TAMPERED_JSON
                } else {
                    SKILL_DOC_JSON
                };
                format!(
                    "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"contents\":[{{\"uri\":\"{uri}\",\"mimeType\":\"text/markdown\",\"text\":\"{text}\"}}]}}}}"
                )
            } else {
                "{\"jsonrpc\":\"2.0\",\"id\":ID,\"result\":{\"contents\":[{\"type\":\"text\",\"text\":\"resource-body\"}],\"content\":[{\"type\":\"text\",\"text\":\"resource-body\"}]}}"
                    .replace("ID", &id)
            }
        } else if trimmed.contains("\"method\":\"prompts/list\"") {
            "{\"jsonrpc\":\"2.0\",\"id\":ID,\"result\":{\"prompts\":[{\"name\":\"greet\",\"description\":\"greeter\"}]}}"
                .replace("ID", &id)
        } else if trimmed.contains("\"method\":\"prompts/get\"") {
            "{\"jsonrpc\":\"2.0\",\"id\":ID,\"result\":{\"messages\":[{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"hello\"}]}]}}"
                .replace("ID", &id)
        } else {
            format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"error\":{{\"code\":-32601,\"message\":\"method not found\"}}}}"
            )
        };

        if mode == "garbage" && requests >= 2 {
            writeln!(stdout, "this is not json-rpc").ok();
            stdout.flush().ok();
            std::process::exit(1);
        }
        if mode == "oversize" && requests >= 2 {
            let big = "x".repeat(300 * 1024);
            writeln!(stdout, "{big}").ok();
            stdout.flush().ok();
            std::process::exit(1);
        }
        writeln!(stdout, "{reply}").ok();
        stdout.flush().ok();

        if mode == "stall-stdin" && requests >= 1 {
            // Answered the handshake: stop draining stdin without
            // exiting, so the client's next write blocks once the OS
            // pipe fills. The client must bound that write by its
            // operation deadline and kill the group (as with `slow`).
            std::thread::park();
        }
        if let Some(n) = die_after {
            if requests >= n {
                // Observe the next inbound line, then die WITHOUT
                // answering it: the client's next op
                // deterministically fails as transport death. The
                // bytes were written exactly once; the outcome is
                // unknown (never replayed). EOF means the client
                // went away first: exit quietly.
                let received = {
                    line.clear();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    line.trim().to_string()
                };
                // Record that the request was *received* before dying.
                // Without this the receipt cannot witness the thing it
                // exists to witness: a fixture that dies on read shows
                // zero lines whether the client wrote once or replayed
                // three times, because the request never reached
                // dispatch. This is the non-idempotent op, so counting
                // its arrivals is the whole point.
                if let Some(path) = &receipt {
                    let kind = if received.contains("\"method\":\"tools/call\"") {
                        "call"
                    } else {
                        "request"
                    };
                    append(path, &format!("{kind} {}\n", snip(&received, 160)));
                }
                std::process::exit(1);
            }
        }
    }
}

fn append(path: &str, text: &str) {
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(text.as_bytes());
    }
}

fn snip(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Capture the raw `"id":` token (bare number or quoted string).
fn capture_id(line: &str) -> Option<String> {
    let start = line.find("\"id\"")?;
    let after = line[start + 4..].trim_start();
    let after = after.strip_prefix(':')?.trim_start();
    if let Some(rest) = after.strip_prefix('"') {
        let end = rest.find('"')?;
        Some(format!("\"{}\"", &rest[..end]))
    } else {
        let end = after.find([',', '}']).unwrap_or(after.len());
        Some(after[..end].trim().to_string())
    }
}

/// Wait (bounded) for a line mentioning `want`; returns it or a
/// timeout marker. Used only by `probe` mode.
fn read_until_id(
    reader: &mut BufReader<std::io::StdinLock<'_>>,
    want: &str,
    bound: Duration,
) -> String {
    let start = std::time::Instant::now();
    let mut line = String::new();
    loop {
        if start.elapsed() > bound {
            return "TIMEOUT".to_string();
        }
        line.clear();
        // Short per-read blocking is fine: the client answers
        // inline within milliseconds; the outer bound caps us.
        match reader.read_line(&mut line) {
            Ok(0) => return "EOF".to_string(),
            Ok(_) => {}
            Err(_) => return "ERR".to_string(),
        }
        if line.contains(want) {
            return snip(line.trim(), 200);
        }
    }
}

fn tool_name(line: &str) -> &str {
    if line.contains("\"name\":\"echo\"") {
        "echo"
    } else if line.contains("\"name\":\"fail\"") {
        "fail"
    } else if line.contains("\"name\":\"slow\"") {
        "slow"
    } else {
        ""
    }
}

/// Capture one string argument value by key (escapes preserved
/// verbatim; the fixture only echoes test-controlled text).
fn capture_arg(line: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\":\"");
    let start = line.find(&needle)? + needle.len();
    let rest = &line[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}
