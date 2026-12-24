#!/usr/bin/env bash
# Resolves the GNU tools the packaging and smoke scripts call, and
# fails with an install line when they are missing.
#
# macOS ships BSD `stat` and BSD `tar`, and Homebrew installs the GNU
# ones as `gstat` and `gtar`; it has no `sha256sum` at all, only
# `shasum`. The scripts need GNU `sha256sum`, GNU `stat -c` and GNU
# `tar --sort=name`, so the names they call are resolved here once
# and every script uses the resolved ones. The operator guide and
# the CI macOS job both install these tools; this file is what makes
# the names the scripts call match what those installs provide.
#
# Usage: source this file, then use $SHA256SUM, $STAT, and $TAR.
#
# It sets: SHA256SUM, STAT, TAR.
# It returns: 1 when a tool is missing, after printing why.

_resolve_gnu_tool() {
    # $1: the GNU name, $2..: the alternatives to try.
    local name=$1
    shift
    local candidate
    # macOS ships BSD stat and tar under the plain names while Homebrew
    # installs the GNU tools as gstat and gtar, so on Darwin the
    # alternatives must win before the plain name is considered.
    if [ "$(uname -s)" = "Darwin" ]; then
        for candidate in "$@"; do
            if command -v "$candidate" >/dev/null 2>&1; then
                printf '%s\n' "$candidate"
                return 0
            fi
        done
        if command -v "$name" >/dev/null 2>&1; then
            printf '%s\n' "$name"
            return 0
        fi
        return 1
    fi
    if command -v "$name" >/dev/null 2>&1; then
        printf '%s\n' "$name"
        return 0
    fi
    for candidate in "$@"; do
        if command -v "$candidate" >/dev/null 2>&1; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    return 1
}

if ! SHA256SUM="$(_resolve_gnu_tool sha256sum gsha256sum)"; then
    echo "missing GNU sha256sum (macOS: brew install coreutils)" >&2
    unset SHA256SUM
    return 1 2>/dev/null || exit 1
fi
if ! STAT="$(_resolve_gnu_tool stat gstat)"; then
    echo "missing GNU stat (macOS: brew install coreutils)" >&2
    unset STAT
    return 1 2>/dev/null || exit 1
fi
if ! TAR="$(_resolve_gnu_tool tar gtar)"; then
    echo "missing GNU tar (macOS: brew install gnu-tar)" >&2
    unset TAR
    return 1 2>/dev/null || exit 1
fi
