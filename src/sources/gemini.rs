//! Gemini CLI: `~/.gemini/tmp/<sha256 of project root>/`.
//!
//! Two very different files live there:
//!
//!   logs.json              every prompt YOU typed. The model's replies are never
//!                          written (MessageSenderType has a single value, USER),
//!                          so these sessions are flagged partial.
//!   checkpoint-<tag>.json  the full conversation, but only when you ran
//!                          `/chat save <tag>`. Complete, so not flagged.
//!
//! The directory name is a one-way hash of the project path; `project_paths`
//! maps it back using the cwds the other agents recorded.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde_json::Value;

use super::Source;
use super::files::{entries_named, name_of_file, named_like, python_mtime, stem_of};
use super::project_paths::ProjectRoots;
use crate::failure::SourceError;
use crate::json::{python_str, read_json, text_or_empty, truthy};
use crate::pattern::Pattern;
use crate::session::{Match, Session, local_time_of_timestamp, matches_project, name_of, parse_iso, snippet_for};

pub const NAME: &str = "gemini";

pub struct Gemini {
    pub temporary: PathBuf,
    pub roots: ProjectRoots,
    /// sha256 of a path -> the path, built once, when first needed.
    pub paths_by_hash: OnceLock<HashMap<String, String>>,
}

impl Gemini {
    pub fn new(home: &Path) -> Gemini {
        Gemini { temporary: home.join(".gemini").join("tmp"), roots: ProjectRoots::new(home), paths_by_hash: OnceLock::new() }
    }

    fn project_of(&self, project_directory: &Path) -> String {
        let name = name_of_file(project_directory);
        match self.paths_by_hash.get_or_init(|| self.roots.hash_to_path()).get(&name) {
            Some(path) => name_of(path),
            None => format!("unknown ({}…)", name.chars().take(8).collect::<String>()),
        }
    }
}

fn from_logs(project_directory: &Path, project: &str, pattern: &Pattern) -> Vec<Session> {
    let logs = project_directory.join("logs.json");
    if !logs.exists() {
        return Vec::new();
    }
    let Some(Value::Array(entries)) = read_json(&logs) else { return Vec::new() };

    let mut sessions: Vec<Session> = Vec::new();
    for entry in entries.iter().filter(|entry| entry.is_object()) {
        let text = text_or_empty(entry.get("message"));
        let Some(found) = pattern.find(text) else { continue };
        let session_id =
            if truthy(entry.get("sessionId")) { python_str(&entry["sessionId"]) } else { name_of_file(project_directory) };
        let at = match sessions.iter().position(|session| session.id == session_id) {
            Some(at) => at,
            None => {
                sessions.push(Session { source: NAME.into(), id: session_id, project: project.into(), partial: true, tag: "user prompts only".into(), ..Session::default() });
                sessions.len() - 1
            }
        };
        let session = &mut sessions[at];
        session.matches.push(Match { role: "user".into(), snippet: snippet_for(text, found.start, found.end), when: None });
        let when = if truthy(entry.get("timestamp")) { parse_iso(&python_str(&entry["timestamp"])) } else { None };
        if let Some(when) = when
            && session.when.is_none_or(|known| when > known)
        {
            session.when = Some(when);
        }
    }
    sessions
}

fn from_checkpoints(project_directory: &Path, project: &str, pattern: &Pattern) -> Vec<Session> {
    let mut files = entries_named(project_directory, |name| named_like(name, "checkpoint-", ".json"));
    files.extend(entries_named(&project_directory.join("checkpoints"), |name| named_like(name, "checkpoint-", ".json")));

    let mut sessions = Vec::new();
    for file in files {
        let Some(data) = read_json(&file) else { continue };
        let history = if data.is_object() { data.get("history").cloned().unwrap_or(Value::Null) } else { data };
        let Value::Array(history) = history else { continue };

        let stem = stem_of(&file);
        let tag = stem.strip_prefix("checkpoint-").unwrap_or(&stem);
        let mut found = Vec::new();
        for turn in history.iter().filter(|turn| turn.is_object()) {
            let parts: Vec<&str> = turn
                .get("parts")
                .and_then(Value::as_array)
                .map(|parts| parts.iter().filter(|part| part.is_object()).map(|part| text_or_empty(part.get("text"))).collect())
                .unwrap_or_default();
            let text = parts.join("\n");
            if let Some(range) = pattern.find(&text) {
                let role = if turn.get("role").and_then(Value::as_str) == Some("user") { "user" } else { "assistant" };
                found.push(Match { role: role.into(), snippet: snippet_for(&text, range.start, range.end), when: None });
            }
        }
        if !found.is_empty() {
            let when = std::fs::metadata(&file).ok().and_then(|metadata| local_time_of_timestamp(python_mtime(&metadata)));
            sessions.push(Session {
                source: NAME.into(),
                id: format!("{tag} (saved chat)"),
                project: project.into(),
                when,
                resume: format!("gemini, then /chat resume {tag}"),
                matches: found,
                ..Session::default()
            });
        }
    }
    sessions
}

impl Gemini {
    fn project_directories(&self) -> Result<Vec<PathBuf>, SourceError> {
        Ok(std::fs::read_dir(&self.temporary)?.filter_map(Result::ok).map(|entry| entry.path()).filter(|path| path.is_dir()).collect())
    }
}

impl Source for Gemini {
    fn name(&self) -> &'static str {
        NAME
    }

    fn search(&self, pattern: &Pattern, project: Option<&str>) -> Result<Vec<Session>, SourceError> {
        if !self.temporary.is_dir() {
            return Ok(Vec::new());
        }
        let mut sessions = Vec::new();
        for project_directory in self.project_directories()? {
            let name = self.project_of(&project_directory);
            if !matches_project(&name, project) {
                continue;
            }
            sessions.extend(from_logs(&project_directory, &name, pattern));
            sessions.extend(from_checkpoints(&project_directory, &name, pattern));
        }
        Ok(sessions)
    }

    fn count(&self) -> Result<usize, SourceError> {
        if !self.temporary.is_dir() {
            return Ok(0);
        }
        Ok(self.project_directories()?.iter().filter(|directory| directory.join("logs.json").exists()).count())
    }
}
