//! Grok TUI: `~/.grok/sessions/<urlencoded-cwd>/<session-id>/updates.jsonl`.
//!
//! `updates.jsonl` is the conversation log that `/resume` restores. Only user
//! and assistant text is searched; thoughts, tools and image payloads are
//! skipped. `GROK_HOME` overrides the root (default `~/.grok`).

use std::path::{Path, PathBuf};

use chrono::NaiveDateTime;
use serde_json::Value;

use super::Source;
use super::files::{name_of_file, path_text, python_mtime};
use crate::failure::SourceError;
use crate::json::{decode_lossy, python_str, read_json, text_lines, truthy};
use crate::pattern::Pattern;
use crate::session::{Match, Session, local_time_of_timestamp, matches_project, name_of, parse_iso, snippet_for};
use crate::text::strip;

pub const NAME: &str = "grok";

pub struct Grok {
    pub sessions: PathBuf,
}

impl Grok {
    pub fn new(home: &Path) -> Grok {
        let root = std::env::var_os("GROK_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".grok"));
        Grok { sessions: root.join("sessions") }
    }
}

fn role_of(kind: &str) -> Option<&'static str> {
    match kind {
        "user_message_chunk" => Some("user"),
        "agent_message_chunk" => Some("assistant"),
        _ => None,
    }
}

const TURN_COMPLETED: &str = "turn_completed";

/// Python's `urllib.parse.unquote`: %XX sequences become bytes, read as UTF-8
/// with U+FFFD for what is not.
fn unquote(text: &str) -> String {
    if !text.contains('%') {
        return text.to_string();
    }
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |at: usize| bytes.get(at).and_then(|byte| (*byte as char).to_digit(16));
        if bytes[i] == b'%'
            && let (Some(high), Some(low)) = (hex(i + 1), hex(i + 2))
        {
            decoded.push((high * 16 + low) as u8);
            i += 3;
            continue;
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn cwd_of(group: &Path, summary: Option<&Value>) -> String {
    let cwd = summary.and_then(|summary| summary.get("info")).filter(|info| truthy(Some(info))).and_then(|info| info.get("cwd"));
    if truthy(cwd) {
        return python_str(cwd.unwrap());
    }
    let marker = group.join(".cwd");
    if marker.is_file()
        && let Ok(bytes) = std::fs::read(&marker)
    {
        return strip(&decode_lossy(&crate::json::universal_newlines(&bytes))).to_string();
    }
    unquote(&name_of_file(group))
}

fn summary_of(session_directory: &Path) -> Option<Value> {
    let path = session_directory.join("summary.json");
    if !path.is_file() {
        return None;
    }
    read_json(&path).filter(Value::is_object)
}

fn chunk_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(content @ Value::Object(_)) => {
            if content.get("type").and_then(Value::as_str) == Some("image") {
                return String::new();
            }
            content.get("text").and_then(Value::as_str).unwrap_or("").to_string()
        }
        _ => String::new(),
    }
}

/// (role, text) for visible user/assistant turns, oldest first.
fn turns(path: &Path) -> Vec<(String, String)> {
    let mut turns = Vec::new();
    let Ok(bytes) = std::fs::read(path) else { return turns };
    let mut role: Option<&'static str> = None;
    let mut parts: Vec<String> = Vec::new();
    let mut flush = |role: &mut Option<&'static str>, parts: &mut Vec<String>| {
        let text = parts.concat();
        if let Some(said) = role
            && !strip(&text).is_empty()
        {
            turns.push((said.to_string(), text));
        }
        *role = None;
        parts.clear();
    };
    let empty = Value::Object(Default::default());
    for line in text_lines(&bytes) {
        let Ok(entry) = serde_json::from_str::<Value>(&line) else { continue };
        let params = entry.get("params").filter(|params| truthy(Some(params))).unwrap_or(&empty);
        let update = params.get("update").filter(|update| truthy(Some(update))).unwrap_or(&empty);
        let kind = update.get("sessionUpdate").and_then(Value::as_str);
        if let Some(next_role) = kind.and_then(role_of) {
            let text = chunk_text(update.get("content"));
            if text.is_empty() {
                continue;
            }
            if role.is_some_and(|said| said != next_role) {
                flush(&mut role, &mut parts);
            }
            role = Some(next_role);
            parts.push(text);
        } else if kind == Some(TURN_COMPLETED) {
            flush(&mut role, &mut parts);
        }
    }
    flush(&mut role, &mut parts);
    turns
}

impl Grok {
    /// (session dir, its group) for every session with an updates.jsonl.
    fn session_directories(&self) -> Vec<(PathBuf, PathBuf)> {
        let mut found = Vec::new();
        let Ok(groups) = std::fs::read_dir(&self.sessions) else { return found };
        for group in groups.filter_map(Result::ok).map(|entry| entry.path()).filter(|path| path.is_dir()) {
            let Ok(children) = std::fs::read_dir(&group) else { continue };
            for child in children.filter_map(Result::ok).map(|entry| entry.path()) {
                if child.is_dir() && child.join("updates.jsonl").is_file() {
                    found.push((child, group.clone()));
                }
            }
        }
        found
    }
}

/// (cwd, when) of a session: its summary's, or its folder's and its log's.
fn meta(session_directory: &Path, group: &Path) -> (String, Option<NaiveDateTime>) {
    let summary = summary_of(session_directory);
    let cwd = cwd_of(group, summary.as_ref());
    let mut when = summary.as_ref().and_then(|summary| {
        let updated = summary.get("updated_at");
        parse_iso(&if truthy(updated) { python_str(updated.unwrap()) } else { String::new() })
    });
    if when.is_none() {
        when = std::fs::metadata(session_directory.join("updates.jsonl"))
            .ok()
            .and_then(|metadata| local_time_of_timestamp(python_mtime(&metadata)));
    }
    (cwd, when)
}

fn project_of(cwd: &str) -> String {
    let name = name_of(cwd);
    if name.is_empty() { cwd.to_string() } else { name }
}

impl Source for Grok {
    fn name(&self) -> &'static str {
        NAME
    }

    fn search(&self, pattern: &Pattern, project: Option<&str>) -> Result<Vec<Session>, SourceError> {
        if !self.sessions.is_dir() {
            return Ok(Vec::new());
        }
        let mut sessions = Vec::new();
        for (session_directory, group) in self.session_directories() {
            let found: Vec<Match> = turns(&session_directory.join("updates.jsonl"))
                .into_iter()
                .filter_map(|(role, text)| {
                    let range = pattern.find(&text)?;
                    Some(Match { role, snippet: snippet_for(&text, range.start, range.end), when: None })
                })
                .collect();
            if found.is_empty() {
                continue;
            }
            let (cwd, when) = meta(&session_directory, &group);
            if !matches_project(&cwd, project) {
                continue;
            }
            let session_id = name_of_file(&session_directory);
            sessions.push(Session {
                source: NAME.into(),
                project: project_of(&cwd),
                when,
                resume: format!("grok --resume {session_id}"),
                id: session_id,
                matches: found,
                ..Session::default()
            });
        }
        Ok(sessions)
    }

    fn count(&self) -> Result<usize, SourceError> {
        Ok(self.session_directories().len())
    }

    fn by_id(&self, session_id: &str) -> Result<Option<Session>, SourceError> {
        for (session_directory, group) in self.session_directories() {
            if name_of_file(&session_directory) != session_id {
                continue;
            }
            let (cwd, when) = meta(&session_directory, &group);
            return Ok(Some(Session {
                source: NAME.into(),
                id: session_id.into(),
                project: project_of(&cwd),
                when,
                resume: format!("grok --resume {session_id}"),
                path: path_text(&session_directory.join("updates.jsonl")),
                ..Session::default()
            }));
        }
        Ok(None)
    }

    fn transcript(&self, session: &Session) -> Result<Vec<(String, String)>, SourceError> {
        Ok(turns(Path::new(&session.path)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unquote_reads_percent_escapes_as_utf8() {
        assert_eq!(unquote("%2Fhome%2Fx%2Fa%C3%A7%C3%A3o"), "/home/x/ação");
        assert_eq!(unquote("100%"), "100%");
    }
}
