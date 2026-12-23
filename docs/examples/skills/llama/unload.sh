#!/bin/sh
# unload.sh — unload one model and wait for it through the shared backend.
exec python3 "$(dirname "$0")/llama.py" unload
