//! Codex CLI: `~/.codex/sessions/YYYY/MM/DD/rollout-<ts>-<uuid>.jsonl`.
//!
//! Records are typed. `session_meta` (first line) carries the session id and
//! cwd; `response_item` carries the messages. Roles other than user/assistant
//! are scaffolding (developer prompts, permission blurbs) and are skipped.
//!
//! Codex compresses finished rollouts to `.jsonl.zst`, so both forms are read.
//! Like Claude, the text is mirrored into a local cache keyed by file.
//! Rereading every rollout on each query cost ~3 s once the history reached 250 MB.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use chrono::NaiveDateTime;
use regex::Regex;
use rusqlite::params_from_iter;
use rusqlite::types::Value as SqlValue;
use serde_json::Value;

use super::files::{entries_named_below, name_of_file, named_like, path_text, python_mtime};
use super::{Source, in_one_commit};
use crate::cache;
use crate::failure::SourceError;
use crate::json::{text_lines, text_or_empty, truthy};
use crate::pattern::Pattern;
use crate::prefilter::like_clause;
use crate::session::{Match, Session, Turn, local_time_of_timestamp, name_of, parse_iso, snippet_for};

pub const NAME: &str = "codex";

/// rollout-<YYYY-MM-DDTHH-MM-SS>-<id of the thread the file records>
static ROLLOUT_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^rollout-\d{4}-\d{2}-\d{2}T\d{2}-\d{2}-\d{2}-(?P<thread>.+)$").unwrap());

pub struct Codex {
    pub sessions: PathBuf,
    pub cache_directory: PathBuf,
}

impl Codex {
    pub fn new(home: &Path, cache_directory: PathBuf) -> Codex {
        Codex { sessions: home.join(".codex").join("sessions"), cache_directory }
    }
}

/// The Codex app opens every chat in a throwaway folder, <root>/<date>/<random-name>
/// (root: ~/Documents/Codex, or the projectlessWorkspaceRoot
/// ~/.config/Codex/scratch-workspaces). That last name is not a project, so
/// keep the date and the "Codex" parent: "mano" alone reads like one.
fn label(cwd: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if cwd.starts_with('/') {
        parts.push("/");
    }
    parts.extend(cwd.split('/').filter(|part| !part.is_empty() && *part != "."));
    if parts.len() >= 3 && matches!(parts[parts.len() - 3], "Codex" | "scratch-workspaces") {
        return parts[parts.len() - 3..].join("/");
    }
    let name = name_of(cwd);
    if name.is_empty() { cwd.to_string() } else { name }
}

fn text_of(payload: &Value) -> String {
    let Some(items) = payload.get("content").and_then(Value::as_array) else { return String::new() };
    let parts: Vec<&str> = items
        .iter()
        .filter(|item| item.is_object())
        .filter(|item| matches!(item.get("type").and_then(Value::as_str), Some("input_text" | "output_text" | "text")))
        .map(|item| text_or_empty(item.get("text")))
        .collect();
    parts.join("\n")
}

/// What a tool call ran, as a line to search, or None for a
/// call that is not a shell command or a patch.
///
/// Codex records three shapes: a `function_call` named `exec_command` whose
/// JSON arguments hold `cmd`; a `custom_tool_call` named `exec`, JavaScript
/// that calls `tools.exec_command({cmd: ...})` and other tools; and a
/// `custom_tool_call` named `apply_patch`, whose input is the patch.
pub fn command_of(payload: &Value) -> Option<String> {
    let name = payload.get("name").and_then(Value::as_str)?;
    match (payload.get("type").and_then(Value::as_str)?, name) {
        ("function_call", "exec_command") => {
            let arguments: Value = serde_json::from_str(payload.get("arguments")?.as_str()?).ok()?;
            match arguments.get("cmd")? {
                Value::String(command) => Some(command.clone()),
                Value::Array(words) => Some(words.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" ")),
                _ => None,
            }
        }
        ("custom_tool_call", "exec") => Some(command_of_code(payload.get("input")?.as_str()?)),
        ("custom_tool_call", "apply_patch") => Some(format!("apply_patch {}", patched_paths(payload.get("input")?.as_str()?))),
        _ => None,
    }
}

/// `tools.exec_command({cmd: "<literal>"` and the literal, in any of JavaScript's three quotes.
static LITERAL_COMMAND: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?s)exec_command\(\s*\{\s*cmd\s*:\s*("(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|`(?:[^`\\$]|\\.)*`)"#).unwrap()
});
static TOOL_CALL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"tools\.\w+\(").unwrap());
static PATCH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)\*\*\* Begin Patch.*?\*\*\* End Patch").unwrap());
static PATCHED_FILE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\*\*\* (?:Add File|Update File|Delete File|Move to): ([^\n\\"'`]+)"#).unwrap());

/// The commands a piece of code-mode JavaScript ran. When it only calls
/// `exec_command` with literal commands, those commands, one per line;
/// otherwise the code itself, each patch in it cut down to the paths it
/// touches, since a patch carries file contents.
fn command_of_code(code: &str) -> String {
    let literals: Vec<String> = LITERAL_COMMAND.captures_iter(code).map(|found| unquote_javascript(&found[1])).collect();
    if !literals.is_empty() && literals.len() == TOOL_CALL.find_iter(code).count() {
        return literals.join("\n");
    }
    PATCH.replace_all(code, |patch: &regex::Captures| format!("apply_patch {}", patched_paths(&patch[0]))).into_owned()
}

/// The files a patch adds, updates, deletes or moves to, separated by spaces.
fn patched_paths(patch: &str) -> String {
    let paths: Vec<&str> = PATCHED_FILE.captures_iter(patch).map(|found| found.get(1).map_or("", |path| path.as_str().trim())).collect();
    paths.join(" ")
}

/// The text of a JavaScript string literal, quotes included in `literal`.
fn unquote_javascript(literal: &str) -> String {
    let inner = &literal[1..literal.len() - 1];
    let mut text = String::with_capacity(inner.len());
    let mut characters = inner.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            text.push(character);
            continue;
        }
        match characters.next() {
            Some('n') => text.push('\n'),
            Some('t') => text.push('\t'),
            Some('r') => text.push('\r'),
            Some('0') => text.push('\0'),
            Some('\n') | None => {}
            Some(hex @ ('u' | 'x')) => {
                let digits: String = characters.by_ref().take(if hex == 'u' { 4 } else { 2 }).collect();
                match u32::from_str_radix(&digits, 16).ok().and_then(char::from_u32) {
                    Some(decoded) => text.push(decoded),
                    None => {
                        text.push('\\');
                        text.push(hex);
                        text.push_str(&digits);
                    }
                }
            }
            Some(other) => text.push(other),
        }
    }
    text
}

/// The name without `.zst` and `.jsonl`.
fn stem(path: &Path) -> String {
    let name = name_of_file(path);
    let name = name.strip_suffix(".zst").unwrap_or(&name);
    name.strip_suffix(".jsonl").unwrap_or(name).to_string()
}

/// The text of a rollout, uncompressed when it is a `.zst`; Err for a corrupt archive.
fn contents(path: &Path) -> Result<Vec<u8>, String> {
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    if !name_of_file(path).ends_with(".zst") {
        return Ok(bytes);
    }
    let mut input: &[u8] = &bytes;
    let mut output = Vec::new();
    while !input.is_empty() {
        let mut frame = ruzstd::decoding::StreamingDecoder::new(&mut input).map_err(|error| error.to_string())?;
        frame.read_to_end(&mut output).map_err(|error| error.to_string())?;
    }
    Ok(output)
}

/// One rollout read: its session id, cwd, start and turns.
struct Rollout {
    session_id: String,
    cwd: String,
    started: Option<NaiveDateTime>,
    turns: Vec<Turn>,
}

/// When a record was written: every line of a rollout carries its own timestamp.
fn said_at(entry: &Value) -> Option<NaiveDateTime> {
    entry.get("timestamp").and_then(Value::as_str).and_then(parse_iso)
}

fn parse(path: &Path) -> Result<Rollout, String> {
    let mut rollout = Rollout { session_id: stem(path), cwd: String::new(), started: None, turns: Vec::new() };
    let empty = Value::Object(Default::default());
    for line in text_lines(&contents(path)?) {
        let Ok(entry) = serde_json::from_str::<Value>(&line) else { continue };
        if !entry.is_object() {
            continue;
        }
        let payload = entry.get("payload").filter(|payload| payload.is_object()).unwrap_or(&empty);
        match entry.get("type").and_then(Value::as_str) {
            Some("session_meta") => {
                if truthy(payload.get("session_id")) {
                    rollout.session_id = text_or_empty(payload.get("session_id")).to_string();
                }
                rollout.cwd = text_or_empty(payload.get("cwd")).to_string();
                let stamp = if truthy(payload.get("timestamp")) { payload.get("timestamp") } else { entry.get("timestamp") };
                if truthy(stamp) {
                    let stamp = crate::json::python_str(stamp.unwrap());
                    rollout.started = parse_iso(&stamp).or(rollout.started);
                }
            }
            Some("response_item") if payload.get("type").and_then(Value::as_str) == Some("message") => {
                let role = payload.get("role").and_then(Value::as_str);
                let Some(role @ ("user" | "assistant")) = role else { continue };
                let text = text_of(payload);
                if !text.is_empty() {
                    rollout.turns.push(Turn { role: role.to_string(), text, when: said_at(&entry) });
                }
            }
            Some("response_item") => {
                if let Some(command) = command_of(payload).filter(|command| !command.trim().is_empty()) {
                    rollout.turns.push(Turn { role: "command".to_string(), text: command, when: said_at(&entry) });
                }
            }
            _ => {}
        }
    }
    Ok(rollout)
}

/// Python's `datetime.isoformat()` of a naive time.
fn iso_format(when: &NaiveDateTime) -> String {
    let micro = when.and_utc().timestamp_subsec_micros();
    if micro == 0 { when.format("%Y-%m-%dT%H:%M:%S").to_string() } else { format!("{}.{micro:06}", when.format("%Y-%m-%dT%H:%M:%S")) }
}

impl Codex {
    fn rollouts(&self) -> Vec<PathBuf> {
        let mut found = entries_named_below(&self.sessions, &|name| named_like(name, "rollout-", ".jsonl"));
        found.extend(entries_named_below(&self.sessions, &|name| named_like(name, "rollout-", ".jsonl.zst")));
        found
    }

    fn sync(&self, cache: &rusqlite::Connection) -> Result<(), SourceError> {
        let known: HashMap<String, (f64, i64)> = cache
            .prepare("SELECT path, mtime, size FROM file")?
            .query_map([], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))))?
            .collect::<Result<_, _>>()?;
        let mut seen = HashSet::new();
        in_one_commit(cache, || {
            for path in self.rollouts() {
                let key = path_text(&path);
                seen.insert(key.clone());
                let Ok(metadata) = std::fs::metadata(&path) else { continue };
                let (mtime, size) = (python_mtime(&metadata), metadata.len() as i64);
                if known.get(&key) == Some(&(mtime, size)) {
                    continue; // untouched since the last sync
                }
                // One corrupt archive must not hide the rest.
                let Ok(rollout) = parse(&path) else { continue };
                cache.execute("DELETE FROM msg WHERE path = ?", [&key])?;
                let mut insert = cache.prepare_cached("INSERT INTO msg VALUES (?, ?, ?, ?)")?;
                for (seq, turn) in rollout.turns.iter().enumerate() {
                    insert.execute((&key, seq as i64, &turn.role, &turn.text))?;
                }
                cache.execute(
                    "INSERT OR REPLACE INTO file VALUES (?, ?, ?, ?, ?, ?)",
                    (&key, mtime, size, &rollout.session_id, &rollout.cwd, rollout.started.as_ref().map(iso_format)),
                )?;
            }
            for stale in known.keys().filter(|path| !seen.contains(*path)) {
                cache.execute("DELETE FROM msg WHERE path = ?", [stale])?;
                cache.execute("DELETE FROM file WHERE path = ?", [stale])?;
            }
            Ok(())
        })?;
        Ok(())
    }
}

impl Source for Codex {
    fn name(&self) -> &'static str {
        NAME
    }

    fn search(&self, pattern: &Pattern, project: Option<&str>) -> Result<Vec<Session>, SourceError> {
        if !self.sessions.is_dir() {
            return Ok(Vec::new());
        }
        let cache = cache::open(&self.cache_directory, NAME)?;
        self.sync(&cache)?;

        let (clause, params) = like_clause("m.text", pattern.source());
        let mut params: Vec<SqlValue> = params.into_iter().map(SqlValue::Text).collect();
        let mut sql = format!(
            "
        SELECT m.path, f.session_id, f.cwd, f.started, f.mtime, m.role, m.text
        FROM msg m JOIN file f ON f.path = m.path
        WHERE 1 = 1
    {clause}"
        );
        if let Some(project) = project.filter(|project| !project.is_empty()) {
            sql += " AND instr(lower(f.cwd), lower(?)) > 0";
            params.push(SqlValue::Text(project.to_string()));
        }
        sql += " ORDER BY m.path, m.seq";

        let mut sessions: Vec<Session> = Vec::new();
        let mut last_path = String::new();
        let mut statement = cache.prepare(&sql)?;
        let mut rows = statement.query(params_from_iter(params.iter()))?;
        while let Some(row) = rows.next()? {
            let text: String = row.get(6)?;
            let Some(found) = pattern.find(&text) else { continue };
            let path: String = row.get(0)?;
            if sessions.is_empty() || path != last_path {
                let session_id: String = row.get(1)?;
                let started: Option<String> = row.get(3)?;
                let mtime: f64 = row.get(4)?;
                let when = match started {
                    Some(started) => parse_iso(&started),
                    None => local_time_of_timestamp(mtime),
                };
                // A thread of its own (a subagent, a guardian review) is filed
                // under its conversation's id; `--session` opens it by its own.
                let open_id = ROLLOUT_NAME.captures(&stem(Path::new(&path))).map(|name| name["thread"].to_string()).unwrap_or_default();
                sessions.push(Session {
                    open_id,
                    source: NAME.into(),
                    project: label(&row.get::<_, String>(2)?),
                    when,
                    resume: format!("codex resume {session_id}"),
                    id: session_id,
                    ..Session::default()
                });
                last_path = path;
            }
            let session = sessions.last_mut().expect("a session was just pushed");
            session.matches.push(Match { role: row.get(5)?, snippet: snippet_for(&text, found.start, found.end), when: None });
        }
        Ok(sessions)
    }

    /// The first sync after the cache was dropped, outside the deadline of a search.
    fn rebuild(&self, report: &mut dyn FnMut(&str)) -> Result<(), SourceError> {
        if !self.sessions.is_dir() {
            return Ok(());
        }
        let started = std::time::Instant::now();
        report(&format!("{NAME}: reading the rollouts"));
        let cache = cache::open(&self.cache_directory, NAME)?;
        self.sync(&cache)?;
        report(&format!("{NAME}: cache ready in {:.0}s", started.elapsed().as_secs_f64()));
        Ok(())
    }

    fn count(&self) -> Result<usize, SourceError> {
        if !self.sessions.is_dir() {
            return Ok(0);
        }
        Ok(self.rollouts().len())
    }

    /// Find one rollout by the id at the end of its name.
    ///
    /// `search` cannot do this: it matches the text of messages, and the id is
    /// not written in them. Codex records a subagent or a guardian review as a
    /// thread of its own, in a rollout named by the thread's id. session_meta
    /// keeps the id of the conversation the thread belongs to: the one
    /// `codex resume` takes and `search` shows, and the name of the
    /// conversation's own rollout.
    fn by_id(&self, session_id: &str) -> Result<Option<Session>, SourceError> {
        if !self.sessions.is_dir() {
            return Ok(None);
        }
        for path in self.rollouts() {
            let named = ROLLOUT_NAME.captures(&stem(&path)).is_some_and(|name| &name["thread"] == session_id);
            if !named {
                continue;
            }
            // A corrupt archive; a plain twin may still answer.
            let Ok(rollout) = parse(&path) else { continue };
            let when = match rollout.started {
                Some(started) => Some(started),
                None => local_time_of_timestamp(python_mtime(&std::fs::metadata(&path)?)),
            };
            return Ok(Some(Session {
                source: NAME.into(),
                project: label(&rollout.cwd),
                when,
                resume: format!("codex resume {}", rollout.session_id),
                id: rollout.session_id,
                path: path_text(&path),
                ..Session::default()
            }));
        }
        Ok(None)
    }

    /// (role, text) for every user and assistant turn, oldest first.
    fn transcript(&self, session: &Session) -> Result<Vec<(String, String)>, SourceError> {
        Ok(self.timed_transcript(session)?.into_iter().map(|turn| (turn.role, turn.text)).collect())
    }

    fn timed_transcript(&self, session: &Session) -> Result<Vec<Turn>, SourceError> {
        parse(Path::new(&session.path)).map(|rollout| rollout.turns).map_err(|message| SourceError::new("ZstdError", message))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_throwaway_folder_keeps_its_date_and_root() {
        assert_eq!(label("/home/x/Documents/Codex/2026-07-09/mano"), "Codex/2026-07-09/mano");
        assert_eq!(label("/home/x/work/harbor"), "harbor");
        assert_eq!(label(""), "");
    }
}
