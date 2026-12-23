#!/usr/bin/env python3
"""Reconstruct pre-EVE-02 docs from archived tool records; never execute them."""
import hashlib
import json
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[3]
records = json.loads((HERE / 'history.json').read_text())
state = {}
for rec in records['preservation']:
    if not rec['success']:
        continue
    args = rec['arguments']
    path = rec['path']
    if rec['name'] == 'write':
        state[path] = args['content']
    elif rec['name'] == 'copy':
        state[path] = (HERE / args['archived_source']).read_text()
    else:
        original = state[path]
        replacements = []
        for edit in args['edits']:
            old = edit['oldText']
            assert original.count(old) == 1, (rec['line'], path)
            start = original.index(old)
            replacements.append((start, start + len(old), edit['newText']))
        replacements.sort(reverse=True)
        previous = len(original)
        for start, end, new in replacements:
            assert end <= previous
            original = original[:start] + new + original[end:]
            previous = start
        state[path] = original

for path, historical in sorted(state.items()):
    expected = historical.encode()
    current = (ROOT / path).read_bytes()
    assert expected == current, f'Historical mismatch: {path}'
    print(f'PASS {path} sha256={hashlib.sha256(current).hexdigest()}')
assert len(state) == 9, f'Unexpected baseline file count: {len(state)}'
print(f'PASS: {len(state)} pre-bootstrap documents byte-identical')
print(f"Action history: {len(records['bootstrap_actions'])} tool calls; inspect arguments in history.json")
