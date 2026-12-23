#!/usr/bin/env bash
# Author smoke path for the TypeScript starter plugin (EVE-68).
# Same expanded suite the wisp-templates gate runs: protocol,
# lifecycle, tool/echo, unknown-tool error, cooperative cancel of
# tool/wait, oversize-echo kill, provider walk with cancel close.
# (--stubborn is NOT passed: it only passes against a binary that
# ignores EOF. Expect 9 passed.)
# Usage: ./test.sh [ABSOLUTE_PATH_TO_wisp-conformance]
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
conf=${1:-"$PWD/../../target/debug/wisp-conformance"}
if [[ $conf != /* ]]; then
    echo "pass the ABSOLUTE path to the wisp-conformance binary" >&2
    exit 2
fi
# The default is the in-repo layout (templates/<starter>/../../target); a
# starter copied anywhere else resolves to a path that does not exist, and
# the old failure was a bare "No such file or directory" from the runner
# with no hint about the argument. Refuse with the usage line instead.
if [[ ! -x $conf ]]; then
    echo "wisp-conformance not found or not executable at $conf" >&2
    echo "usage: ./test.sh [ABSOLUTE_PATH_TO_wisp-conformance]" >&2
    exit 2
fi
node_bin=$(command -v node)
case $node_bin in
    /*) ;;
    *) echo "node not found on PATH" >&2; exit 2 ;;
esac
# Hermetic SDK unit tests first (built-ins only, no subprocess).
"$node_bin" test_wisp_sdk.mjs
big_params=$(node -e 'console.log(JSON.stringify({msg: "x".repeat(70000)}))')
"$conf" --protocol --lifecycle \
    --tool tool/echo --params '{"msg":"hi"}' --expect-ok '{"msg":"hi"}' \
    --tool tool/nope --params '{}' --expect-err '-32601:unknown_method' \
    --cancel tool/wait --params '{}' --code -32000 \
    --output-limit tool/echo --params "$big_params" \
    --provider 2:finish \
    -- "$node_bin" "$PWD/plugin.mjs"
