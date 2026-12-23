# Wisp meta-harness v0

Wisp remains a free-flow coding harness. Tasks, workers, goals and review are
optional projections over the same durable journal; none is a prerequisite for
an ordinary turn.

## Durable flow

`ordinary turn` → optional task descriptor → durable turn start → bounded
provider/tool milestones → successful effect receipts → terminal outcome →
optional review gate → web/CLI projection.

The live stream is an optimization. Reload and follow reconstruct state from
the journal, so a dropped notification cannot manufacture or erase completion.

## Policy

New profiles and new chats default to `allow-explicit` (YOLO). Ask and Deny
are explicit choices. Existing sessions retain their persisted policy. UI must
show profile default and current session policy separately.

## Trace and receipts

A turn trace is keyed to the existing journal sequence and includes bounded
milestones for provider attempts, tool admission, approvals, results, retries,
cancellation and terminal outcome. Raw provider bytes are not copied into the
trace projection.

A file receipt is emitted only after an operation succeeds. It contains a
project-relative path, operation, byte length, digest metadata and journal/task
reference. Failed, denied or approval-pending operations do not receive a
success receipt. Unknown effects after a crash remain unknown rather than being
claimed as success.

## Tasks, workers and review

Tasks are optional durable records with opaque IDs, parent/goal linkage and
state transitions. Fan-out workers remain in separate session roots; parent
records link to child handoff sequences rather than copying child history.

Review defaults to `none`. A task may require tests, diff review or human
approval. A task with required review settles as `completed_pending_review`
until an explicit approved review record exists. Rejection, cancellation and
unknown effects are never collapsed into success.

## Current web surface

The browser exposes turn-scoped Activity, explicit profile/session policy
labels, and a bounded working-tree diff route. Further task/worker/review UI
must consume these journal-backed records rather than inventing browser-only
state.

## Deferred

Recurring background automation, extension lifecycle, sandbox implementation,
image input, cross-platform proof and live-model benchmarking are outside v0.
