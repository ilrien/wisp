#!/bin/sh
# list.sh — router catalog through the shared backend.
exec python3 "$(dirname "$0")/llama.py" list
