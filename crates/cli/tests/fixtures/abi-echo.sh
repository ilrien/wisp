#!/bin/sh
# Deterministic ABI-v0 subprocess fixture for local-plugin lifecycle
# tests. The mode is a literal manifest argument: ok, collision, fail,
# bad-handshake, hang-handshake, or crash-call.
set -eu
mode=${1:-ok}
marker=${WISP_TEST_PLUGIN_MARKER:-}
if [ -n "$marker" ]; then
    printf '%s:%s\n' "$mode" "$$" >>"$marker"
fi
case "$mode" in
    fail)
        printf 'fail-fixture-exited-before-handshake\n' >&2
        sleep 0.2
        exit 9
        ;;
    bad-handshake)
        IFS= read -r handshake
        printf '%s\n' '{"id":"h1","jsonrpc":"2.0","result":{"protocol":"9.9.9"}}'
        sleep 5
        exit 0
        ;;
    hang-handshake)
        printf 'hang-handshake-fixture\n' >&2
        sleep 30
        exit 0
        ;;
esac
IFS= read -r handshake
printf '%s\n' '{"id":"h1","jsonrpc":"2.0","result":{"protocol":"0.1.0"}}'
if [ "$mode" = crash-call ]; then
    IFS= read -r call || true
    printf 'crash-fixture-boom\n' >&2
    sleep 0.2
    exit 9
fi
while IFS= read -r call; do
    case "$call" in
        *'"id":"c-1"'*)
            printf '%s\n' '{"id":"c-1","jsonrpc":"2.0","result":{"data":"bG9jYWw="}}'
            ;;
    esac
done
