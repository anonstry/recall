# recall

Full-text search across the conversation history of every coding agent on one
machine, in a single query: **Claude Code, Codex, Cursor, OpenCode, Gemini CLI,
Grok, Grok Bot, prime-agent and OpenBot**. The hits come back as one timeline,
each labelled with its agent and with who said it.

It is a [Claude Code skill](https://docs.claude.com/en/docs/claude-code/skills)
and a plain command line. `SKILL.md` teaches an agent to investigate with it:
which mode to choose, what a hit really is, how to cross the history with git.

```
$ recall "deploy.{0,40}staging"

3 matches in 1 sessions · claude 1

2026-10-10 18:08 · claude · harbor · 1b4e28ba-2fa1-41d2-883f-0016d3cca427 · 3 matches (1 user, 1 assistant, 1 command)
  command · 2026-10-06 16:37 · make deploy TARGET=staging
  assistant · 2026-10-06 16:38 · The deploy to staging finished.
  user · 2026-10-06 16:39 · does the deploy to staging run the migrations too?
```

## Install

```bash
git clone https://github.com/anonstry/recall ~/.claude/skills/recall
```

recall is a Rust program. The `recall` launcher builds it on the first run, in
about a minute, and needs `cargo` ([rustup.rs](https://rustup.rs)). The build and
the caches go to `~/.cache/recall`, never into the skill folder.

Before August 2026 recall was a Python script. `scripts/recall.py` still works: it
runs the new program with the same arguments.

## Use

```bash
~/.claude/skills/recall/recall "search term"
~/.claude/skills/recall/recall "error 403|timeout" --from claude,codex
~/.claude/skills/recall/recall "query" --project harbor --role user,assistant
~/.claude/skills/recall/recall "query" --count           # sessions per month and source
~/.claude/skills/recall/recall --session <id> "query"    # search inside one session
~/.claude/skills/recall/recall --sources                 # what history exists
```

The query is a case-insensitive regex in every source. `--help` lists every
option.

## Good to know

- A search reads OpenCode only when `--from opencode` names it.
- You can hide the OpenCode and OpenBot sessions of some models: write one name
  per line in `~/.config/recall/hidden-models`. A name hides every session
  where a provider id or a model id contains it. Only `--include-hidden-models`
  shows them again.
- Gemini CLI and Grok Bot keep only a part of a conversation on disk. What each
  source covers: [references/sources.md](references/sources.md).
- Everything is read locally and read-only. recall sends nothing anywhere, and
  nothing runs in the background.

How the cache and the index work, how to add an agent, and how to run the tests:
[references/internals.md](references/internals.md).

## Similar tools

- [ai-memory](https://github.com/akitaonrails/ai-memory) and
  [claude-mem](https://github.com/thedotmack/claude-mem) write a memory while the
  session runs. recall writes nothing and reads the raw transcripts afterwards.
- [episodic-memory](https://github.com/obra/episodic-memory) searches past
  conversations by meaning; recall searches by regex.
- [search-sessions](https://github.com/sinzin91/search-sessions) and
  [cc-search](https://github.com/softagram/cc-search) search Claude Code's
  transcripts.

## Licence

MIT.
