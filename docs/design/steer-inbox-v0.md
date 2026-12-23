# Steer inbox v0 (`wisp steer`)

The event stream made a session **watchable** from outside. It did not
make it **speakable**: a supervisor in another shell could see what a
worker was doing and could not say anything to it.

The session's own queue lives in the session's memory, so it is only
reachable from the keyboard in front of it. That is the right design
for one operator at one terminal, and the wrong one for a fleet: the
operator of a hundred workers is not at a hundred terminals, and the
run that needs changing is usually the one that is already working.

This is the other half of the tower: **an addressed, append-only inbox
in the session root**, which a supervisor writes and the running session
reads.

## The command

```
wisp steer --dir <session-root> --session <id> <message>
```

- `--dir` is the **session root** — the same root `wisp events` names.
  The inbox is at `<root>/steer.inbox`.
- `--session` is the session the message is **for**. It is required,
  for the same reason `wisp events` requires it: the session id is the
  operator's to state, and there is no default. Addressing the wrong
  session silently is worse than an argument.
- The message is the **rest of the line**: `wisp steer --dir r --session
  s stop and do the other thing` is one message, not two arguments.

Exit 0 is a message queued, 1 is a write that failed, 2 is a refusal
that wrote nothing.

The command says what it did — `steered: queued for session s-1 in
<path>` — and the word *queued* is the honest one. Writing a message
proves it was **said**; the journal proves it was **delivered**, and
only the second is a delivery.

## Who it reaches

The channel belongs to the **session** path, because that is where a
turn runs that a supervisor might want to change:

- an interactive session,
- a headless `wisp run`,
- and a fan-out's `wisp worker` — whose root is named for the worker it
  is, so `wisp steer --dir <fleet-dir>/<worker> --session <worker> "…"`
  reaches it while it is working.

The fleet's own pool is **not** sessions: its workers are threads of
one process with a scripted provider, so there is no turn there for a
message to steer. That is a property of the fleet's shape, not a
limit of the channel — a fleet whose workers were sessions would be
steerable today.

## The wire form

One message is one line:

```
eve/steer-v0 <base64 text> <token> <session>
```

| field | meaning |
|---|---|
| the schema | always `eve/steer-v0` — a reader that meets a line it does not understand can say *what* it did not understand rather than guessing at a message |
| the text | the message, base64 — the encoding the journal itself uses, so a reader that can read one can read the other |
| the token | the delivery receipt: unique per message, and what the journal records |
| the session | the session the message is for |

The text is base64 and the session comes **last** because a session id
may contain a space and a message may contain anything at all. Base64
keeps the line's fields unambiguous without an escaping scheme; the
session id is the one field that may hold a space, so it is the one
field with nothing after it.

## The rules

**The file is addressed, not shared.** One line is one message and the
line names the session it is for, so a root that holds more than one
session never hands a session another's message.

**An append is atomic.** The writer opens the file for append and
writes the whole line in one call, so two supervisors writing at the
same moment produce two whole lines and never half of one. A short
write is refused rather than retried: a retry would split the line.

**A torn tail is not a message.** Only a complete line is a message. A
half-written one is left where it is, the reader's offset does not move
past it, and the next read picks it up once the writer has finished it.

**The journal is the receipt.** The inbox says what was *said*; the
session's journal says what was *delivered*. The delivery is recorded
as a note of its own (`eve/chat-steer-v0`) carrying the token, so a
session that restarts reads its journal, learns which messages it has
already delivered, and does not deliver them again. A message that was
never delivered is still owed: nothing in the journal says otherwise.

**Nothing new means no read.** The inbox's length is compared with the
reader's offset before every read, so a turn that is streaming a
hundred fragments a second costs a stat per fragment rather than a
replay of the file.

**A steered message is a prompt, not a command.** A slash command or a
shell escape written by another process is refused, by name: the
operator's own line is the operator's authority, and a supervisor's
line is an instruction. The refusal is visible, because a supervisor
that cannot see why its message was dropped will send it again.

## What the session does with it

The session reads the inbox **while a turn runs** — after every
fragment, retry and heartbeat — and at the **start** of a turn, so a
message that arrived while the session was idle is carried by the turn
that starts next.

A message that arrives is **taken**, not delivered. The delivery
happens where the operator's own queued message is delivered:

- **Into a running turn**, when the follow-up chain is alive: the
  message rides the chain's next model request, so the model sees it
  mid-turn. This is steering — the same seam the operator's own queued
  message uses — and the message is journalled as the user note it is.
- **Into the next turn**, when the chain is not alive: the message
  waits for the turn that comes next, which is the follow-up the
  operator's own queued message gets.

A steered message is **not** the operator's message. It is not recalled
into the composer by `Alt+Up`, and a cancelled turn does not hand it
back: it belongs to the supervisor that wrote it, and it waits for the
turn that can carry it.

## The inbox is core-managed

The inbox is a file in the session root, and the session root is
core-managed: the quota ledger classifies every file under it and
refuses to open a session whose root holds a file it cannot classify.
The inbox has a category of its own (`inbox`) for the same reason the
journal does — it is durable, it is accounted for, and **a swept inbox
is a lost instruction**, so it is not a cache.

The **command inbox** (`command.inbox`, schema `eve/cmd-v0`) is the
sibling of this one and is accounted for the same way: a swept command
inbox is a lost command. It carries *commands* rather than prompts, and
the two are separate files under separate schemas on purpose — a prompt
is data the model reads, a command is control the session executes, and
one must not be able to smuggle the other. See
[`command-inbox-v0.md`](command-inbox-v0.md).

## What it is not

- **Not a protocol.** The protocol v0 ABI is frozen; this is a file
  and a command, not a new wire contract between processes that speak
  the plugin protocol.
- **Not a network.** The inbox is a file in the session's own root. No
  registry, no remote, no publish — the rule the whole tree keeps.
- **Not a second truth.** The inbox holds what was *said*; the journal
  holds what was *delivered*. The inbox is never read as a record of
  the conversation.
