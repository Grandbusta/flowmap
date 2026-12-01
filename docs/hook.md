# Automatic context (the hook)

Claude Code runs `flowmap hook` on every prompt. When the prompt looks like a code task with a matching symbol, flowmap adds the candidate edit points, the top flow in full and the other matching flows cut to the path to each edit point (~600–1,000 tokens) to the prompt's context, framed as candidates to confirm before editing. For anything else (chat, slash commands, `commit and push`, `run the tests`, general questions) it adds nothing.

Why the top flow in full, when `find` is compact: in a same-build agent A/B (v0.4.1, Directus, 20 commits × 2) the full chain cut tokens before the first edit by 41% against 26% for the compact form when the pointers were right, and tool calls by 26% against 17%, because the agent searched less around the edit point. Compact is better for `find` itself, where an agent asks for pointers on purpose.

Why a hook and not just the MCP tools: in the [agent A/B](evaluation.md#with-a-real-agent), pointers returned by the `find` tool were treated as a hint and the agent explored as much as without them; the same pointers arriving with the prompt changed its plan.

Enable it per project in `.claude/settings.json` (or `~/.claude/settings.json` for every project):

```json
{
  "hooks": {
    "UserPromptSubmit": [
      { "hooks": [{ "type": "command", "command": "flowmap hook", "timeout": 15 }] }
    ]
  }
}
```

It only runs in folders with a `package.json`/`tsconfig.json`/`jsconfig.json`, never blocks or fails a prompt, and takes ~50 ms with a saved index. `FLOWMAP_HOOK=off` disables it; `FLOWMAP_HOOK_DEBUG=1` logs each decision to stderr.

On Directus (1,300 files): it fired on 92% of 120 real commit messages, and in ~70–75% of those the injected edit points included a file the commit actually changed. It stayed silent on 30/30 workflow and chat prompts it was tuned on, and on 21/25 unseen ones; the misses were repo-maintenance requests like "delete node_modules".

The wording is deliberately hedged ("about 1 in 4 times the best match is plausible but wrong; confirm before editing"). With plainer wording, a wrong-but-plausible pointer sometimes got edited without checking. Confidence signals (`flowmap find --json` → `signals`) separate right from wrong matches only moderately (AUC ≈ 0.7), so the hook doesn't try to silence itself on them.
