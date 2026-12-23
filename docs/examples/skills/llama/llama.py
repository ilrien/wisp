#!/usr/bin/env python3
"""llama skill backend: list, load, unload on a llama.cpp router.

One verb per argv[1]; params JSON on stdin, result JSON on stdout,
one diagnostic line on stderr and exit 1 on failure. Only the
standard library, only HTTP, and the server stays the operator's:
nothing here starts, stops, downloads, or installs anything.
"""

import json
import os
import sys
import time
import urllib.error
import urllib.request

DEFAULT_SERVER = "http://127.0.0.1:8080"
REQUEST_TIMEOUT_SECS = 15


def fail(message):
    sys.stderr.write(message + "\n")
    sys.exit(1)


def read_params():
    raw = sys.stdin.read()
    if not raw.strip():
        return {}
    try:
        params = json.loads(raw)
    except json.JSONDecodeError as error:
        fail("params are not JSON: %s" % error)
    if not isinstance(params, dict):
        fail("params must be a JSON object")
    return params


def normalize_server(value):
    url = (value or "").strip()
    if not url:
        fail("server URL is empty")
    if not (url.startswith("http://") or url.startswith("https://")):
        fail("server URL must use http or https: %r" % value)
    url = url.rstrip("/")
    if url.endswith("/v1"):
        url = url[: -len("/v1")]
    return url or fail("server URL is empty")


def resolve_server(params):
    configured = params.get("server")
    if isinstance(configured, str) and configured.strip():
        return normalize_server(configured)
    env = os.environ.get("LLAMA_BASE_URL", "").strip()
    if env:
        return normalize_server(env)
    return DEFAULT_SERVER


def resolve_api_key(params):
    configured = params.get("api_key")
    if isinstance(configured, str) and configured.strip():
        return configured.strip()
    env = os.environ.get("LLAMA_API_KEY", "").strip()
    return env or None


def request(server, api_key, method, path, body=None):
    data = None
    headers = {}
    if body is not None:
        data = json.dumps(body).encode("utf-8")
        headers["Content-Type"] = "application/json"
    if api_key:
        headers["Authorization"] = "Bearer %s" % api_key
    url = server + path
    try:
        req = urllib.request.Request(url, data=data, headers=headers, method=method)
        with urllib.request.urlopen(req, timeout=REQUEST_TIMEOUT_SECS) as response:
            payload = response.read().decode("utf-8", "replace")
    except urllib.error.HTTPError as error:
        detail = ""
        try:
            payload = json.loads(error.read().decode("utf-8", "replace"))
            message = (payload.get("error") or {}).get("message")
            if isinstance(message, str) and message:
                detail = ": %s" % message
        except Exception:
            pass
        fail("llama.cpp returned HTTP %s for %s %s%s" % (error.code, method, path, detail))
    except urllib.error.URLError as error:
        reason = error.reason
        detail = reason if isinstance(reason, str) else getattr(reason, "strerror", None) or reason
        fail("could not reach llama.cpp server at %s: %s" % (server, detail))
    except (TimeoutError, OSError) as error:
        fail("could not reach llama.cpp server at %s: %s" % (server, error))
    if not payload.strip():
        return None
    try:
        return json.loads(payload)
    except json.JSONDecodeError:
        fail("llama.cpp returned invalid JSON for %s %s" % (method, path))


def router_catalog(server, api_key):
    payload = request(server, api_key, "GET", "/models")
    entries = payload.get("data") if isinstance(payload, dict) else None
    if not isinstance(entries, list):
        fail(
            "server at %s is not running in llama.cpp router mode "
            "(GET /models has no model list)" % server
        )
    catalog = []
    for entry in entries:
        status = (entry.get("status") or {}) if isinstance(entry, dict) else {}
        model_id = entry.get("id") if isinstance(entry, dict) else None
        value = status.get("value") if isinstance(status, dict) else None
        if not isinstance(model_id, str) or not isinstance(value, str):
            fail(
                "server at %s is not running in llama.cpp router mode "
                "(GET /models entries lack router status)" % server
            )
        exit_code = status.get("exit_code")
        catalog.append(
            {
                "id": model_id,
                "status": value,
                "source": entry.get("source"),
                "failed": bool(status.get("failed", False)),
                "exit_code": exit_code if isinstance(exit_code, int) else None,
            }
        )
    return catalog


def emit(payload):
    sys.stdout.write(json.dumps(payload, indent=2) + "\n")


def cmd_list(server, api_key, params):
    del params
    emit({"server": server, "models": router_catalog(server, api_key)})


def wait_for(server, api_key, model, want, poll_secs, wait_secs):
    deadline = time.monotonic() + wait_secs
    last = None
    while True:
        catalog = router_catalog(server, api_key)
        entry = next((row for row in catalog if row["id"] == model), None)
        if entry is None:
            if want == "unloaded":
                return False
            fail("model %r disappeared from the router catalog" % model)
        last = entry["status"]
        if entry["failed"]:
            code = entry["exit_code"]
            detail = "" if code is None else " (exit code %s)" % code
            fail("model %r failed to load%s" % (model, detail))
        if last == want:
            return True
        if time.monotonic() >= deadline:
            fail("model %r still %s after %ss" % (model, last, wait_secs))
        time.sleep(poll_secs)


def cmd_load(server, api_key, params):
    model = params.get("model")
    if not isinstance(model, str) or not model.strip():
        fail("load needs {\"model\": \"<id>\"} on stdin (--params '{\"model\": ...}')")
    wait_secs = params.get("wait_secs", 60)
    if not isinstance(wait_secs, (int, float)) or wait_secs <= 0:
        fail("wait_secs must be a positive number of seconds")
    request(server, api_key, "POST", "/models/load", {"model": model})
    wait_for(server, api_key, model, "loaded", 0.25, wait_secs)
    emit({"id": model, "status": "loaded"})


def cmd_unload(server, api_key, params):
    model = params.get("model")
    if not isinstance(model, str) or not model.strip():
        fail("unload needs {\"model\": \"<id>\"} on stdin (--params '{\"model\": ...}')")
    wait_secs = params.get("wait_secs", 60)
    if not isinstance(wait_secs, (int, float)) or wait_secs <= 0:
        fail("wait_secs must be a positive number of seconds")
    request(server, api_key, "POST", "/models/unload", {"model": model})
    present = wait_for(server, api_key, model, "unloaded", 0.1, wait_secs)
    emit({"id": model, "status": "unloaded", "present": present})


VERBS = {"list": cmd_list, "load": cmd_load, "unload": cmd_unload}


def main(argv):
    if len(argv) != 2 or argv[1] not in VERBS:
        fail("usage: llama.py {list|load|unload} < params.json")
    params = read_params()
    server = resolve_server(params)
    api_key = resolve_api_key(params)
    VERBS[argv[1]](server, api_key, params)


if __name__ == "__main__":
    main(sys.argv)
