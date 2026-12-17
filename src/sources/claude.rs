//! Claude Code: one JSONL per session under `~/.claude/projects/<encoded-path>/`.
//!
//! Gigabytes of JSONL. We mirror the text into a local cache, keyed by file. A
//! file whose mtime and size are unchanged is never re-read, and a file that
//! grew is read only from where the last sync stopped: Claude Code appends to
//! a session, and the live one reaches hundreds of MB. A trigram index over the
//! cached text (`cache::TextIndex`) finds the candidate rows of a search.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Instant;

use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{Connection, params_from_iter};
use serde_json::Value;

use super::{Source, in_one_commit};
use super::files::{entries_named, named_like, path_text, python_mtime, stem_of};
use crate::cache::{self, FillPlan, TextIndex};
use crate::failure::{SourceError, is_busy};
use crate::pattern::Pattern;
use crate::session::{Match, Session, Turn, local_time_of_timestamp, name_of, parse_iso, snippet_for};
use crate::json::{parse_lossy, python_str, truthy};
use crate::text::strip_start;

pub const NAME: &str = "claude";

/// With no deadline, bigger chunks: fewer commits and fewer index segments to
/// merge. Not much bigger: a search in another session waits up to 30 s for the
/// write lock that a chunk holds.
const REBUILD_SECONDS_PER_CHUNK: f64 = 10.0;

/// How a search splits its candidate rows among threads. A
/// thread costs a connection, so a slice must have enough rows to be worth it.
#[derive(Debug, Clone, Copy)]
pub struct SlicePlan {
    /// 1 searches in one thread.
    pub threads_max: usize,
    pub rows_per_slice_min: usize,
}

impl Default for SlicePlan {
    fn default() -> SlicePlan {
        SlicePlan { threads_max: 8, rows_per_slice_min: 5_000 }
    }
}

impl SlicePlan {
    /// How many threads search this many rows.
    pub fn threads_for(&self, rows: usize) -> usize {
        let cores = std::thread::available_parallelism().map_or(1, |cores| cores.get());
        1.max(self.threads_max.min(cores).min(rows / self.rows_per_slice_min.max(1)))
    }
}

pub struct Claude {
    pub projects: PathBuf,
    pub cache_directory: PathBuf,
    pub index: TextIndex,
    pub fill: FillPlan,
    pub slices: SlicePlan,
}

impl Claude {
    pub fn new(projects: PathBuf, cache_directory: PathBuf) -> Claude {
        Claude { projects, cache_directory, index: TextIndex::CLAUDE, fill: FillPlan::default(), slices: SlicePlan::default() }
    }
}

// ---- What a session file says ---------------------------------------------

fn type_of(value: &Value) -> Option<&str> {
    value.get("type").and_then(Value::as_str)
}

fn text_of(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(items) => text_of_blocks(items.iter()),
        _ => String::new(),
    }
}

fn text_of_blocks<'a>(items: impl Iterator<Item = &'a Value>) -> String {
    let mut parts: Vec<String> = Vec::new();
    for item in items {
        match item {
            Value::String(text) => parts.push(text.clone()),
            Value::Object(fields) => match type_of(item) {
                Some("text") => parts.push(fields.get("text").and_then(Value::as_str).unwrap_or("").to_string()),
                // Its content is a string or a list of blocks like this one.
                // Only the text blocks count: a screenshot is an image block of
                // base64, and it was two thirds of the cache.
                Some("tool_result") => parts.push(fields.get("content").map(text_of).unwrap_or_default()),
                _ => {}
            },
            _ => {}
        }
    }
    parts.join("\n")
}

/// Tags that open a turn without an origin: the output of a command, and the
/// record of a command the user typed (a slash command or a `!` shell line).
const COMMAND_OUTPUT: [&str; 4] = ["<local-command-stdout>", "<local-command-stderr>", "<bash-stdout>", "<bash-stderr>"];
const TYPED_COMMAND: [&str; 4] = ["<command-name>", "<command-message>", "<command-args>", "<bash-input>"];

/// Who wrote a turn that Claude Code files as the user's.
///
/// Claude Code files the user's lines, its own notices and other sessions'
/// messages all as user turns, and marks the difference in `origin`: "human"
/// is the user, "peer" another session or a subagent, any other kind a
/// notice. A turn without an origin (an older one, or the scaffolding around a
/// command) is the user's unless it is flagged meta or opens like a notice.
fn author(origin: Option<&Value>, meta: bool, text: &str) -> &'static str {
    let kind = origin.filter(|origin| origin.is_object()).and_then(|origin| origin.get("kind"));
    match kind.and_then(Value::as_str) {
        Some("human") => return "user",
        Some("peer") => return "assistant",
        _ => {}
    }
    if truthy(kind) || meta {
        return "system";
    }
    let opening = strip_start(text);
    if COMMAND_OUTPUT.iter().any(|tag| opening.starts_with(tag)) {
        return "tool";
    }
    if TYPED_COMMAND.iter().any(|tag| opening.starts_with(tag)) {
        return "user";
    }
    if opening.starts_with('<') || opening.starts_with("[Request interrupted") {
        return "system";
    }
    "user"
}

/// The attachment of a line queued while a turn was running, else None.
///
/// Claude Code does not write such a line as a user message. It saves it as a
/// `queued_command` attachment and hands it to the model at the next pause.
/// The user's lines travel this way, and so do task notifications, other
/// sessions' messages and app events.
fn queued_command(entry: &Value) -> Option<&Value> {
    let attachment = entry.get("attachment").filter(|attachment| attachment.is_object())?;
    (type_of(entry) == Some("attachment") && type_of(attachment) == Some("queued_command")).then_some(attachment)
}

/// (role, text) for what one entry says; a tool result can carry a typed line beside it.
fn turns(entry: &Value) -> Vec<(&'static str, String)> {
    if !entry.is_object() {
        return Vec::new();
    }
    let empty = Value::Object(Default::default());
    let message = entry.get("message").unwrap_or(&empty);
    let content = if message.is_object() { message.get("content").unwrap_or(message) } else { message };

    match type_of(entry) {
        Some("assistant") => {
            // The commands follow the text of the same entry: Claude Code
            // writes each block on a line of its own, so this keeps their order.
            let mut said = vec![("assistant", text_of(content))];
            if let Value::Array(blocks) = content {
                let calls = blocks.iter().filter(|block| block.is_object() && type_of(block) == Some("tool_use"));
                said.extend(calls.filter_map(command_of).map(|command| ("command", command)));
            }
            said
        }
        Some("user") if truthy(entry.get("isCompactSummary")) => vec![("summary", text_of(content))],
        Some("user") => {
            let single = std::slice::from_ref(content);
            let blocks: &[Value] = match content {
                Value::Array(items) => items,
                _ => single,
            };
            let is_tool_output = |block: &Value| block.is_object() && type_of(block) == Some("tool_result");
            let mut said = Vec::new();
            if blocks.iter().any(is_tool_output) {
                said.push(("tool", text_of_blocks(blocks.iter().filter(|block| is_tool_output(block)))));
            }
            let text = text_of_blocks(blocks.iter().filter(|block| !is_tool_output(block)));
            said.push((author(entry.get("origin"), truthy(entry.get("isMeta")), &text), text));
            said
        }
        _ => match queued_command(entry) {
            Some(attachment) => {
                let text = attachment.get("prompt").map(text_of).unwrap_or_default();
                vec![(author(attachment.get("origin"), truthy(attachment.get("isMeta")), &text), text)]
            }
            None => Vec::new(),
        },
    }
}

/// What a tool call did, as a line to search: the command a
/// shell ran, the file a file tool touched, what a search or web tool looked
/// for. The rest of a call's input is left out: the contents a tool writes are
/// in the file on disk, and the other tools' arguments (MCP, agents, tasks)
/// are mostly noise.
pub fn command_of(call: &Value) -> Option<String> {
    let input = call.get("input")?;
    let field = |name: &str| input.get(name).and_then(Value::as_str).filter(|value| !value.is_empty());
    let tool = call.get("name")?.as_str()?;
    match tool {
        "Bash" => field("command").map(str::to_string),
        "Read" | "Edit" | "MultiEdit" | "Write" => field("file_path").map(|path| format!("{tool} {path}")),
        "NotebookEdit" => field("notebook_path").or_else(|| field("file_path")).map(|path| format!("{tool} {path}")),
        "Grep" | "Glob" => field("pattern").map(|pattern| match field("path") {
            Some(path) => format!("{tool} {pattern} in {path}"),
            None => format!("{tool} {pattern}"),
        }),
        "WebFetch" => field("url").map(|url| format!("{tool} {url}")),
        "WebSearch" => field("query").map(|query| format!("{tool} {query}")),
        _ => None,
    }
}

/// One cached turn.
struct CachedTurn {
    seq: i64,
    role: &'static str,
    text: String,
    /// The entry's own ISO timestamp: for a line typed mid-turn, the moment it
    /// was typed, not the later moment it reached the model.
    said_at: SqlValue,
}

/// The timestamp as Python's sqlite3 binds the JSON value: text, a number, or NULL.
fn said_at_of(entry: &Value) -> SqlValue {
    match entry.get("timestamp") {
        Some(Value::String(stamp)) => SqlValue::Text(stamp.clone()),
        Some(Value::Bool(flag)) => SqlValue::Integer(*flag as i64),
        Some(Value::Number(number)) => match number.as_i64() {
            Some(integer) => SqlValue::Integer(integer),
            None => SqlValue::Real(number.as_f64().unwrap_or(0.0)),
        },
        _ => SqlValue::Null,
    }
}

/// The turns of a session file from a byte offset, numbered from `first_seq`,
/// and the offset just after the last line taken, where the next sync of a
/// growing file starts.
///
/// A broken line is passed over for good. A last line without its newline is
/// taken only if it parses: Claude Code may still be writing it, and the next
/// sync reads it whole.
///
/// A subagent's file has no user's line: what it files as a user turn (the
/// brief, the parent's later messages) was written by the parent agent, so
/// `written_by_parent` labels it `assistant`, as a peer turn is labelled in a
/// session file. Tool output, summaries and notices keep their labels.
fn read_turns(path: &Path, offset: u64, first_seq: i64, written_by_parent: bool) -> std::io::Result<(Vec<CachedTurn>, u64)> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut reader = BufReader::with_capacity(1 << 20, file);
    let (mut consumed, mut seq, mut found) = (offset, first_seq, Vec::new());
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line)? as u64;
        if read == 0 {
            break;
        }
        let Some(entry) = parse_lossy(&line) else {
            if line.ends_with(b"\n") {
                consumed += read;
            }
            continue;
        };
        consumed += read;
        for (mut role, text) in turns(&entry) {
            if role == "user" && written_by_parent {
                role = "assistant";
            }
            if !text.is_empty() {
                found.push(CachedTurn { seq, role, text, said_at: said_at_of(&entry) });
                seq += 1;
            }
        }
    }
    Ok((found, consumed))
}

// ---- The files ------------------------------------------------------------

/// A subagent's conversation lives at <project>/<parent session id>/subagents/agent-<id>.jsonl.
fn is_subagent(path: &Path) -> bool {
    path.parent().and_then(Path::file_name).is_some_and(|name| name == "subagents")
}

impl Claude {
    /// (file, project) for every session file, then every subagent file of the project.
    ///
    /// Both kinds share the project dir's name, so a subagent hit is filed under
    /// the project of the session that started it.
    fn session_files(&self) -> std::io::Result<Vec<(PathBuf, String)>> {
        let mut files = Vec::new();
        for entry in fs::read_dir(&self.projects)? {
            let Ok(entry) = entry else { continue };
            let project_directory = entry.path();
            let Some(name) = entry.file_name().to_str().map(str::to_string) else { continue };
            if !project_directory.is_dir() {
                continue;
            }
            let project = format!("/{}", name.trim_start_matches('-').replace('-', "/"));
            for file in entries_named(&project_directory, |name| name.ends_with(".jsonl")) {
                files.push((file, project.clone()));
            }
            for child in entries_named(&project_directory, |_| true) {
                if !child.is_dir() {
                    continue;
                }
                let subagents = child.join("subagents");
                for file in entries_named(&subagents, |name| named_like(name, "agent-", ".jsonl")) {
                    files.push((file, project.clone()));
                }
            }
        }
        Ok(files)
    }

    /// The line that says a hit is a subagent, from its .meta.json beside the file.
    ///
    /// Read when a Session is built, not cached: the meta file is tiny, and only
    /// the sessions that a search or a lookup shows need it. A missing or broken
    /// file leaves the parent only.
    fn subagent_note(path: &Path, parent_id: &str) -> (String, String) {
        let meta_path = path.with_file_name(format!("{}.meta.json", stem_of(path)));
        let meta: Value = fs::read_to_string(meta_path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .filter(Value::is_object)
            .unwrap_or(Value::Null);
        let (description, kind) = (meta.get("description"), meta.get("agentType"));
        let mut named = Vec::new();
        if truthy(description) {
            named.push(format!("\"{}\"", python_str(description.unwrap())));
        }
        if truthy(kind) {
            named.push(format!("({})", python_str(kind.unwrap())));
        }
        let note = if named.is_empty() { format!("of session {parent_id}") } else { format!("{} of session {parent_id}", named.join(" ")) };
        // The list's header line names it shortly: the description, cut to a few words.
        let tag = match description.filter(|description| truthy(Some(description))) {
            Some(description) => format!("subagent \"{}\"", crate::text::first_characters(&python_str(description), 60)),
            None => "subagent".to_string(),
        };
        (note, tag)
    }

    /// The Session (without matches) that a session file or a subagent file belongs to.
    ///
    /// A subagent cannot be resumed on its own, so it resumes its parent.
    fn session_of(path: &Path, project_path: &str) -> Result<Session, SourceError> {
        let when = local_time_of_timestamp(python_mtime(&fs::metadata(path)?));
        let stem = stem_of(path);
        let mut session = Session {
            source: NAME.to_string(),
            project: name_of(project_path),
            when,
            path: path_text(path),
            ..Session::default()
        };
        if is_subagent(path) {
            let parent_id = path
                .parent()
                .and_then(Path::parent)
                .and_then(Path::file_name)
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            session.id = stem.strip_prefix("agent-").unwrap_or(&stem).to_string();
            session.resume = format!("claude --resume {parent_id}");
            (session.subagent, session.tag) = Claude::subagent_note(path, &parent_id);
        } else {
            session.resume = format!("claude --resume {stem}");
            session.id = stem;
        }
        Ok(session)
    }

    /// Bring the cache level with the session files.
    ///
    /// `file.size` holds the bytes already read, not the file's size. A file that
    /// is larger has new lines past that point, and only they are read, numbered
    /// after the turns already cached. A file that is smaller, or the same size
    /// with another mtime, was rewritten, and is read again from the start.
    ///
    /// Each file commits on its own. Taking a session out of the index costs about
    /// as much as putting it in (25 s for the largest, 90 MB of text), so a sync
    /// that drops several may outlast the search deadline; what it finished stays,
    /// and the next search goes on from there instead of starting over.
    pub fn sync(&self, connection: &Connection) -> Result<(), SourceError> {
        let known: HashMap<String, (f64, i64)> = connection
            .prepare("SELECT path, mtime, size FROM file")?
            .query_map([], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))))?
            .collect::<Result<_, _>>()?;
        let mut seen = HashSet::new();

        for (path, project) in self.session_files()? {
            let key = path_text(&path);
            seen.insert(key.clone());
            let Ok(metadata) = fs::metadata(&path) else { continue };
            let (mtime, size) = (python_mtime(&metadata), metadata.len() as i64);
            let stored = known.get(&key).copied();
            if stored == Some((mtime, size)) {
                continue; // untouched since the last sync
            }

            let appended = stored.is_some_and(|(_, stored_size)| size > stored_size);
            let (offset, first_seq) = match stored {
                Some((_, stored_size)) if appended => {
                    let first_seq: i64 = connection.query_row(
                        "SELECT coalesce(max(seq), -1) + 1 FROM msg WHERE path = ?",
                        [&key],
                        |row| row.get(0),
                    )?;
                    (stored_size as u64, first_seq)
                }
                _ => (0, 0),
            };

            let Ok((turns, consumed)) = read_turns(&path, offset, first_seq, is_subagent(&path)) else { continue };
            // The mtime after the read: a line written during it is either read
            // now or past `consumed`, and the next sync sees the file as grown.
            let Ok(metadata) = fs::metadata(&path) else { continue };
            let mtime = python_mtime(&metadata);

            in_one_commit(connection, || {
                if !appended {
                    connection.execute("DELETE FROM msg WHERE path = ?", [&key])?;
                }
                let mut insert = connection.prepare_cached("INSERT INTO msg VALUES (?, ?, ?, ?, ?)")?;
                for turn in &turns {
                    insert.execute((&key, turn.seq, turn.role, &turn.text, &turn.said_at))?;
                }
                connection.execute("INSERT OR REPLACE INTO file VALUES (?, ?, ?, ?)", (&key, mtime, consumed as i64, &project))?;
                Ok(())
            })?;
        }

        for stale in known.keys().filter(|path| !seen.contains(*path)) {
            in_one_commit(connection, || {
                connection.execute("DELETE FROM msg WHERE path = ?", [stale])?;
                connection.execute("DELETE FROM file WHERE path = ?", [stale])?;
                Ok(())
            })?;
        }
        Ok(())
    }
}

// ---- The search -----------------------------------------------------------

const ROWS_SQL: &str = "
    SELECT m.path, m.seq, f.project, m.role, m.text, m.said_at
    FROM msg m JOIN file f ON f.path = m.path
    WHERE 1 = 1
";

/// A matching turn: (path, seq, project path, role, snippet, said_at).
struct Found {
    path: String,
    seq: i64,
    project_path: String,
    role: String,
    snippet: String,
    said_at: Option<String>,
}

/// The rows one thread reads: a WHERE fragment and its params.
struct Slice {
    clause: String,
    params: Vec<SqlValue>,
}

fn text_values(texts: Vec<String>) -> Vec<SqlValue> {
    texts.into_iter().map(SqlValue::Text).collect()
}

fn text_of_column(value: ValueRef) -> std::borrow::Cow<str> {
    match value {
        ValueRef::Text(bytes) => String::from_utf8_lossy(bytes),
        _ => "".into(),
    }
}

fn said_at_of_column(value: ValueRef) -> Option<String> {
    match value {
        ValueRef::Text(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
        _ => None,
    }
}

/// The matching turns among the rows of one slice. The one place that runs the regex.
fn rows_of_slice(connection: &Connection, slice: &Slice, pattern: &Pattern) -> rusqlite::Result<Vec<Found>> {
    let mut statement = connection.prepare(&format!("{ROWS_SQL}{}", slice.clause))?;
    let mut rows = statement.query(params_from_iter(slice.params.iter()))?;
    let mut found = Vec::new();
    while let Some(row) = rows.next()? {
        let text = text_of_column(row.get_ref(4)?);
        if let Some(range) = pattern.find(&text) {
            found.push(Found {
                path: row.get(0)?,
                seq: row.get(1)?,
                project_path: row.get(2)?,
                role: row.get(3)?,
                snippet: snippet_for(&text, range.start, range.end),
                said_at: said_at_of_column(row.get_ref(5)?),
            });
        }
    }
    Ok(found)
}

/// Search each slice in a thread with its own read-only connection.
fn rows_of_slices_in_threads(database_file: &str, slices: &[Slice], pattern: &Pattern) -> Result<Vec<Found>, SourceError> {
    std::thread::scope(|scope| {
        let searches: Vec<_> = slices
            .iter()
            .map(|slice| {
                scope.spawn(move || -> Result<Vec<Found>, SourceError> {
                    let own = cache::open_for_reading(database_file)?;
                    Ok(rows_of_slice(&own, slice, pattern)?)
                })
            })
            .collect();
        let mut found = Vec::new();
        for search in searches {
            let answer = search
                .join()
                .map_err(|_| SourceError::new("RuntimeError", "a search thread died without an answer"))?;
            found.extend(answer?);
        }
        Ok(found)
    })
}

/// A candidate row held in memory, for the overlay, whose rows only its own
/// connection can read.
struct Candidate {
    path: String,
    seq: i64,
    project_path: String,
    role: String,
    text: String,
    said_at: Option<String>,
}

/// How much text the overlay path holds at once before it runs the regex on it.
const BATCH_BYTES: usize = 32 << 20;

/// The matching turns of one query on one connection: its rows are read here,
/// in batches, and each batch is searched by several threads.
fn rows_of_query_in_batches(
    connection: &Connection,
    slice: &Slice,
    pattern: &Pattern,
    threads: usize,
) -> rusqlite::Result<Vec<Found>> {
    let mut statement = connection.prepare(&format!("{ROWS_SQL}{}", slice.clause))?;
    let mut rows = statement.query(params_from_iter(slice.params.iter()))?;
    let (mut found, mut batch, mut batch_bytes) = (Vec::new(), Vec::new(), 0);
    loop {
        let row = rows.next()?;
        if let Some(row) = row {
            let text = text_of_column(row.get_ref(4)?).into_owned();
            batch_bytes += text.len();
            batch.push(Candidate {
                path: row.get(0)?,
                seq: row.get(1)?,
                project_path: row.get(2)?,
                role: row.get(3)?,
                text,
                said_at: said_at_of_column(row.get_ref(5)?),
            });
        }
        let last = row.is_none();
        if batch_bytes >= BATCH_BYTES || (last && !batch.is_empty()) {
            found.extend(search_candidates(&std::mem::take(&mut batch), pattern, threads));
            batch_bytes = 0;
        }
        if last {
            return Ok(found);
        }
    }
}

fn search_candidates(candidates: &[Candidate], pattern: &Pattern, threads: usize) -> Vec<Found> {
    let share = candidates.len().div_ceil(threads.max(1)).max(1);
    std::thread::scope(|scope| {
        let searches: Vec<_> = candidates
            .chunks(share)
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .filter_map(|candidate| {
                            let range = pattern.find(&candidate.text)?;
                            Some(Found {
                                path: candidate.path.clone(),
                                seq: candidate.seq,
                                project_path: candidate.project_path.clone(),
                                role: candidate.role.clone(),
                                snippet: snippet_for(&candidate.text, range.start, range.end),
                                said_at: candidate.said_at.clone(),
                            })
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        searches.into_iter().flat_map(|search| search.join().unwrap_or_default()).collect()
    })
}

/// Contiguous pieces of nearly the same length; always at least one.
pub fn split<T: Clone>(items: &[T], parts: usize) -> Vec<Vec<T>> {
    let size = items.len().div_ceil(parts.max(1)).max(1);
    if items.is_empty() {
        return vec![Vec::new()];
    }
    items.chunks(size).map(<[T]>::to_vec).collect()
}

/// (low, high) ranges of nearly the same width that together cover 1..=last_rowid.
pub fn rowid_ranges(last_rowid: i64, parts: usize) -> Vec<(i64, i64)> {
    let width = (last_rowid.max(0) as u64).div_ceil(parts.max(1) as u64).max(1) as i64;
    (1..=last_rowid.max(1)).step_by(width as usize).map(|low| (low, (low + width - 1).min(last_rowid))).collect()
}

impl Claude {
    /// Every matching turn, in no order.
    ///
    /// The candidates are cut into slices, each searched in a thread of its own.
    /// Every slice stops at the last rowid this snapshot holds, so together they
    /// read the rows one search in one thread would read.
    fn matching_rows(
        &self,
        connection: &Connection,
        pattern: &Pattern,
        project: Option<&str>,
        roles: Option<&[String]>,
    ) -> Result<Vec<Found>, SourceError> {
        let (mut project_clause, mut project_params) = match project {
            Some(project) if !project.is_empty() => {
                (" AND instr(lower(f.project), lower(?)) > 0".to_string(), vec![SqlValue::Text(project.to_string())])
            }
            _ => (String::new(), Vec::new()),
        };
        // `--role` in the SQL, so the rows of other roles are never read.
        if let Some(roles) = roles {
            project_clause += &format!(" AND m.role IN ({})", vec!["?"; roles.len()].join(", "));
            project_params.extend(roles.iter().cloned().map(SqlValue::Text));
        }

        // The read-only overlay lives in the memory of this connection, so another
        // connection cannot see it.
        let own_connection_only = self.index.is_shadowed(connection)? || cache::stored_file(connection)?.is_empty();
        if own_connection_only {
            let (clause, params) = self.index.candidate_filter(connection, "m", pattern.source())?;
            let slice = Slice { clause: clause + &project_clause, params: [text_values(params), project_params].concat() };
            let threads = self.slices.threads_max.max(1);
            return Ok(rows_of_query_in_batches(connection, &slice, pattern, threads)?);
        }

        let last_rowid: i64 = connection.query_row("SELECT coalesce(max(rowid), 0) FROM msg", [], |row| row.get(0))?;
        let slices: Vec<Slice> = match self.index.candidate_rowids(connection, pattern.source(), last_rowid)? {
            Some(candidates) => split(&candidates, self.slices.threads_for(candidates.len()))
                .into_iter()
                .map(|chunk| {
                    let rowids: Vec<String> = chunk.iter().map(i64::to_string).collect();
                    Slice {
                        clause: format!(" AND m.rowid IN (SELECT value FROM json_each(?)){project_clause}"),
                        params: [vec![SqlValue::Text(format!("[{}]", rowids.join(", ")))], project_params.clone()].concat(),
                    }
                })
                .collect(),
            None => {
                let (like, like_params) = self.index.candidate_filter(connection, "m", pattern.source())?;
                let like_params = text_values(like_params);
                rowid_ranges(last_rowid, self.slices.threads_for(last_rowid.max(0) as usize))
                    .into_iter()
                    .map(|(low, high)| Slice {
                        clause: format!(" AND m.rowid BETWEEN ? AND ?{like}{project_clause}"),
                        params: [vec![SqlValue::Integer(low), SqlValue::Integer(high)], like_params.clone(), project_params.clone()]
                            .concat(),
                    })
                    .collect()
            }
        };

        if slices.len() == 1 {
            return Ok(rows_of_slice(connection, &slices[0], pattern)?);
        }
        rows_of_slices_in_threads(&cache::stored_file(connection)?, &slices, pattern)
    }
}

impl Source for Claude {
    fn name(&self) -> &'static str {
        NAME
    }

    fn search(&self, pattern: &Pattern, project: Option<&str>) -> Result<Vec<Session>, SourceError> {
        self.search_by_role(pattern, project, None)
    }

    fn search_by_role(&self, pattern: &Pattern, project: Option<&str>, roles: Option<&[String]>) -> Result<Vec<Session>, SourceError> {
        if !self.projects.is_dir() {
            return Ok(Vec::new());
        }

        let connection = cache::open(&self.cache_directory, NAME)?;
        self.sync(&connection)?;
        if let Err(error) = self.index.fill(&connection, &self.fill, None) {
            // Another search or a --rebuild is filling it; this one searches with
            // what is there, and a missing piece sends it down the LIKE path.
            if !is_busy(&error) {
                return Err(error.into());
            }
        }

        connection.execute_batch("BEGIN")?; // the index is checked and read in one snapshot
        let mut found = self.matching_rows(&connection, pattern, project, roles)?;
        drop(connection);

        found.sort_by(|one, other| (one.path.as_str(), one.seq).cmp(&(other.path.as_str(), other.seq)));
        let mut sessions: Vec<Session> = Vec::new();
        for turn in found {
            if sessions.last().is_none_or(|session| session.path != turn.path) {
                sessions.push(Claude::session_of(Path::new(&turn.path), &turn.project_path)?);
            }
            let session = sessions.last_mut().expect("a session was just pushed");
            session.matches.push(Match {
                role: turn.role,
                snippet: turn.snippet,
                when: turn.said_at.as_deref().and_then(parse_iso),
            });
        }
        Ok(sessions)
    }

    fn count(&self) -> Result<usize, SourceError> {
        if !self.projects.is_dir() {
            return Ok(0);
        }
        Ok(self.session_files()?.len())
    }

    /// Find one session by its id, which is the stem of its .jsonl.
    ///
    /// A subagent conversation answers to its agent id, bare or as the file's
    /// stem (`agent-<id>`).
    ///
    /// `search` cannot do this. It matches the *text* of messages, and a session's
    /// id is not written inside its own transcript, so searching for the id finds
    /// whatever other session happened to print it, not the session it names. The
    /// id lives in the filename, so the lookup is a filesystem walk, not a query.
    fn by_id(&self, session_id: &str) -> Result<Option<Session>, SourceError> {
        if !self.projects.is_dir() {
            return Ok(None);
        }
        for (path, project) in self.session_files()? {
            let stem = stem_of(&path);
            let named = stem == session_id || (is_subagent(&path) && stem.strip_prefix("agent-") == Some(session_id));
            if named {
                return Claude::session_of(&path, &project).map(Some);
            }
        }
        Ok(None)
    }

    fn transcript(&self, session: &Session) -> Result<Vec<(String, String)>, SourceError> {
        let path = Path::new(&session.path);
        let (turns, _) = read_turns(path, 0, 0, is_subagent(path))?;
        Ok(turns.into_iter().map(|turn| (turn.role.to_string(), turn.text)).collect())
    }

    fn timed_transcript(&self, session: &Session) -> Result<Vec<Turn>, SourceError> {
        let path = Path::new(&session.path);
        let (turns, _) = read_turns(path, 0, 0, is_subagent(path))?;
        Ok(turns
            .into_iter()
            .map(|turn| {
                let when = match &turn.said_at {
                    SqlValue::Text(stamp) => parse_iso(stamp),
                    _ => None,
                };
                Turn { role: turn.role.to_string(), text: turn.text, when }
            })
            .collect())
    }

    /// Build the whole cache and its index now, with no budget: `--rebuild`.
    ///
    /// It runs outside the search deadline and takes minutes for gigabytes of
    /// text, so it says how far it got.
    fn rebuild(&self, report: &mut dyn FnMut(&str)) -> Result<(), SourceError> {
        if !self.projects.is_dir() {
            return Ok(());
        }
        let started = Instant::now();
        let connection = cache::open(&self.cache_directory, NAME)?;
        report(&format!("{NAME}: reading the session files"));
        self.sync(&connection)?;

        let plan = FillPlan { budget: None, seconds_per_chunk: REBUILD_SECONDS_PER_CHUNK, ..self.fill };
        let complete = {
            let mut progress = |indexed: i64, missing: i64| {
                let share = if missing != 0 { indexed as f64 / missing as f64 } else { 1.0 };
                report(&format!(
                    "{NAME}: indexed {:.0} of {:.0} MB ({:.0}%), {:.0}s",
                    indexed as f64 / 1e6,
                    missing as f64 / 1e6,
                    share * 100.0,
                    started.elapsed().as_secs_f64()
                ));
            };
            self.index.fill(&connection, &plan, Some(&mut progress))?
        };
        let elapsed = started.elapsed().as_secs_f64();
        if complete {
            report(&format!("{NAME}: cache and index ready in {elapsed:.0}s"));
        } else {
            report(&format!("{NAME}: cache ready in {elapsed:.0}s; it cannot be written here, so no index"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slices_cover_every_rowid_exactly_once() {
        for (last, parts) in [(240, 8), (7, 3), (1, 8), (0, 4), (100, 1)] {
            let covered: Vec<i64> = rowid_ranges(last, parts).iter().flat_map(|&(low, high)| low..=high).collect();
            assert_eq!(covered, (1..=last).collect::<Vec<_>>(), "{last} in {parts}");
            let items: Vec<i64> = (0..last).collect();
            assert_eq!(split(&items, parts).iter().map(Vec::len).sum::<usize>(), last as usize);
        }
    }

    #[test]
    fn stem_drops_only_the_last_suffix() {
        assert_eq!(stem_of(Path::new("/a/agent-x.jsonl")), "agent-x");
        assert_eq!(stem_of(Path::new("/a/.jsonl")), ".jsonl");
        assert_eq!(stem_of(Path::new("/a/s.1.jsonl")), "s.1");
    }
}
