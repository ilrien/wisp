#!/bin/sh
# Deterministic ABI-v0 subprocess fixture for local-plugin lifecycle
# tests. The mode is a literal manifest argument: ok, collision, or fail.
set -eu
mode=${1:-ok}
marker=${WISP_TEST_PLUGIN_MARKER:-}
if [ -n "$marker" ]; then
    printf '%s:%s\n' "$mode" "$$" >>"$marker"
fi
if [ "$mode" = fail ]; then
    exit 9
fi
IFS= read -r handshake
printf '%s\n' '{"id":"h1","jsonrpc":"2.0","result":{"protocol":"0.1.0"}}'
while IFS= read -r call; do
    case "$call" in
        *'"id":"c-1"'*)
            printf '%s\n' '{"id":"c-1","jsonrpc":"2.0","result":{"data":"bG9jYWw="}}'
            ;;
    esac
done
