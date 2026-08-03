# recall

Full-text search across the conversation history of every coding agent on one
machine — **Claude Code, Cursor, OpenCode, Codex and Gemini CLI** — in a single
query, merged into one timeline and labelled with the agent each hit came from.

It started as three separate search scripts, one per agent. Keeping them in step
was the problem: each had its own flags, its own output, and a question like
"where did we decide this?" meant running all of them and merging the answers by
hand. `recall` is those scripts collapsed into one, with a shared cache so the
merged search is faster than any single one of them used to be.

```
$ recall.py "nginx 401"

🔍 7 matches in 3 sessions · claude 2 · codex 1

═══ 2026-07-09 07:27 · claude ═══
Project: myproject
Resume:  claude --resume 1b4e28ba-2fa1-11d2-883f-0016d3cca427

  👤 ...the nginx 401 again, only on the upload route...
```

## Install

It is a [Claude Code skill](https://docs.claude.com/en/docs/claude-code/skills),
so the natural home is the skills directory:

```bash
git clone https://github.com/anonstry/recall ~/.claude/skills/recall
```

Nothing to build and no dependencies — Python 3.10+ and its standard library.
The script is also a plain CLI, so it works from any other agent, or from a
shell, if you clone it somewhere else and adjust the path.

## Use

```bash
python ~/.claude/skills/recall/scripts/recall.py "search term"
python ~/.claude/skills/recall/scripts/recall.py "erro 403|timeout" --from claude,codex
python ~/.claude/skills/recall/scripts/recall.py "query" --project myproject
python ~/.claude/skills/recall/scripts/recall.py --sources
```

The query is a case-insensitive regex in every source, alternation included.
`SKILL.md` is the full documentation — how the cache works, how to query well,
and how to add another agent.

## Opening one session by its id

```bash
python ~/.claude/skills/recall/scripts/recall.py --session <uuid>
```

Do not search for the id: a session's id is never written inside its own
transcript, so the search finds whichever *other* session happened to print it.
`--session` looks the file up by name instead. Claude Code and Codex keep one
addressable file per session and answer this; the others are skipped.

### Getting the id in front of you

Claude Code does not display its session id. It does pass it to the statusline
command as JSON, so two lines put it on screen:

```bash
session_id=$(jq -r '.session_id // empty')
[ -n "$session_id" ] && printf 'recall session: %s\n' "$session_id"
```

Point `settings.json` at whatever script holds that:

```json
{ "statusLine": { "type": "command", "command": "~/.claude/statusline.sh" } }
```

## What each source gives you

| Source | Read from | Coverage |
|---|---|---|
| `claude` | `~/.claude/projects/**/*.jsonl` | full |
| `cursor` | `~/.config/Cursor/User/globalStorage/state.vscdb` | full (no resume command exists; the chat id is printed) |
| `opencode` | `~/.local/share/opencode/opencode.db` | full |
| `codex` | `~/.codex/sessions/**/rollout-*.jsonl` | full |
| `gemini` | `~/.gemini/tmp/<sha256 of project>/` | partial — Gemini logs your prompts but not the model's replies, unless you ran `/chat save` |

A source with no history is skipped silently. A source that fails — locked DB,
changed schema — prints one warning and the others still answer.

Everything is read locally and read-only. Nothing is uploaded anywhere, and the
cache in `~/.cache/recall/` never leaves the machine.

## Tests

```bash
cd scripts && python3 -m unittest discover -s tests -t .
```

## Licence

MIT.
