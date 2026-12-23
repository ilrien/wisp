#!/usr/bin/env python3
"""A scripted OpenAI-compatible provider, for driving a real session.

    python3 crates/cli/tests/fixtures/mock_provider.py <port> [delay]

The terminal-surface audit (docs/reviews/tui-parity-audit.md) needs a
live session whose *turn* can be watched: a real provider is not
available offline, and the point of the captures is the surface, not
the model. This fixture answers with one text fragment, three tool
plans (`fs/read`, `bash/run`, `fs/write`) and a closing sentence, so a
run exercises the transcript, the tool strip, the approval prompt and
the live row in one turn.

The optional delay holds the first answer back, which is how a capture
reaches the state where the provider is thinking and the surface is
idle — the state the operator's own screenshot shows.

It is a fixture, not a claim about a real provider: it speaks the
OpenAI-compatible wire shape the shipped adapter speaks
(`crates/provider/src/openai.rs`) and nothing else.
"""

import json
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 8931
DELAY = float(sys.argv[2]) if len(sys.argv) > 2 else 0.0

TURN = {"n": 0}


def carries_a_tool_result(body):
    """Whether the request already carries a tool result."""
    try:
        parsed = json.loads(body.decode("utf-8", "replace"))
    except ValueError:
        return False
    for message in parsed.get("messages", []):
        if message.get("role") == "tool":
            return True
    return False


def sse(chunks):
    body = ""
    for chunk in chunks:
        body += "data: " + json.dumps(chunk) + "\n\n"
    body += "data: [DONE]\n\n"
    return body.encode()


def text_delta(text):
    return {"choices": [{"delta": {"content": text}, "finish_reason": None}]}


def tool_delta(index, call_id, name, arguments):
    return {
        "choices": [
            {
                "delta": {
                    "tool_calls": [
                        {
                            "index": index,
                            "id": call_id,
                            "function": {"name": name, "arguments": arguments},
                        }
                    ]
                },
                "finish_reason": None,
            }
        ]
    }


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def do_POST(self):
        length = int(self.headers.get("content-length", "0"))
        body_in = self.rfile.read(length)
        # The script follows the conversation, not a request counter: a
        # request that already carries a tool result is a follow-up
        # round, and every other request opens a new turn. A counter
        # would hand the wrong half of the script to the second
        # surface that talks to the same fixture.
        turn = TURN["n"]
        TURN["n"] += 1
        if not carries_a_tool_result(body_in):
            if DELAY:
                time.sleep(DELAY)
            body = sse(
                [
                    text_delta("Let me look at the project first.\n"),
                    tool_delta(0, "call-read-1", "fs/read", json.dumps({"path": "README.md"})),
                    tool_delta(
                        1,
                        "call-bash-1",
                        "bash/run",
                        json.dumps({"command": "sleep 8 && printf 'ok\\n'"}),
                    ),
                    tool_delta(
                        2,
                        "call-write-1",
                        "fs/write",
                        json.dumps({"path": "notes.txt", "content": "hello\n"}),
                    ),
                    {"choices": [{"delta": {}, "finish_reason": "tool_calls"}]},
                    {
                        "choices": [],
                        "usage": {
                            "prompt_tokens": 412,
                            "completion_tokens": 88,
                            "total_tokens": 500,
                        },
                    },
                ]
            )
        else:
            body = sse(
                [
                    text_delta("All three calls are done.\n"),
                    {"choices": [{"delta": {}, "finish_reason": "stop"}]},
                    {
                        "choices": [],
                        "usage": {
                            "prompt_tokens": 900,
                            "completion_tokens": 40,
                            "total_tokens": 940,
                        },
                    },
                ]
            )
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


if __name__ == "__main__":
    server = ThreadingHTTPServer(("127.0.0.1", PORT), Handler)
    print(f"mock provider on 127.0.0.1:{PORT}", flush=True)
    server.serve_forever()
