#!/usr/bin/env bash
# RUSTC_WORKSPACE_WRAPPER payload for the build-script lint: route the
# compilation through clippy-driver at the production bar (`--deny
# warnings`, which upgrades the workspace `clippy::unwrap_used`
# policy to a hard error). Cargo invokes this wrapper only for
# workspace members, so registry dependencies keep plain rustc.
exec clippy-driver "$@" --deny warnings
