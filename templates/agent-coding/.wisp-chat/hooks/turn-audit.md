---
name: turn-audit
class: advisory
events: session_started, turn_completed, tool_completed
channel: slack
description: Record lifecycle facts for the Slack audit trail
enabled: false
---

This declaration is shipped disabled so the template opens cleanly: an
enabled hook declaration binds an existing plugin hook contribution
named `turn-audit` with class `advisory`, and no plugin is installed in
a fresh copy. Set `enabled: true` once a loadout plugin contributes
that hook name.

The body is operator notes only and is never executed.
