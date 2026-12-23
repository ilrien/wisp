---
name: llama
description: Manage models on an operator-run llama.cpp router server (list, load, unload).
tools:
  - name: list
    description: List the router's models with their load statuses.
    run: list.sh
  - name: load
    description: Load a model on the router and wait until it reads loaded.
    run: load.sh
  - name: unload
    description: Unload a model on the router and wait until it reads unloaded.
    run: unload.sh
---
# llama — local model manager

Talk to a llama.cpp server in **router mode** that the operator
already runs. This skill never starts a server, never downloads
weights or binaries, and never touches anything but the router's
HTTP API.

## Wiring

Every tool reads params JSON on stdin and writes result JSON on
stdout:

```sh
wisp skills run llama list --params '{"server": "http://127.0.0.1:8080"}' ~/skills
wisp skills run llama load --params '{"model": "qwen3:4b"}' ~/skills
wisp skills run llama unload --params '{"model": "qwen3:4b"}' ~/skills
```

`server` falls back to `$LLAMA_BASE_URL`, then
`http://127.0.0.1:8080`. `api_key` falls back to
`$LLAMA_API_KEY`, then none. `load`/`unload` take `wait_secs`
(seconds to poll for the target status, default 60); pass
`--timeout` past it when loading large weights.

Inference stays where it already is: `wisp login llamacpp
[base-url]`, then `/model llamacpp <id>`. The ids this skill
lists are the ids the picker takes.
