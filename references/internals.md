# How the tool works inside

Read this when you change the program, add an agent, or a search behaves
strangely. Nothing here is needed to use recall.

recall is a Rust program. It replaced a Python version that
read and wrote the same cache files; the Rust one was checked against it row by
row and page by page before the Python code went.

## The cache

The sizes here are from one heavily used machine. Cursor's store is 14 GB; its
message rows alone are 3.7 GB of JSON wrapping just 60 MB of conversation text.
Claude's is 701 MB of JSONL wrapping 115 MB. Reading
all of it on every query cost ~31s, and no micro-optimisation touches that: a
bare `SUM(length(value))` over Cursor's rows already takes 23s, so the cost is
reading bytes, not matching them.

So `recall` mirrors the extracted text into `~/.cache/recall/<source>.db` (about
3 GB there, most of it Claude's trigram index)
and re-syncs the difference on every run — Cursor by diffing message keys against
the primary-key index, which never touches the values; Claude by skipping any
session file whose mtime and size are unchanged. A query then scans megabytes.

### When does the sync run?

Inside every search, as its first step. There is no daemon, no cron, no "every N
minutes" — each source's `search` syncs and only then queries:

```rust
fn search(&self, pattern: &Pattern, project: Option<&str>) -> Result<Vec<Session>, SourceError> {
    let connection = cache::open(&self.cache_directory, NAME)?;
    self.sync(&connection)?;   // bring the cache up to date with what is new
    ...                        // then query the cache, which is now current
}
```

So a result is never stale. Resume a month-old session, say something, search for
it, and it is there. The sync's cost *is* the search's cost — those 0.8–3.7s of
Cursor are not extra work happening somewhere else.

### The sync only fetches what is new

It never re-reads everything. That is the whole point.

**Claude** reads each project's `*.jsonl` and its `<session id>/subagents/agent-*.jsonl`
(a subagent's conversation; its `.meta.json` is read only to build a hit's
`Subagent:` line, never cached; its user turns are stored as `assistant`, since
the parent agent wrote them). It compares each session file's mtime and size against the cache. 215 of
216 files are untouched and never opened. A file that grew is read only from the
byte where the last sync stopped (`file.size` holds the bytes read, not the
file's size), and its new turns continue the numbering. A file that shrank, or
kept its size under a new mtime, is read again from the start. A last line
still being written waits for the next sync. Typical cost: 0.00s.

**Commands.** Claude's and Codex's tool calls are turns of their own, role
`command`. In Claude, a `tool_use` block gives
the command for Bash, `<Tool> <path>` for Read, Edit, MultiEdit, Write and
NotebookEdit, `<Tool> <pattern> in <path>` for Grep and Glob, and the URL or
query for WebFetch and WebSearch; other tools give nothing. The commands follow
the text of the same entry and come before their result. In Codex, an
`exec_command` call gives its `cmd`; a code-mode `exec` call gives its literal
`exec_command` commands, or its code when it does more, each patch cut down to
the paths it touches; an `apply_patch` gives `apply_patch <paths>`. What a tool
writes into a file never enters the cache.

**Cursor** asks the store for the *list of message keys* — not their contents —
and diffs it against the keys it already holds. Both lists come sorted from
their key index and are walked in step, so neither is held in memory. Twelve new keys means twelve
values fetched; the other 409,000 are never touched. Keys that vanished (Cursor
pruned a chat) are dropped from the cache too.

Even that listing costs about 0.4s, so it runs only when the store changed: the
cache keeps the modification time and size of `state.vscdb` and its `-wal`
(table `stamp`), read before the sync. Matching stamps skip the
sync. A file changed under 2 seconds ago is not stamped, since the file
system's clock may not have moved since, and the next search syncs again.

A first sync, from an empty cache, reads the whole store in one pass (26 s
against 50 s for 409,699 lookups) and may outlast the deadline of a search on a
loaded machine, as after a change of cache version. It commits every 20,000
bubbles, and a sync that finds rows already kept fetches only the missing ones,
one by one: a pass would read the whole store again before reaching them. So a
search that was cut goes on in the next one. `--rebuild` builds Cursor's and
Codex's caches too, outside any deadline.

Listing keys is cheap because it hits the primary-key index — like reading a
book's table of contents instead of leafing through every page. Reading 409,000
message *bodies* was the expensive part; finding out *which* changed costs almost
nothing.

### The prefilter, and why alternation nearly broke it

A query never regex-scans the whole cache. `like_prefilters` (`src/prefilter.rs`) extracts the literal
text each alternative *must* contain and pushes it into SQLite as a `LIKE`, so
`statusline` reads 55 rows instead of 37,996 — 0.12s against 0.20s.

The rule is that the literal must be **required**. One branch of `a|b` is not:
filtering by `statusline` alone silently dropped the 700 rows that matched only
`jq`. So every branch contributes its own literal and they are ORed together,
which is required as a set. A branch with no guaranteed literal (`deploy|\d+`)
disables the filter for the whole query, since no row may be rejected on its
behalf. `(foo|bar)deploy` is unaffected: the group is masked out and `deploy`
is genuinely required.

Sources get this from `like_clause(column, query)`, which returns the
`AND (col LIKE ? OR col LIKE ?)` fragment and its params, or an empty fragment
to mean scan everything.

### Claude's trigram index

A LIKE still reads all 0.7 GB of Claude's text, so that cache also keeps an
FTS5 trigram index over `msg.text` (`TextIndex` in `src/cache.rs`).
The same literals go to it as a MATCH, and the regex still decides each row. It
is used only when every literal has three characters or more, the index folds
their letters as the regex does, and the index is complete; otherwise the LIKE
runs as before. A row is in the index exactly when its rowid is at or below a
mark (`text_index_mark`); triggers keep that true on insert and delete, and each
search fills the rows above the mark for up to 20s, in chunks that commit.
`--rebuild` fills it whole. The read-only overlay of a sandbox never uses it.
To check it: `INSERT INTO msg_fts(msg_fts, rank) VALUES ('integrity-check', 1)`.

### Claude's search in slices

With 10,000 candidate rows or more, the Claude source splits them among up to 8
threads, each with its own read-only
connection: a share of the MATCH rowids, or a range of rowids under the LIKE.
No slice reads above the highest rowid the search saw, and the matches are
sorted by path and seq afterwards, so the result equals one serial search. The
read-only overlay lives in one connection's memory, so there one connection
reads the rows and the threads only run the regex. `SlicePlan` in
`src/sources/claude.rs` sets the split; `threads_max: 1` turns it off.

### Sources in parallel, and the deadline

Each source searches in a thread of its own (`src/fan_out.rs`). One that has
not answered after `--deadline` seconds (60) is reported on stderr as stopped,
and the program prints and exits without waiting for it: the exit ends its
thread. The regex engine is linear, so only a pattern with lookaround or a
backreference, which runs on the backtracking engine, can take that long.

### The regex

The query keeps the meaning Python's `re` gave it, case-insensitive: the
`regex` crate runs it, with Unicode `\b`, `\w`, `\d` and `\s`, and a pattern with
lookaround or a backreference goes to `fancy-regex` (`src/pattern.rs`). Python's
`$` also matches before a final newline, so it becomes `\n?\z`; `\Z` becomes
`\z`. Known difference: Python folded the Turkish dotted and dotless i to `i`,
and these crates do not.

A pattern with an assertion (`\b`, `\B`, a lookaround) is asked in two steps.
The same pattern with each assertion replaced by an empty group runs first, on
the fast engine: an assertion only refuses matches, so a text this one does not
match cannot match the real one. The real pattern then starts at the first
place the relaxed one matched. A Unicode `\b` inside a long alternation takes
`regex` off its fast engine: a real query of 13 alternatives went from 18 s to
1.1 s.

The LIKE filter is dropped past four patterns: SQLite reads the text once for
each LIKE, and reading every row for the regex is then faster (Codex, 61 MB: 12
LIKEs 0.84 s, every row 0.07 s). A LIKE also stops at a NUL character in the
text, so the LIKE path does not see what follows one: a
few rows hold one, all binary output of tools.

### The one assumption

Claude's skip rests on this: a session file whose mtime **and** size are unchanged
has not changed, and one that grew only gained lines at the end. Claude Code
appends, so it holds — but a tool that rewrote a file while preserving both, or
rewrote it larger, would go unseen. `--rebuild` is the escape hatch.
`an_untouched_file_is_not_re_read` in `tests/claude.rs` pins this behaviour down on purpose.

```bash
~/.claude/skills/recall/recall --rebuild   # drop and rebuild every cache, 5 to 8 min
```

Bump `SCHEMA_VERSION` in `src/cache.rs` when a cached table changes;
the cache rebuilds itself rather than serving rows in the old layout.

Codex is cached like Claude (`codex.db`, keyed by rollout file). It reads both
`rollout-*.jsonl` and the `rollout-*.jsonl.zst` files Codex compresses once a
session is finished. Rereading the plain files
on every query took ~3s, the slowest source; cached, it answers in under 0.1s. A
corrupt archive is skipped, not allowed to hide the others. OpenCode, Gemini,
Grok, Grok Bot and OpenBot are read directly: they stay under half a second, so a cache would only add
moving parts. prime-agent is read the same way (about 30 ms):
`sources/prime.rs` turns each line into turns in one function, so a search, `--turns` and `--dump`
number them alike.

## Where the code is

- `recall`, at the skill root: the launcher every command goes through. It
  builds the program with `cargo build --release` into `~/.cache/recall/target`
  when the binary is missing or older than `src/`, `Cargo.toml` or `Cargo.lock`,
  then runs it with the same arguments. Without cargo it says how to install it.
- `scripts/recall.py`: only a shim that runs the launcher, for sessions that
  still call the old path.
- `src/main.rs` and `src/cli.rs`: the command line, read as argparse read it.
- `src/report.rs`: what is printed: the list (a header line per session, its
  best matches), the search inside one session and `--turns`. Agents read it;
  a change of format breaks their reading. Inside a session, turns
  are numbered from 1 in the order of the source's `timed_transcript`, the
  order `--dump` prints them in.
- `src/cache.rs`: the cache files, the read-only overlay, the trigram index.
- `src/prefilter.rs`, `src/pattern.rs`: the SQL prefilter and the regex.
- `src/sources/`: one module per agent, `files.rs` for listing files as
  Python's glob listed them, `project_paths.rs` for Gemini's hashed folders.
- `RECALL_CACHE_DIR` moves the caches away from `~/.cache/recall`, for a test
  against real history that must not touch the caches in use.

## Adding another agent

Write `src/sources/<name>.rs` with a type that implements the `Source` trait
of `src/sources/mod.rs`: `name`, `search(pattern, project)` returning the
sessions, and `count`. Add it to `registry` in the same file. Nothing else
changes. Build the SQL filter with `like_clause` rather than a hand-rolled
`LIKE`, or alternation will lose rows.

If its sessions are addressable by id, also implement `by_id(session_id)`,
returning a `Session` with `path` set, and `transcript(session)` returning
`(role, text)` pairs. `--session` asks every source, and the default `by_id`
answers none.

## Tests

```bash
cd ~/.claude/skills/recall && CARGO_TARGET_DIR=~/.cache/recall/target cargo test
```

Unit tests sit beside the code; `tests/` runs each source on throwaway folders
and runs the program itself. Build output never goes in the skill folder.
