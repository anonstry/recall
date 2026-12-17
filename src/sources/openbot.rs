//! OpenBot desktop app: SQLite at `~/.config/OpenBot/openbot.db`, read directly.
//!
//! A session is a thread (`projection_threads`, one chat with one agent) or a
//! channel (`projection_channels`, a group chat). Both are small, so a search
//! reads every message of the sessions and lets the pattern decide; there is
//! no cache. The app's mailbox is not read. `OPENBOT_HOME` overrides the root
//! (default `~/.config/OpenBot`). The conversations of hidden models are left
//! out before their turns are read.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::Value;

use super::{Source, connect_read_only};
use crate::failure::SourceError;
use crate::hidden_models::HiddenModels;
use crate::pattern::Pattern;
use crate::session::{Match, Session, Turn, matches_project, parse_iso, snippet_for};
use crate::text::strip;

pub const NAME: &str = "openbot";

/// OpenBot is a desktop app, so a session has no command to resume it.
const OPEN_IT: &str = "open it in the OpenBot app";

/// What the app itself writes as the user's, not what the user typed.
const AUTOMATIC_USER_TYPES: [&str; 3] = ["routine", "agent_welcome", "channel_resume"];

/// Each agent with every provider and model OpenBot recorded for it: its settings, the provider
/// sessions of its threads, and its usage, which outlives a session that is gone.
const MODELS_OF_AGENTS_SQL: &str = "
    SELECT agent_id, COALESCE(json_extract(agent_json, '$.provider'), ''), COALESCE(model, '') FROM projection_agents
    UNION
    SELECT t.agent_id, COALESCE(s.provider, ''), COALESCE(s.model, '')
    FROM projection_provider_sessions s JOIN projection_threads t ON t.thread_id = s.thread_id
    UNION
    SELECT agent_id, COALESCE(provider, ''), COALESCE(model, '') FROM agent_usage_records
";

/// Each conversation with every agent in it: the one a thread belongs to, and those that wrote in it.
const AGENTS_OF_CONVERSATIONS_SQL: &str = "
    SELECT thread_id, agent_id FROM projection_threads
    UNION
    SELECT thread_id, json_extract(message_json, '$.senderAgentId') FROM projection_thread_messages
    WHERE json_extract(message_json, '$.senderAgentId') IS NOT NULL
    UNION
    SELECT channel_id, json_extract(message_json, '$.author.id') FROM projection_channel_messages
    WHERE json_extract(message_json, '$.author.id') IS NOT NULL
";

pub struct OpenBot {
    pub database: PathBuf,
    /// The models whose conversations this run leaves out.
    pub hidden_models: HiddenModels,
}

impl OpenBot {
    pub fn new(home: &Path, hidden_models: HiddenModels) -> OpenBot {
        let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config"));
        let root = std::env::var_os("OPENBOT_HOME").map(PathBuf::from).unwrap_or_else(|| config.join("OpenBot"));
        OpenBot { database: root.join("openbot.db"), hidden_models }
    }

    /// The ids of the conversations to leave out: those with an agent that ever used a hidden model.
    fn hidden_conversations(&self, connection: &Connection) -> rusqlite::Result<HashSet<String>> {
        if !self.hidden_models.hides_anything() {
            return Ok(HashSet::new());
        }
        let mut hidden_agents: HashSet<String> = HashSet::new();
        let mut models = connection.prepare(MODELS_OF_AGENTS_SQL)?;
        let mut rows = models.query([])?;
        while let Some(row) = rows.next()? {
            let (agent, provider, model): (String, String, String) = (row.get(0)?, row.get(1)?, row.get(2)?);
            if self.hidden_models.hides(&provider) || self.hidden_models.hides(&model) {
                hidden_agents.insert(agent);
            }
        }
        if hidden_agents.is_empty() {
            return Ok(HashSet::new());
        }
        let mut hidden = HashSet::new();
        let mut agents = connection.prepare(AGENTS_OF_CONVERSATIONS_SQL)?;
        let mut rows = agents.query([])?;
        while let Some(row) = rows.next()? {
            let (conversation, agent): (String, String) = (row.get(0)?, row.get(1)?);
            if hidden_agents.contains(&agent) {
                hidden.insert(conversation);
            }
        }
        Ok(hidden)
    }

    /// The conversations this run may show, without turns.
    fn visible_headers(&self, connection: &Connection) -> rusqlite::Result<Vec<(Kind, Session)>> {
        let hidden = self.hidden_conversations(connection)?;
        Ok(headers(connection)?.into_iter().filter(|(_, session)| !hidden.contains(&session.id)).collect())
    }
}

/// Which of the two kinds of conversation a session is.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Thread,
    Channel,
}

fn string_at<'a>(value: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut at = value;
    for key in path {
        at = at.get(key)?;
    }
    at.as_str().filter(|text| !text.is_empty())
}

fn session_of(id: String, project: String, when: Option<&str>, matches: Vec<Match>) -> Session {
    Session {
        source: NAME.into(),
        project: if project.is_empty() { id.clone() } else { project },
        when: when.and_then(parse_iso),
        resume: OPEN_IT.into(),
        id,
        matches,
        ..Session::default()
    }
}

/// Every thread and channel, without turns.
fn headers(connection: &Connection) -> rusqlite::Result<Vec<(Kind, Session)>> {
    let mut found = Vec::new();
    let mut threads = connection.prepare(
        "SELECT t.thread_id, t.updated_at, COALESCE(json_extract(a.agent_json, '$.name'), t.agent_id)
         FROM projection_threads t LEFT JOIN projection_agents a ON a.agent_id = t.agent_id",
    )?;
    let mut rows = threads.query([])?;
    while let Some(row) = rows.next()? {
        let (id, updated, project): (String, String, String) = (row.get(0)?, row.get(1)?, row.get(2)?);
        found.push((Kind::Thread, session_of(id, project, Some(&updated), Vec::new())));
    }
    let mut channels = connection.prepare(
        "SELECT c.channel_id, c.channel_json,
                (SELECT MAX(json_extract(m.message_json, '$.message.createdAt'))
                 FROM projection_channel_messages m WHERE m.channel_id = c.channel_id)
         FROM projection_channels c",
    )?;
    let mut rows = channels.query([])?;
    while let Some(row) = rows.next()? {
        let (id, json, newest): (String, String, Option<String>) = (row.get(0)?, row.get(1)?, row.get(2)?);
        let channel: Value = serde_json::from_str(&json).unwrap_or(Value::Null);
        let project = ["name", "title"].iter().find_map(|key| string_at(&channel, &[key])).unwrap_or("").to_string();
        found.push((Kind::Channel, session_of(id, project, newest.as_deref(), Vec::new())));
    }
    Ok(found)
}

/// The commands of a message's trace, in step order, each timed by its own start.
fn commands_of(message: &Value) -> Vec<Turn> {
    let steps = message.get("trace").and_then(|trace| trace.get("steps")).and_then(Value::as_array);
    steps
        .into_iter()
        .flatten()
        .filter(|step| step.get("kind").and_then(Value::as_str) == Some("tool"))
        .filter_map(|step| {
            let command = string_at(step, &["command"])?;
            let when = string_at(step, &["startedAt"]).and_then(parse_iso);
            Some(Turn { role: "command".into(), text: command.to_string(), when })
        })
        .collect()
}

/// A message's text turn, when it has text, then its commands.
fn turns_of_message(role: &str, message: &Value) -> Vec<Turn> {
    let mut turns = Vec::new();
    let text = message.get("text").and_then(Value::as_str).unwrap_or("");
    if !strip(text).is_empty() {
        let when = string_at(message, &["createdAt"]).and_then(parse_iso);
        turns.push(Turn { role: role.into(), text: text.to_string(), when });
    }
    turns.extend(commands_of(message));
    turns
}

fn thread_role(author: &str, item_type: &str) -> &'static str {
    match author {
        "user" if AUTOMATIC_USER_TYPES.contains(&item_type) => "system",
        "user" => "user",
        "assistant" | "agent" => "assistant",
        _ => "system",
    }
}

/// The one place that turns a thread into turns, so every view numbers them alike.
fn thread_turns(connection: &Connection, thread_id: &str) -> rusqlite::Result<Vec<Turn>> {
    let mut statement = connection.prepare(
        "SELECT author, COALESCE(item_type, ''), message_json FROM projection_thread_messages WHERE thread_id = ? ORDER BY ordinal",
    )?;
    let mut rows = statement.query([thread_id])?;
    let mut turns = Vec::new();
    while let Some(row) = rows.next()? {
        let (author, item_type, json): (String, String, String) = (row.get(0)?, row.get(1)?, row.get(2)?);
        let Ok(message) = serde_json::from_str::<Value>(&json) else { continue };
        turns.extend(turns_of_message(thread_role(&author, &item_type), &message));
    }
    Ok(turns)
}

/// The one place that turns a channel into turns; a superseded message is skipped.
fn channel_turns(connection: &Connection, channel_id: &str) -> rusqlite::Result<Vec<Turn>> {
    let mut statement = connection.prepare(
        "SELECT message_json FROM projection_channel_messages
         WHERE channel_id = ? AND COALESCE(json_extract(message_json, '$.superseded'), 0) = 0
         ORDER BY sequence",
    )?;
    let mut rows = statement.query([channel_id])?;
    let mut turns = Vec::new();
    while let Some(row) = rows.next()? {
        let json: String = row.get(0)?;
        let Ok(row) = serde_json::from_str::<Value>(&json) else { continue };
        let role = if string_at(&row, &["author", "kind"]) == Some("member") { "user" } else { "assistant" };
        if let Some(message) = row.get("message") {
            turns.extend(turns_of_message(role, message));
        }
    }
    Ok(turns)
}

fn turns_of(connection: &Connection, kind: Kind, id: &str) -> rusqlite::Result<Vec<Turn>> {
    match kind {
        Kind::Thread => thread_turns(connection, id),
        Kind::Channel => channel_turns(connection, id),
    }
}

impl Source for OpenBot {
    fn name(&self) -> &'static str {
        NAME
    }

    fn search(&self, pattern: &Pattern, project: Option<&str>) -> Result<Vec<Session>, SourceError> {
        if !self.database.exists() {
            return Ok(Vec::new());
        }
        let connection = connect_read_only(&self.database)?;
        let mut sessions = Vec::new();
        for (kind, mut session) in self.visible_headers(&connection)? {
            if !matches_project(&session.project, project) {
                continue;
            }
            session.matches = turns_of(&connection, kind, &session.id)?
                .into_iter()
                .filter_map(|turn| {
                    let found = pattern.find(&turn.text)?;
                    Some(Match { role: turn.role, snippet: snippet_for(&turn.text, found.start, found.end), when: turn.when })
                })
                .collect();
            if !session.matches.is_empty() {
                sessions.push(session);
            }
        }
        Ok(sessions)
    }

    fn count(&self) -> Result<usize, SourceError> {
        if !self.database.exists() {
            return Ok(0);
        }
        let connection = connect_read_only(&self.database)?;
        Ok(self.visible_headers(&connection)?.len())
    }

    /// Every session sits in one database, so it has no path: its turns are read from there.
    fn by_id(&self, session_id: &str) -> Result<Option<Session>, SourceError> {
        if !self.database.exists() {
            return Ok(None);
        }
        let connection = connect_read_only(&self.database)?;
        let found = headers(&connection)?.into_iter().map(|(_, session)| session).find(|session| session.id == session_id);
        if found.is_some() && self.hidden_conversations(&connection)?.contains(session_id) {
            return Err(self.hidden_models.refusal(session_id));
        }
        Ok(found)
    }

    fn transcript(&self, session: &Session) -> Result<Vec<(String, String)>, SourceError> {
        Ok(self.timed_transcript(session)?.into_iter().map(|turn| (turn.role, turn.text)).collect())
    }

    fn timed_transcript(&self, session: &Session) -> Result<Vec<Turn>, SourceError> {
        let connection = connect_read_only(&self.database)?;
        let is_thread: bool = connection.query_row("SELECT EXISTS(SELECT 1 FROM projection_threads WHERE thread_id = ?)", [&session.id], |row| row.get(0))?;
        let kind = if is_thread { Kind::Thread } else { Kind::Channel };
        Ok(turns_of(&connection, kind, &session.id)?)
    }
}
