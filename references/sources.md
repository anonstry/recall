# Sources

What each `--from` source reads, how much of a conversation it keeps, and how to
open one of its sessions. `SKILL.md` has the short table; this file has the
details.

| `--from` | Where it reads | Coverage |
|---|---|---|
| `claude` | `~/.claude/projects/*/*.jsonl` and `~/.claude/projects/*/<session id>/subagents/agent-*.jsonl` | full |
| `cursor` | `~/.config/Cursor/User/globalStorage/state.vscdb` | full (no resume command exists; the chat id is printed) |
| `opencode` | `~/.local/share/opencode/opencode.db` | full |
| `codex` | `~/.codex/sessions/**/rollout-*.jsonl` and `.jsonl.zst` | full |
| `gemini` | `~/.gemini/tmp/<sha256 of project>/` | **partial**, see below |
| `grok` | `~/.grok/sessions/<cwd>/<id>/updates.jsonl` | full (`GROK_HOME` overrides the root) |
| `grokbot` | `~/.config/Grok Bot/sand-client-persistence/*.blob` | **partial** for long chats, see below (`GROK_BOT_HOME` overrides the root) |
| `prime` | `~/.prime/agent/sessions/<id>.jsonl` | full, thoughts and images left out; tool calls show as `command` |
| `openbot` | `~/.config/OpenBot/openbot.db` | full; threads and channels, not the mailbox (`OPENBOT_HOME` overrides the root) |

A source with no history is skipped silently. A source that fails (locked DB,
changed schema) prints one warning to stderr; the others still answer.

## Which sources answer `--session`

Only sources whose sessions have an id of their own: `claude`, `codex` (the id
`codex resume` takes; a subagent's or a guardian review's own id opens that
thread), `grok`, `grokbot` (the id of a Grok Bot agent), `prime` (the file name
`prime-agent --resume` takes), `openbot` (a thread or channel id) and `opencode` (the `ses_…` id the list shows; it
has no transcript file, so read it with a query, `--turns` or `--dump`).
`cursor` and `gemini` are skipped.

The OpenCode source leaves out, inside its SQL, every session that has a message
of a hidden model (a name of `~/.config/recall/hidden-models`, in a provider id or a model id, any case)
unless the run has `--include-hidden-models`. `--session` of such
a session stops with a `HiddenModel` line. The OpenBot source does the same by agent: see "OpenBot".

Do not pass a session id as the query. The query matches the *text* of
messages, and a session's id is never written inside its own transcript, so
`recall "<id>"` finds whichever *other* session printed that id (an `ls` of the
projects directory does it), and never the session the id names. `--session`
walks `~/.claude/projects/**/<id>.jsonl` instead of querying the cache.

## Claude's subagents

Claude's subagent conversations are searched too, in the same cache and index. A
subagent has no user's line: its first turn is the parent agent's brief, shown
as `assistant`, never `user`. Its line in the list ends in `subagent
"<description>"`, and its id is the agent id, which `--session` takes bare or as
`agent-<id>`; `--session` prints the parent and the parent's `claude --resume`,
since a subagent cannot be resumed alone.

## Codex

Codex sessions carry the whole `AGENTS.md` as a user message, so any word from
the rules matches every Codex session ever recorded. Skip the injected
`AGENTS.md` and `<environment_context>` at the start of a Codex session, which
come back as user turns.

## Why Gemini is partial

Gemini CLI's `logs.json` records only the prompts *you* typed; the model's
replies are never written to disk. Those sessions end their line in `user
prompts only`. The full conversation exists only in `checkpoint-<tag>.json`,
written when you run `/chat save <tag>` inside Gemini; those are complete and
carry no note.

Gemini names its per-project directory `sha256(<absolute project path>)`, which
cannot be inverted. `recall` rebuilds the mapping by hashing the cwds that
Claude, Codex and OpenCode already recorded. An unrecognised hash degrades to
`unknown (a4f2ec…)` rather than failing.

## Grok

Grok TUI writes each conversation under `~/.grok/sessions/`, grouped by working
directory. `updates.jsonl` is the log that `/resume` restores; recall reads the
user and assistant text from it and skips thoughts, tool payloads and images.
`grok --resume <id>` brings a session back.

## Grok Bot

Grok Bot (`grok-bot-bin`, the desktop app, not the `grok` TUI above) keeps one
conversation per agent. Each result's project is the agent's name as the
sidebar shows it ("Feed watcher", "Mail sorter"), so `--project`
filters by agent; an agent no longer in the sidebar shows as `removed agent
<id>`. A message one agent sent another is shown as `assistant`, never as the
user's words. The app keeps only the newest ~200 entries of each chat on disk; a
chat cut that way ends its line in `newest messages only`, and anything older
lives only on the Grok Bot server, so a miss there is not proof it was never
said. There is no resume command; open the chat in the app by its agent's name.

## prime-agent

prime-agent keeps one file per session. Each result's project is the folder it
ran in. Its code calls (the `ipython` tool) are `command` turns, their output
`tool`, and the harness's own notes (digests, refinement notices) `system`.
`prime-agent --resume <id>` brings a session back.

## OpenBot

OpenBot is a desktop app, so a session has no resume command: open it in the
app. A session is a thread (one chat with one agent; the project is the
agent's name) or a channel (a group chat; the project is the channel's name).
Both open by their id with `--session`. The mailbox and deleted messages are
not read.

Roles: what the user types is `user`; the app's own `routine`,
`agent_welcome` and `channel_resume` prompts and every `system` message are
`system`; the agent's replies and other agents' messages are `assistant`. In a
channel, a `member` is `user`, anyone else `assistant`, and a superseded
message is skipped. Each tool step of a message that has a `command` is a
`command` turn right after that message.

The conversations of hidden models are left out before their turns are read. An agent is hidden when its settings, a provider session of one
of its threads or its usage records name a hidden model. Its threads are hidden,
and so is any thread or channel with a message that it wrote.

The same chat may also appear as the Claude or OpenCode session OpenBot ran
under `~/OpenBot/Agents/`, so one search can hit it twice.
