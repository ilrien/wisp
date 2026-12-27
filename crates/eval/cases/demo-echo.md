---
name: demo-echo
send: "hello behavioral evals"
description: "The demo runtime echoes the prompt without a model call."
---

# Committed example behavioral case for the loopback demo server
# (`docs/design/behavioral-evals-v0.md`).

check assistant_contains: "demo: echo: hello behavioral evals (no model called)"
check outcome: completed
check turns: 1
