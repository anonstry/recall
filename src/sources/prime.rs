//! prime-agent: `~/.prime/agent/sessions/<session id>.jsonl`, one session per file.
//!
//! Each line is an entry with a `type` and an ISO `timestamp`. The turns come from
//! three kinds: a `message` (its content blocks, by role), a `custom_message`
//! (what the harness told the conversation) and a `compaction` (its summary).
//! Thoughts and images are skipped.

use std::path::{Path, PathBuf};

use chrono::NaiveDateTime;
use serde_json::Value;

use super::Source;
use super::files::{entries_named, path_text, python_mtime, stem_of};
use crate::failure::SourceError;
use crate::json::text_lines;
use crate::pattern::Pattern;
use crate::session::{Match, Session, Turn, local_time_of_timestamp, matches_project, name_of, parse_iso, snippet_for};
use crate::text::strip;

pub const NAME: &str = "prime";

pub struct Prime {
    pub sessions: PathBuf,
}

impl Prime {
    pub fn new(home: &Path) -> Prime {
        Prime { sessions: home.join(".prime").join("agent").join("sessions") }
    }
}

/// What one session file says: where it ran and every turn in file order.
struct Recorded {
    cwd: String,
    turns: Vec<Turn>,
}

/// The one place that turns entries into turns, so every view numbers them alike.
fn recorded(path: &Path) -> Recorded {
    let mut cwd = String::new();
    let mut turns = Vec::new();
    let Ok(bytes) = std::fs::read(path) else { return Recorded { cwd, turns } };
    for line in text_lines(&bytes) {
        let Ok(entry) = serde_json::from_str::<Value>(&line) else { continue };
        let when = entry.get("timestamp").and_then(Value::as_str).and_then(parse_iso);
        let mut say = |role: &str, text: &str| {
            if !strip(text).is_empty() {
                turns.push(Turn { role: role.to_string(), text: text.to_string(), when });
            }
        };
        match entry.get("type").and_then(Value::as_str) {
            Some("session") => {
                if cwd.is_empty() {
                    cwd = entry.get("cwd").and_then(Value::as_str).unwrap_or("").to_string();
                }
            }
            Some("message") => {
                let message = entry.get("message");
                let role = message.and_then(|message| message.get("role")).and_then(Value::as_str);
                let blocks = message.and_then(|message| message.get("content")).and_then(Value::as_array);
                for block in blocks.into_iter().flatten() {
                    match (block.get("type").and_then(Value::as_str), role) {
                        (Some("text"), Some(role)) => {
                            let said_as = match role {
                                "user" => "user",
                                "assistant" => "assistant",
                                "toolResult" => "tool",
                                _ => continue,
                            };
                            say(said_as, block.get("text").and_then(Value::as_str).unwrap_or(""));
                        }
                        (Some("toolCall"), Some("assistant")) => say("command", &command_of(block)),
                        _ => {}
                    }
                }
            }
            Some("custom_message") => {
                let role = match entry.get("customType").and_then(Value::as_str) {
                    Some("agent_message") => "assistant",
                    Some("async_bash_completion") => "tool",
                    _ => "system",
                };
                say(role, entry.get("content").and_then(Value::as_str).unwrap_or(""));
            }
            Some("compaction") => say("summary", entry.get("summary").and_then(Value::as_str).unwrap_or("")),
            _ => {}
        }
    }
    Recorded { cwd, turns }
}

/// The code an `ipython` call runs; for a tool without code, its name and arguments.
fn command_of(block: &Value) -> String {
    let arguments = block.get("arguments");
    if let Some(code) = arguments.and_then(|arguments| arguments.get("code")).and_then(Value::as_str) {
        return code.to_string();
    }
    let name = block.get("name").and_then(Value::as_str).unwrap_or("");
    let arguments = arguments.map(Value::to_string).unwrap_or_default();
    format!("{name} {arguments}").trim().to_string()
}

fn modified(path: &Path) -> Option<NaiveDateTime> {
    std::fs::metadata(path).ok().and_then(|metadata| local_time_of_timestamp(python_mtime(&metadata)))
}

fn session_of(path: &Path, cwd: &str, matches: Vec<Match>) -> Session {
    let session_id = stem_of(path);
    let name = name_of(cwd);
    Session {
        source: NAME.into(),
        project: if name.is_empty() { cwd.to_string() } else { name },
        when: modified(path),
        resume: format!("prime-agent --resume {session_id}"),
        id: session_id,
        matches,
        path: path_text(path),
        ..Session::default()
    }
}

impl Prime {
    fn files(&self) -> Vec<PathBuf> {
        entries_named(&self.sessions, |name| name.ends_with(".jsonl"))
    }
}

impl Source for Prime {
    fn name(&self) -> &'static str {
        NAME
    }

    fn search(&self, pattern: &Pattern, project: Option<&str>) -> Result<Vec<Session>, SourceError> {
        let mut sessions = Vec::new();
        for path in self.files() {
            let session = recorded(&path);
            if !matches_project(&session.cwd, project) {
                continue;
            }
            let found: Vec<Match> = session
                .turns
                .iter()
                .filter_map(|turn| {
                    let range = pattern.find(&turn.text)?;
                    Some(Match { role: turn.role.clone(), snippet: snippet_for(&turn.text, range.start, range.end), when: turn.when })
                })
                .collect();
            if !found.is_empty() {
                sessions.push(session_of(&path, &session.cwd, found));
            }
        }
        Ok(sessions)
    }

    fn count(&self) -> Result<usize, SourceError> {
        Ok(self.files().len())
    }

    fn by_id(&self, session_id: &str) -> Result<Option<Session>, SourceError> {
        let Some(path) = self.files().into_iter().find(|path| stem_of(path) == session_id) else { return Ok(None) };
        Ok(Some(session_of(&path, &recorded(&path).cwd, Vec::new())))
    }

    fn transcript(&self, session: &Session) -> Result<Vec<(String, String)>, SourceError> {
        Ok(self.timed_transcript(session)?.into_iter().map(|turn| (turn.role, turn.text)).collect())
    }

    fn timed_transcript(&self, session: &Session) -> Result<Vec<Turn>, SourceError> {
        Ok(recorded(Path::new(&session.path)).turns)
    }
}
