# Worktrees v0 (`wisp worktree`)

A hundred agents on one repository do not merely overwrite each other's
files. They contend for the same **index**, the same **lock file**
(`.git/index.lock`), and the same **branch** — and the contention shows
up as an agent's commit failing for a reason that has nothing to do
with the agent's work.

Git's answer to that is a **worktree**: a second working tree of the
same repository, on its own branch, sharing the object store but not
the index. Two agents in two worktrees do not fight, because there is
nothing to fight over.

This is the mechanism that makes a fleet of agents on one repository
possible, and it is a **supervisor's** tool: the worktree is made
*for* a session, before that session starts, and the work is merged
back when it is done.

## The command

```text
wisp worktree add    [--project <dir>] --name <name>
wisp worktree list   [--project <dir>]
wisp worktree merge  [--project <dir>] --name <name>
wisp worktree remove [--project <dir>] --name <name>
```

- `--project` is the repository. It defaults to the current directory,
  and it may be a directory **inside** the repository — the
  repository's own root is asked of git, not guessed.
- `--name` is the worktree's identity. Its branch is `wisp/<name>`.

Exit 0 is the work done, 1 is a git that said no, 2 is a refusal that
changed nothing. The two are different facts, and a script that asked
for a worktree deserves to be able to tell them apart.

## The rules

**The name is the identity.** The name becomes a directory name and a
branch suffix, so it is held to what both can carry: no separator, no
whitespace, no leading dash, no trailing dot, at most 64 bytes, and
only letters, digits, `.`, `_` and `-`. A name that could be a path or
an option is refused before anything is touched.

**The branch lives in a namespace.** `wisp/<name>`, always. The
namespace means an agent's branch cannot collide with the
repository's own, and the prefix means the branch can never be read as
an option — whatever `<name>` is.

**The worktrees live beside the repository**, in `<repo>-worktrees/`.
Beside, not inside: a directory inside the repository is untracked
noise in the repository's own status, and a repository that sees a
hundred agent worktrees in its own `git status` is a repository nobody
can read.

**Adding is idempotent.** A worktree already on that branch is reused,
not duplicated: a second `add` is a lookup. A branch that exists
without a worktree is checked out rather than recreated.

**Merging is safe or it is nothing.** A merge into a repository with
uncommitted changes is refused *before* it starts — a merge over
uncommitted work can lose it. A merge that conflicts is **aborted**,
so the repository is left as it was found rather than mid-conflict for
someone else to clean up, and the conflicting files are named.

**Removing is git's refusal, not ours.** Git refuses to remove a
worktree with modified or untracked files, and that refusal is the
point: a session's journal lives in the working tree as untracked
files, so a worktree that holds a transcript cannot be removed by
accident.

## Where the session comes in

The session's **project** is where its tools run; the session's
**root** is where its journal lives. They are different places, and
that is what lets an agent work in a worktree while its transcript
stays where the supervisor can find it:

```sh
wisp worktree add --project /repo --name s-1      # → /repo-worktrees/s-1
cd /repo-worktrees/s-1
wisp chat /journals/s-1                            # the journal is elsewhere
```

The **worker** is the same shape, and it is the one that matters at
scale: `wisp worker --session-root <root> --session <id> --worktree
<name>` makes the tree and then works in it. The tree is made *before*
the session opens — it is the session's working directory, not
something the session makes for itself — and the worker says where it
works, because "where did my agent's work go" is a question the answer
should already be on the record.

The **fan-out** is the case this is for. `wisp fanout <root> <workers>
--worktrees <task>` gives each worker its own tree, named after the
worker's own identity — so the tree a worker works in is the tree its
branch lives on, the tree `wisp worktree merge` merges back, and two
workers of one fan-out never share a tree. Without it, N workers work
in the same directory, in the same repository, on the same branch, and
the contention shows up as a worker's commit failing for a reason that
has nothing to do with the worker's work.

The same flag is available inside a session: `/fanout <workers>
--worktrees <task>`.

Each worktree is a clean checkout of the repository's committed tree on
branch `wisp/<name>`. A worker in it sees committed project docs such as
`AGENTS.md`, while ignored `.wisp-chat` memory and agents are not copied
into the tree; it still inherits the parent's environment, credentials,
and active local profile selection. `wisp worktree merge --project <repo>
--name <name>` fast-forwards a worker's committed branch into the main
tree while the repository is clean. The worker inheritance boundary is
specified in
[`subagent-fanout-v0.md`](subagent-fanout-v0.md#what-a-worker-inherits-as-shipped).

## What it is not

- **Not a plugin method.** `wisp-git` serves three read-only verbs to
  sessions, and this is none of them: a session does not get to make
  worktrees for itself. The worktree side is a library the CLI drives.
- **Not the network.** `worktree`, `branch`, `merge` and `status` are
  local verbs. Nothing here fetches, pushes, or clones.
- **Not a sandbox.** A worktree is a working tree, not a boundary: an
  agent in a worktree can still read the whole repository, and can
  still write outside it. What it removes is the *contention*, not the
  *authority*.
