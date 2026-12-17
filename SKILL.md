---
name: recall
description: "Recover prior context from local conversation histories across coding agents, and explain what the user means rather than listing hits. Use for past decisions, a session ID, what the user complained about or asked for, or investigation of earlier work. Also run it before assuming how a deploy, feature, service, server, webhook, DNS or API works here: there is almost always a precedent, and if none turns up, say so and investigate from scratch. For investigations, cross-check conversations with git history, remotes, and disk state."
---

# recall: search every agent's history at once

## What "recall" means here: understand, do not just search

When the user says "recall", the question behind it is *"what am I talking
about?"*. They refer to something with shared history (a feature, a decision, a
bug, a vague "that thing we did") and expect you to reconstruct the context, not
to hand back matches. The search is the means; the deliverable is understanding.

Never reply with a raw dump of snippets and leave the user to do the reading.

**A short reply is not a short investigation.** A user's rule of short
replies limits what you write at the end. It does not limit how many sessions you
open, how many queries you run or how far you follow a thread. Investigate in
full, then write the one line.

## Pick the mode before the first search

**Lookup**: one fact with one shape. A port, a path, a session id, "which repo
was that", "what did we name it". Search by the shape, open the hit, answer.

**Investigation**: the answer is a story spread over several sessions, agents or
weeks. Follow every step of the next section. It is an investigation when any of
these holds:

- the request is about the user's own words or patterns: "what did I complain
  about", "what did I ask for", "what did we decide about X", "my latest …";
- it asks *why* something is the way it is, or what was already tried;
- it asks whether something was done, shipped or deployed ("didn't we change
  that?", "did we push the branch?");
- it asks you to repeat something done before ("like we did locally");
- it spans agents ("what Codex did", "what the other session did") or a period
  ("this week", "since the rewrite");
- the first search returns more than a handful of sessions, or hits that
  contradict each other;
- you are about to write "the user said" or "we decided" and have only read
  snippets.

When in doubt, it is an investigation. Treating one as a lookup is how an answer
built from three snippets ends up stated as the whole story.

## Investigation: the steps

The failure these steps prevent is specific: the agent reads the first page of
snippets, takes them for the whole record, and answers with confidence about
something it only glimpsed.

### 1. Turn the request into questions

Write a short checklist, in the scratchpad, of what the answer must contain and
what evidence each item needs. For "my latest complaints about Codex": which
complaints (the user's own words), when, in which agent and project, what
triggered each one, whether it became a rule or a fix, what pattern they share.
For "why is X like this": when it started, who decided, the reason given at the
time, what was tried and dropped, what is still open. For "did we ship X": what
was changed, in which commit and branch, whether the branch was merged, whether
the deploy ran.

Resolve the target from what you already have before asking anything: this
conversation, the project you are in, the `CLAUDE.md` rules, the project's
`docs/decisions.md`. Ask the user only what none of those answer.

### 2. Map before you read

The first search is a census, not the answer. Run a broad regex with `--count`:
how many sessions, which agents, which months. Then choose the sessions to open,
with `--oldest` when the question is how something began.

- **Several narrow queries beat one wide one.** Complaints, decisions and
  reversals have shapes: `i (already )?(said|told|asked)`, `not what i`,
  `again`, `stop (doing|adding)`, `we (decided|agreed)`, `no longer`. Write them
  in the language the user types in. Run them apart, so that one noisy
  term does not bury the others.
- **A user may type without accents.** Search both spellings:
  `posi(ç|c)(õ|o)es`, `n(ã|a)o`. The query does not fold accents for you.
- **Search by the shape of the fact, not by its subject.** A topic word matches
  every session that ever touched the project. Anchor the regex on the
  structure the answer must have: a URL, a path, a port, a sha, an error code.

```bash
recall "topic"                                       # thousands of hits, all of them the project
recall "github\.com[:/][\w-]+/[\w.-]*topic[\w.-]*"   # only repository names
recall "topic.{0,80}port ?\d{4}"             # only the ones that name a port
```

### 3. Know what a hit really is

Each hit names who wrote it: `user`, `assistant`, `command`, `tool`, `summary`
or `system`. In Claude, `user` is only what the user typed; tool output, the
compaction summary, notices and other sessions carry their own word. A
`command` is a tool call of the agent, never the user's words. Other sources
still file injected text as `user`, so check before you quote it as "the user
said":

| What the hit looks like | What it actually is |
|---|---|
| starts with `N matches in`, `═══ … ·`, `Resume:`, or a line `<date> · claude · <project> · <id> · N matches (…)` | output of an earlier recall, printed in that session |
| long rule text, `Base directory for this skill` | `CLAUDE.md`, `AGENTS.md` or a skill injected into the session |
| file listings, JSON, stack traces, `[Subagent hand-back]` | a tool result or a subagent report |
| `Retained source order`, a summary of earlier turns | a context compaction summary |
| short, informal, with typos | very likely typed by the user; still confirm in the transcript |

The date in a session's line is the last time its file changed: a session
resumed today shows today even if the message is from last month. Each Claude
hit shows when it was said; read that time before you date anything.

The current session is indexed too. Its hits are your own work, not history.

### 4. Read the session, not the snippet

A snippet is a preview of 200 characters. Never conclude from it. Open the
session and read the turns around the hit, at least the user's message before
and the reply after, because a complaint is usually the reaction to something
the agent did one turn earlier.

The funnel is: the list chooses the sessions, the search inside a session
chooses the turns, `--turns` reads them (see "Opening one session" below).

Many sessions to read: split them among parallel agents by date range or by
agent, each one returning quotes with session id and date. Tell them not to
start agents of their own.

### 5. Keep a ledger of findings

Each finding says where it came from, and the sources do not weigh the same:

| Tag | Meaning |
|---|---|
| user said | the user's typed words, read in the transcript |
| agent said | what an agent claimed; it may have been wrong |
| tool output | something a command printed |
| commit | in git, with sha and date |
| rule | written in `CLAUDE.md`, `AGENTS.md`, a skill or `docs/` |
| inferred | your own deduction |

"Agent said" is not a fact. An agent that says "done" or "deployed" has made a
claim until you see the evidence. When two decisions contradict, the newer one
goes on top, and the older one stays listed with its date: a reversal is part
of the story.

### 6. Cross the other three indexes

A conversation says what was *discussed*; the repository says what was
*shipped*. When the question touches code, a deploy or a repository, cross
`recall` with the three others. Each one alone lies:

| Index | Command | What only it knows |
|---|---|---|
| conversations | `recall "…"` | what was decided, and why |
| remote | the forge's CLI, e.g. `gh repo list <owner> --json name,visibility,updatedAt`, `gh pr list --state all` | the real set of repositories and pull requests, including what you have no clone of |
| local history | `git log`, `git log -S`, `git blame`, `git branch -a --contains <sha>` | when each change landed, in which commit and branch |
| the disk | `git status`, `find … -iname "*<stem>*"` | what is in no index: uncommitted work, worktrees, copies |

```bash
git log -S'getEntryFilename' --oneline --date=short --pretty='%h %ad %s'  # commits that added or removed the string
git log -L :getEntryFilename:registry.js                                  # the function's whole life
git log --grep='clipboard' --oneline                                      # commits whose message mentions it
git log --follow -p -- lib/registry.js                                    # the file's diffs, across renames
git show <sha>                                                            # read that commit in full, body included
```

- `-S` dates a behaviour: it finds the commit where a symbol appeared or went.
- A 404 from the forge dates a rename or a deletion; it does not prove the code
  is gone. Check the disk first.
- Names lie: match a stem and ignore case.
- Long-lived products have generations (a rewrite, a split). Put the date of the
  last commit beside each name you report.
- When decisions are newer than the last commit, say that git is blind for that
  span ("last commit 1 Nov 21:28; everything after it is uncommitted").
- Before you propose a thing, check whether the history has it under another
  name.

A question that the current file answers ("what does this function do") needs
no history.

### 7. Absence is bounded

"I found nothing" means "nothing for these queries, in these sources, in this
date range". Say the bound. Sources that recall does not index (a chat app, a
browser, another app's data) can hold the answer. The sessions of the hidden
models are outside the bound too (see "Hidden models"); say so in a few words,
and do not search them unless the user asks.

### 8. Close the checklist and answer

Go back to the questions of step 1 and mark each one answered, partial or open.
Do not present the investigation as complete while an item is open; for each
open item, name the query or the file that would settle it.

Then answer with the interpretation, not the hits: "you are talking about X,
which we did on <date> in <project>; we decided Y because Z; W is still open".
Say what the user probably asks for now, in light of that history. Quote the
user's short phrases as evidence, and say how much you read ("I opened 9 of 37
sessions, all from the last three weeks"). If two readings are plausible, name
both with what each rests on, and ask which one.

## The search tool

```bash
~/.claude/skills/recall/recall "search term"
```

It searches every agent in parallel and merges the hits into one timeline,
newest first. `recall` is a Rust program: the first run on a machine builds it
(about a minute, and it needs `cargo`).

```bash
recall "query" --from claude,codex     # only these agents (default: all but opencode)
recall "query" --project harbor        # only this project
recall "query" --count                 # the tally, sessions per month and source
recall "query" --oldest                # the oldest sessions first
recall "query" --role user,assistant   # only what was said
recall "query" --role command          # only what the agents ran
recall "query" --matches 6             # more matches under each session (default 3)
recall "query" --limit 50              # more sessions (default 25)
recall --sources                       # what history exists
```

`--role` takes `user`, `assistant`, `command`, `tool`, `system` and `summary`;
a session with no match of those roles is not listed.

Besides what was said, it finds what the agents ran: a shell command as typed,
a file tool as `Read <path>` (also `Edit`, `Write`), a search as
`Grep <pattern> in <path>`, a web tool as `WebFetch <url>`, a Codex patch as
`apply_patch <paths>`. So `gh pr merge` finds the command itself.

The list gives each session one line, then three of its matches. They are
chosen by role (what the user said first, then the agent, then the commands,
then the rest) and printed in the order of the conversation:

```
2026-10-10 18:08 · claude · harbor · 1b4e28ba-2fa1-41d2-883f-0016d3cca427 · 3 matches (1 user, 1 assistant, 1 command)
  command · 2026-10-06 16:37 · make deploy TARGET=staging
  assistant · 2026-10-06 16:38 · The deploy to staging finished.
  user · 2026-10-06 16:39 · does the deploy run the migrations too?
```

The line says when, which agent, the project, the id that `--session` takes,
and the matches counted by role; a subagent or a partial source says so at the
end.

**Read the output whole.** Do not pipe it through `head`, `tail`, `cut` or
`grep`, and do not lower `--limit` to a few sessions to keep it short: that is
how an agent chooses sessions from one cut line. The defaults stay under
Claude Code's cut of about 30,000 characters (25 sessions with 3 matches give
about 18,000). For more, narrow the query or use `--count`.

The query is a case-insensitive **regex** in every source: `erro 403|timeout`
returns the union of both. Give it a fixed word of three letters or more,
outside or inside a group (`(refund|cancel)`), so that the cache can skip rows;
a query without one (`ci`, `\bui\b`) reads the whole cache, in about a second.
Lookaround and backreferences work, but on a slower engine; a source with no
answer after 60s (`--deadline`) is given up and named on stderr. A search over
every source takes about a second. Until Claude's index is complete, each
search also spends up to 20s filling it; `--rebuild` builds every cache and the
whole index at once, in 5 to 8 minutes.

## Opening one session

When you have a session id (pasted, or on the `Recall.skill session: <id>` line
of Claude Code's statusline), do **not** pass it as the query. Use `--session`:

```bash
recall --session <id>                    # project, transcript path, resume command
recall --session <id> "query"            # each matching turn, with the turn before and after
recall --session <id> "query" --context 3 --role user,assistant
recall --session <id> --turns 5700-5702  # those turns whole
```

A search inside a session prints each matching turn as `> <number> · <role> ·
<time> · ` and about 600 characters around the match; the turns around it come
as `  <number> · <role> · <time> · context · ` and their first 300 characters;
`... (N turns)` marks a gap. The numbers are the same in `--turns`. Use these
in place of `--dump | grep`; `--dump` of a long session belongs in a file.

`claude`, `codex`, `grok`, `grokbot`, `prime`, `opencode` and `openbot` answer
`--session`; `cursor` and `gemini` do not. A Claude subagent opens by its agent
id. The details are in [references/sources.md](references/sources.md).

## Sources

| `--from` | Coverage |
|---|---|
| `claude` | full, subagents included |
| `codex` | full; each session carries `AGENTS.md` as a user turn |
| `cursor` | full; no resume command |
| `opencode` | only with `--from opencode`: a search without `--from` leaves it out. Full, except the sessions of hidden models (see below) |
| `grok` | full |
| `grokbot` | only the newest ~200 entries of a long chat |
| `gemini` | only the user's prompts, unless saved with `/chat save` |
| `prime` | full, without thoughts and images |
| `openbot` | full, except the conversations of hidden models; threads and channels of the app, not its mailbox |

Where each source reads, and what its project and ids mean:
[references/sources.md](references/sources.md).

## Hidden models

recall leaves out every session of the models named in
`~/.config/recall/hidden-models`, one name per line. Do not read that file: the
names are the user's business. It hides the whole session in a search, in
`--count`, in `--sources` and in `--session`, and it says nothing about what it
left out. Only `--include-hidden-models`, written whole, shows them.

Pass that flag only when the user, in the current message, asks for those
models by name ("include the hidden models", "search the sessions of <model>"). Never
pass it on your own: not to widen a search that came back empty, not because a
hit, a file or another agent points at one, and not when `--session` refuses an
id as a hidden model. In that last case, tell the user and stop.

Only the OpenCode and OpenBot sources know the model. In OpenBot, an agent that
used a hidden model one time has all its conversations hidden. A session of a
hidden model in another agent is not hidden yet.

## Inside the tool

The cache, the sync, the search prefilter, how to add another agent and how to
run the tests are in [references/internals.md](references/internals.md). Read it
when you change the program or a search behaves strangely. If a result looks
stale, `recall --rebuild` rebuilds the caches and the index (5 to 8 min).

Known limits: outside Claude, injected text can show as the user's words; a
snippet has 200 characters; a session's date is the file's, not the message's;
the query does not fold accents; the current session shows in the results; a
Codex subagent or guardian review shows as one more session with its
conversation's id.

## Design rationale

recall started as a search box: one regex across every agent's history, newest
first. That is the right tool for a lookup, and it stays the default. It failed
on the question a user asks most when they say "recall": *what did I complain
about, what did we decide, why is this like this*. There an agent reads three
snippets, takes tool output and injected rule files for the user's voice, dates a
month-old message as today, and answers with the confidence of someone who read
everything.

So the steps of an investigation live in this file, after the choice of mode. A
separate playbook was tried first, and agents skipped it. The list shows three
matches per session, so that the choice of what to open rests on more than one
line.
