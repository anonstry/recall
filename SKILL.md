---
name: recall
description: >-
  Full-text search across the conversation history of every coding agent on this
  machine — Claude Code, Cursor, OpenCode, Codex and Gemini CLI — in one query,
  labelling which agent each hit came from. Use when searching past conversations,
  finding a previous discussion, or looking up what was decided or done before, in
  any of those tools. Also opens one specific session by its id — use whenever a
  session id or a uuid is pasted, including one a custom statusline printed.
  When the task is an investigation — chasing the cause of a problem, or taking
  inventory of what exists — it also directs the agent to cross the conversations
  with the repo's git history (`git log -S`, `-L`, `blame`), the remotes (`gh repo
  list`) and the disk itself, so dates, dead repos and uncommitted code come with
  the answer.
---

# recall — search every agent's history at once

Searches all five agents in parallel, merges the hits into one timeline (newest
first) and tags each result with the agent it came from.

## Usage

Every command below assumes the skill was cloned to
`~/.claude/skills/recall`; adjust the path if it lives elsewhere.

```bash
python ~/.claude/skills/recall/scripts/recall.py "search term"
```

Restrict to some agents (default: all of them):

```bash
python ~/.claude/skills/recall/scripts/recall.py "query" --from claude,codex
```

Filter by project, show more sessions, or just see what history exists:

```bash
python ~/.claude/skills/recall/scripts/recall.py "query" --project myproject
python ~/.claude/skills/recall/scripts/recall.py "query" --limit 50
python ~/.claude/skills/recall/scripts/recall.py --sources
```

The query is a case-insensitive **regex** in every source, alternation included:
`erro 403|timeout` returns the union of both, not one of them.

A search takes about a second. The first one after `--rebuild` takes ~30s while
the cache is built.

## Opening one session by its id

When you are handed a session id — pasted by hand, or printed by a statusline
that surfaces it (Claude Code does not show one by default; the README has a
two-line snippet that adds it) — do **not** pass it as the query. Use
`--session`:

```bash
python ~/.claude/skills/recall/scripts/recall.py --session 1b4e28ba-2fa1-11d2-883f-0016d3cca427
```

It prints the project, the transcript's path and the `claude --resume` command.
Read that path to see the conversation, or add `--dump` to print every turn to
stdout instead.

Searching for the id would silently do the wrong thing. The query matches the
*text* of messages, and a session's id is never written inside its own
transcript — so `recall.py "<id>"` finds whichever *other* session happened to
print that id (a `ls` of the projects directory does it), and never the session
the id names. The id lives in the filename, so `--session` walks
`~/.claude/projects/**/<id>.jsonl` (and Codex's `rollout-*.jsonl`) instead of
querying the cache.

Only sources that keep one addressable file per session answer `--session`;
today those are `claude` and `codex`. The others are skipped.

## Also search the git history — the conversation is only half the record

A transcript says what was *discussed*; the repo says what was *shipped*, when,
and by whom. Whenever the question is "why is this code like this", "when did
this start", "what did we already change here" or "is this the same bug as
before", searching the conversations alone leaves you answering from the current
state of one file — which is exactly how you end up proposing a fix that was
already tried, or diagnosing a regression without noticing the commit that
introduced it.

The trigger is an **investigation**: you are chasing the cause of a problem and
the fix for it — something is slow, broke, regressed, "why is it like this". When
that is the task *and* there is a repository (`git rev-parse --git-dir` answers),
the history is part of the investigation, alongside `recall`. A question the
current file already answers ("what does this function do", "where is X defined")
needs no history, and digging through it anyway is noise.

When it does apply:

```bash
git log -S'getEntryFilename' --oneline --date=short --pretty='%h %ad %s'  # commits that added/removed the string
git log -L :getEntryFilename:registry.js                                  # the function's whole life, revision by revision
git log --grep='clipboard' --oneline                                      # commits whose message mentions it
git log --follow -p -- lib/registry.js                                    # the file's diffs, across renames
git blame -L 200,230 lib/registry.js                                      # who last touched these lines, and in which commit
git show <sha>                                                            # read that commit in full
```

`-S` is the one that matters most: it finds the commit where a symbol first
appeared or vanished, which dates the behaviour instead of guessing at it. Read
the commit body too — the reasoning that never reached the code often lives
there.

Two habits worth keeping. Say the dates out loud when you report back ("this
loop landed on 12/03, the cache was added on 18/06 and never covered this
path"), because a timeline is what turns three findings into one explanation.
And check whether the thing you are about to propose already exists somewhere in
that history under another name — half of "let's add a cache" turns out to be
"the cache exists, this call site bypasses it".

The uncommitted state counts as history too: `git status` and `git diff` before
concluding that the code on disk is the code that shipped.

## Investigating: `recall` is one of four indexes, and each one alone lies

A real investigation — "which repos does this product have", "where did this code
come from", "what did we already try" — is answered by crossing four stores. Skip
one and you will state something false with confidence:

| Index | Command | What only it knows |
|---|---|---|
| conversations | `recall.py "…"` | what was *decided*, and why — reasoning that reached no file |
| remote | the forge's CLI or API — e.g. `gh repo list <owner> --json name,visibility,updatedAt` | the authoritative set of repos, including private ones you have no clone of, and their last activity |
| local history | `git log`, `git blame`, `git log -S` | when each change landed, in which commit, by whom |
| the disk | `find … -iname` | what is in no index at all — worktrees, copies, orphan code |

Only the first row is `recall`'s job. The script indexes conversations and
nothing else, on purpose: git, the forge and the filesystem already have fast,
well-known CLIs that you run directly, and wrapping them would add a cache to
keep in sync for no gain. So this section is guidance, not a feature — the
commands below are yours to run, not flags to pass.

Four rules follow from that:

**A dead remote does not mean dead code.** A 404 from the forge dates an account
rename, a transfer or a deletion — it does not prove the project is gone. Clones,
worktrees and stale checkouts keep the full history locally long after the remote
stops answering. Check the disk before declaring anything lost.

**The disk holds what neither git nor the forge does.** Code that was never
committed exists only as bytes in a folder: invisible to `recall`, invisible to
the forge, invisible to `git log`. An inventory that never listed directories is
incomplete by construction, and the gap is usually large — abandoned prototypes
and old generations are exactly the things nobody bothered to `git init`.

**Names lie, so match fragments and ignore case.** Directories are named in
whatever language and spelling the person was thinking in, and rarely in the one
you guessed. Search on a stem rather than a whole word and case-insensitively:
`-iname "*<stem>*"` finds what an exact `-name` never will. The same applies to
the query you hand `recall`.

**Ask which *generation* you are looking at.** Long-lived products accumulate
layers — a rewrite, a split, a monorepo that was later carved up — and every
layer is still on disk, all of them plausibly current. Sorting by last commit
separates them at a glance: what moved this week is live, what stopped on one
shared date is a retired generation. Put the date beside every name you report,
or the list invites reading a dead thing as live.

### Querying well

Search by the **shape** of the fact, not by its subject. A topic word matches
every session that ever touched the project — thousands of hits, unreadable, and
no more informative than the project name itself. Anchor the regex on the
structure the answer must have — a URL, a filesystem path, a port, an sha, an
error code — and the hits become the answer instead of a haystack:

```bash
recall.py "topic"                                       # thousands of hits, all of them the project
recall.py "github\.com[:/][\w-]+/[\w.-]*topic[\w.-]*"   # only repository names
recall.py "topic.{0,80}(porta|port) ?\d{4}"             # only the ones that name a port
```

Send long output to a file in the scratchpad and Read it, rather than piping it
through `head`. The merged timeline is newest-first, so `head` throws away
exactly the old material an investigation into origins is after.

## Sources

| `--from` | Where it reads | Coverage |
|---|---|---|
| `claude` | `~/.claude/projects/**/*.jsonl` | full |
| `cursor` | `~/.config/Cursor/User/globalStorage/state.vscdb` | full (no resume command exists; the chat id is printed) |
| `opencode` | `~/.local/share/opencode/opencode.db` | full |
| `codex` | `~/.codex/sessions/**/rollout-*.jsonl` | full |
| `gemini` | `~/.gemini/tmp/<sha256 of project>/` | **partial** — see below |

A source with no history is skipped silently. A source that fails (locked DB,
changed schema) prints one warning to stderr; the others still answer.

### Why Gemini is partial

Gemini CLI's `logs.json` records only the prompts *you* typed — the model's
replies are never written to disk. Those sessions are printed with a note. The
full conversation exists only in `checkpoint-<tag>.json`, written when you run
`/chat save <tag>` inside Gemini; those are complete and carry no note.

Gemini names its per-project directory `sha256(<absolute project path>)`, which
cannot be inverted. `recall` rebuilds the mapping by hashing the cwds that
Claude, Codex and OpenCode already recorded. An unrecognised hash degrades to
`unknown (a4f2ec…)` rather than failing.

### Why Grok is absent

Grok keeps conversation history server-side, tied to your X account; there is no
local store to search. The third-party `grok-cli` projects each invent their own
storage, and none of them was installed on the machine this was built against.
Re-check before adding it.

## The cache

Every number in this section was measured on one developer machine in July 2026,
against a heavily-used history. Yours will differ in size; the shape of the
problem will not.

There, Cursor's store was 14 GB — its message rows alone 3.7 GB of JSON wrapping
just 60 MB of conversation text — and Claude's was 701 MB of JSONL wrapping
115 MB. Reading all of it on every query cost ~31s, and no micro-optimisation
touches that: a bare `SUM(length(value))` over Cursor's rows already took 23s, so
the cost is reading bytes, not matching them.

So `recall` mirrors the extracted text into `~/.cache/recall/<source>.db` (~320 MB)
and re-syncs the difference on every run — Cursor by diffing message keys against
the primary-key index, which never touches the values; Claude by skipping any
session file whose mtime and size are unchanged. A query then scans megabytes.

### When does the sync run?

Inside every search, as its first step. There is no daemon, no cron, no "every N
minutes" — `search()` calls `_sync()` and only then queries:

```python
def search(pattern, project):
    cache = open_cache(NAME)
    _sync(cache)          # bring the cache up to date with what is new
    ...                   # then query the cache, which is now current
```

So a result is never stale. Resume a month-old session, say something, search for
it, and it is there. The sync's cost *is* the search's cost — those 0.8–3.7s of
Cursor are not extra work happening somewhere else.

### The sync only fetches what is new

It never re-reads everything. That is the whole point.

**Claude** compares each session file's mtime and size against the cache. On that
same machine, 215 of its 216 files were untouched and never opened; only the live
session had grown, so only it was re-read. Typical cost: 0.00s.

**Cursor** asks the store for the *list of message keys* — not their contents —
and diffs it against the keys it already holds. Twelve new keys means twelve
values fetched; the other 409,000 there were never touched. Keys that vanished
(Cursor pruned a chat) are dropped from the cache too.

Listing keys is cheap because it hits the primary-key index — like reading a
book's table of contents instead of leafing through every page. Reading those
409,000 message *bodies* was the expensive part; finding out *which* changed
costs almost nothing.

### The prefilter, and why alternation nearly broke it

A query never regex-scans the whole cache. `like_prefilters` extracts the literal
text each alternative *must* contain and pushes it into SQLite as a `LIKE`, so
`statusline` reads 55 rows instead of 37,996 — 0.12s against 0.20s.

The rule is that the literal must be **required**. One branch of `a|b` is not:
filtering by `statusline` alone silently dropped the 700 rows that matched only
`jq`. So every branch contributes its own literal and they are ORed together,
which is required as a set. A branch with no guaranteed literal (`deploy|\d+`)
disables the filter for the whole query, since no row may be rejected on its
behalf. `(foo|bar)deploy` is unaffected: the group is masked out and `deploy`
is genuinely required.

Adapters get this from `like_clause(column, query)`, which returns the
`AND (col LIKE ? OR col LIKE ?)` fragment and its params, or `("", [])` to mean
scan everything.

### The one assumption

Claude's skip rests on this: a session file whose mtime **and** size are unchanged
has not changed. Appending a message moves both, so it holds — but a tool that
rewrote a file while preserving both would go unseen. `--rebuild` is the escape
hatch. `test_an_untouched_file_is_not_re_read` pins this behaviour down on purpose.

```bash
python ~/.claude/skills/recall/scripts/recall.py --rebuild   # drop and rebuild
```

Bump `SCHEMA_VERSION` in `scripts/adapters/cache.py` when a cached table changes;
the cache rebuilds itself rather than serving rows in the old layout.

Codex, OpenCode and Gemini are read directly — they answer in under half a second
and a cache would only add moving parts.

## Adding another agent

Write `scripts/adapters/<name>.py` exposing `NAME`, `search(pattern, project)`
returning `list[Session]`, and `count()`. Add it to `REGISTRY` in
`scripts/adapters/__init__.py`. Nothing else changes. Build the SQL filter with
`like_clause` rather than a hand-rolled `LIKE`, or alternation will lose rows.

If its sessions are addressable by id, also expose `by_id(session_id)` returning
a `Session` with `path` set, and `transcript(session)` yielding `(role, text)`.
`--session` picks up any adapter that has them and ignores the rest.

## Tests

```bash
cd ~/.claude/skills/recall/scripts && python3 -m unittest discover -s tests -t .
```
