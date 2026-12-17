//! OpenCode: SQLite at `~/.local/share/opencode/opencode.db` (part/message/session).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rusqlite::params_from_iter;
use rusqlite::types::{Value as SqlValue, ValueRef};

use super::{Source, connect_read_only};
use crate::failure::SourceError;
use crate::hidden_models::HiddenModels;
use crate::pattern::Pattern;
use crate::prefilter::like_clause;
use crate::session::{Match, Session, Turn, local_time_of_timestamp, name_of, snippet_for};

pub const NAME: &str = "opencode";

const ROWS_SQL: &str = "
    SELECT s.id AS session_id, s.title, s.directory, s.time_created,
           json_extract(m.data, '$.role')  AS role,
           json_extract(p.data, '$.text')  AS text
    FROM part p
    JOIN message m ON m.id = p.message_id
    JOIN session s ON s.id = p.session_id
    WHERE json_extract(p.data, '$.type') = 'text'
      AND json_extract(p.data, '$.text') IS NOT NULL
";

/// One session's text parts, oldest first: the order and the numbers of its turns.
const TURNS_SQL: &str = "
    SELECT json_extract(m.data, '$.role'), json_extract(p.data, '$.text'), p.time_created
    FROM part p
    JOIN message m ON m.id = p.message_id
    WHERE p.session_id = ?
      AND json_extract(p.data, '$.type') = 'text'
      AND json_extract(p.data, '$.text') IS NOT NULL
    ORDER BY p.time_created, p.id
";

pub struct OpenCode {
    pub database: PathBuf,
    /// The models whose sessions this run leaves out.
    hidden_models: HiddenModels,
}

impl OpenCode {
    pub fn new(home: &Path, hidden_models: HiddenModels) -> OpenCode {
        OpenCode { database: home.join(".local").join("share").join("opencode").join("opencode.db"), hidden_models }
    }

    /// SQL that keeps out the sessions (aliased `s`) with a message of a hidden model, and its
    /// parameters. The four fields are where OpenCode records the model of a message; no other
    /// field is read, since a summary can contain the name without being the model. Empty when
    /// nothing is hidden, so the query is then the plain one. The subquery does not depend on
    /// the row, so SQLite reads the messages once per query, not once per matching part; the
    /// NULL check keeps one message with no session from emptying `NOT IN`.
    fn leave_out_hidden_sessions(&self) -> (String, Vec<SqlValue>) {
        if !self.hidden_models.hides_anything() {
            return (String::new(), Vec::new());
        }
        let mut params = Vec::new();
        let mut names_found = Vec::new();
        for name in self.hidden_models.names() {
            for field in MODEL_FIELDS {
                names_found.push(format!("instr(lower(json_extract(hm.data, '{field}')), ?) > 0"));
                params.push(SqlValue::Text(name.clone()));
            }
        }
        let clause = format!(
            " AND s.id NOT IN (SELECT hm.session_id FROM message hm WHERE hm.session_id IS NOT NULL AND ({}))",
            names_found.join(" OR ")
        );
        (clause, params)
    }

    /// Whether the session is one `leave_out_hidden_sessions` would leave out.
    fn is_hidden(&self, connection: &rusqlite::Connection, session_id: &str) -> Result<bool, SourceError> {
        let (hidden_clause, hidden_params) = self.leave_out_hidden_sessions();
        if hidden_clause.is_empty() {
            return Ok(false);
        }
        let sql = format!("SELECT COUNT(*) FROM session s WHERE s.id = ?{hidden_clause}");
        let mut params = vec![SqlValue::Text(session_id.to_string())];
        params.extend(hidden_params);
        let visible: i64 = connection.query_row(&sql, params_from_iter(params.iter()), |row| row.get(0))?;
        Ok(visible == 0)
    }
}

/// Where OpenCode keeps the model: an assistant message has the first two, a user message the last two.
const MODEL_FIELDS: [&str; 4] = ["$.providerID", "$.modelID", "$.model.providerID", "$.model.modelID"];

fn text_column(value: ValueRef) -> String {
    match value {
        ValueRef::Text(bytes) => String::from_utf8_lossy(bytes).into_owned(),
        _ => String::new(),
    }
}

/// Python's `time_created / 1000` of an integer or a real.
fn seconds_of(value: ValueRef) -> Option<f64> {
    match value {
        ValueRef::Integer(milliseconds) => Some(milliseconds as f64 / 1000.0),
        ValueRef::Real(milliseconds) => Some(milliseconds / 1000.0),
        _ => None,
    }
}

/// OpenCode records who wrote a message; anything but the user's is the agent's.
fn role_of(recorded: &str) -> &'static str {
    if recorded == "user" { "user" } else { "assistant" }
}

fn session_of(session_id: &str, directory: String, created: Option<f64>) -> Session {
    let name = name_of(&directory);
    Session {
        source: NAME.into(),
        project: if name.is_empty() { directory } else { name },
        when: created.and_then(local_time_of_timestamp),
        resume: format!("opencode -s {session_id}"),
        id: session_id.to_string(),
        ..Session::default()
    }
}

impl Source for OpenCode {
    fn name(&self) -> &'static str {
        NAME
    }

    fn search(&self, pattern: &Pattern, project: Option<&str>) -> Result<Vec<Session>, SourceError> {
        if !self.database.exists() {
            return Ok(Vec::new());
        }

        // Push the literals down to SQLite so it never hands us the whole table.
        let (clause, params) = like_clause("json_extract(p.data, '$.text')", pattern.source());
        let mut params: Vec<SqlValue> = params.into_iter().map(SqlValue::Text).collect();
        let mut sql = format!("{ROWS_SQL}{clause}");
        if let Some(project) = project.filter(|project| !project.is_empty()) {
            sql += " AND instr(lower(s.directory), lower(?)) > 0";
            params.push(SqlValue::Text(project.to_string()));
        }
        let (hidden_clause, hidden_params) = self.leave_out_hidden_sessions();
        sql += &hidden_clause;
        params.extend(hidden_params);
        sql += " ORDER BY p.time_created DESC";

        let connection = connect_read_only(&self.database)?;
        let mut sessions: Vec<Session> = Vec::new();
        let mut position_of: HashMap<String, usize> = HashMap::new();
        let mut statement = connection.prepare(&sql)?;
        let mut rows = statement.query(params_from_iter(params.iter()))?;
        while let Some(row) = rows.next()? {
            let text = text_column(row.get_ref(5)?);
            let Some(found) = pattern.find(&text) else { continue };
            let session_id = text_column(row.get_ref(0)?);
            let at = match position_of.get(&session_id) {
                Some(at) => *at,
                None => {
                    sessions.push(session_of(&session_id, text_column(row.get_ref(2)?), seconds_of(row.get_ref(3)?)));
                    position_of.insert(session_id, sessions.len() - 1);
                    sessions.len() - 1
                }
            };
            let role = role_of(&text_column(row.get_ref(4)?));
            sessions[at].matches.push(Match { role: role.into(), snippet: snippet_for(&text, found.start, found.end), when: None });
        }
        Ok(sessions)
    }

    /// OpenCode keeps every session in one database, not a file each, so the
    /// session has no path: its turns are read from the database.
    fn by_id(&self, session_id: &str) -> Result<Option<Session>, SourceError> {
        if !self.database.exists() {
            return Ok(None);
        }
        let connection = connect_read_only(&self.database)?;
        let mut statement = connection.prepare("SELECT directory, time_created FROM session WHERE id = ?")?;
        let mut rows = statement.query([session_id])?;
        let Some(row) = rows.next()? else { return Ok(None) };
        if self.is_hidden(&connection, session_id)? {
            return Err(self.hidden_models.refusal(session_id));
        }
        Ok(Some(session_of(session_id, text_column(row.get_ref(0)?), seconds_of(row.get_ref(1)?))))
    }

    fn transcript(&self, session: &Session) -> Result<Vec<(String, String)>, SourceError> {
        Ok(self.timed_transcript(session)?.into_iter().map(|turn| (turn.role, turn.text)).collect())
    }

    fn timed_transcript(&self, session: &Session) -> Result<Vec<Turn>, SourceError> {
        let connection = connect_read_only(&self.database)?;
        let mut statement = connection.prepare(TURNS_SQL)?;
        let mut rows = statement.query([&session.id])?;
        let mut turns = Vec::new();
        while let Some(row) = rows.next()? {
            turns.push(Turn {
                role: role_of(&text_column(row.get_ref(0)?)).into(),
                text: text_column(row.get_ref(1)?),
                when: seconds_of(row.get_ref(2)?).and_then(local_time_of_timestamp),
            });
        }
        Ok(turns)
    }

    fn count(&self) -> Result<usize, SourceError> {
        if !self.database.exists() {
            return Ok(0);
        }
        let connection = connect_read_only(&self.database)?;
        let (hidden_clause, hidden_params) = self.leave_out_hidden_sessions();
        let sql = format!("SELECT COUNT(*) FROM session s WHERE 1 = 1{hidden_clause}");
        let count: i64 = connection.query_row(&sql, params_from_iter(hidden_params.iter()), |row| row.get(0))?;
        Ok(count as usize)
    }
}
