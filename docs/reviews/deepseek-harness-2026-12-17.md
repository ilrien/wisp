# Wisp and DeepSeek Harness · 17 December 2026

The implementation queue is [deepseek-harness-tasklist.md](deepseek-harness-tasklist.md).

This compares the [official DSH walkthrough](https://www.deepseek.com/en/harness/) and [Web UI guide](https://github.com/deepseek-ai/deepseek-harness/blob/master/docs/user/guide/index.md) against Wisp’s local browser implementation. It is a product review. No comparative model or latency benchmark was run.

Both products open a local browser workspace and extend the agent through plugins. [DSH](https://github.com/deepseek-ai/deepseek-harness) builds its runtime around Cordis and warns that its preview APIs may change. Wisp has a frozen v0 protocol and an offline loadout. Keep those constraints when borrowing interface ideas.

## Recommended order

1. **Trace a failed turn.** DSH exposes tool inputs, results and timing in a searchable execution view. Wisp already has numbered prompts and expandable [Activity records](../../dist/web/app.js). Connect them. From marker 45, open Activity filtered to turn 45, find the failing command, inspect its recorded outcome, then return to the same scroll position and draft. Test after reload. Label missing timing as unavailable.
2. **Review the files a turn changed.** DSH shows per-turn file diffs. Wisp’s canvas can preview an excerpt, which alone cannot establish who made a change. Extend the [coding smoke fixture](../../scripts/web-smoke.cjs) with a user edit in the same file. Show verified edits by turn and flag uncertain attribution. Keep unrelated staged and unstaged changes intact.
3. **Make capabilities discoverable.** DSH surfaces plugins and automation in its navigation, with several features marked experimental. Give Wisp’s hub a shortcut to the local extension inventory. Show the owning plugin, granted contributions and unavailable actions. Test that an ungranted widget stays inert. Keep installation and distribution out of this flow.

The first two improvements answer the questions a developer faces after an interrupted run. What executed? Which changes should I review? Preserve the compact composer and use the existing timeline and Settings for details.
