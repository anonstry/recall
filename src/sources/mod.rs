//! The agents whose histories recall reads. Adding one means a module and a line in `registry`.

pub mod claude;
pub mod codex;
pub mod cursor;
pub mod files;
pub mod gemini;
pub mod grok;
pub mod grokbot;
pub mod openbot;
pub mod opencode;
pub mod prime;
pub mod project_paths;

use std::path::Path;
use std::sync::Arc;

use crate::failure::SourceError;
use crate::hidden_models::HiddenModels;
use crate::pattern::Pattern;
use crate::session::{Session, Turn};

pub trait Source: Send + Sync {
    fn name(&self) -> &'static str;

    /// Every session with a turn the pattern matches, its matches in order.
    fn search(&self, pattern: &Pattern, project: Option<&str>) -> Result<Vec<Session>, SourceError>;

    /// The search with only the matches whose role `roles` lists (`--role`),
    /// none left meaning the session is gone; None keeps every role. A source
    /// that can skip the other roles before reading them overrides it.
    fn search_by_role(&self, pattern: &Pattern, project: Option<&str>, roles: Option<&[String]>) -> Result<Vec<Session>, SourceError> {
        let mut sessions = self.search(pattern, project)?;
        if let Some(roles) = roles {
            keep_roles(&mut sessions, roles);
        }
        Ok(sessions)
    }

    /// Sessions available; 0 when there is no local history.
    fn count(&self) -> Result<usize, SourceError>;

    /// The session with this id, for a source that keeps one addressable file per
    /// session. The others answer None, and `--session` passes them over.
    fn by_id(&self, _session_id: &str) -> Result<Option<Session>, SourceError> {
        Ok(None)
    }

    /// (role, text) for every turn of a session `by_id` found, oldest first.
    fn transcript(&self, _session: &Session) -> Result<Vec<(String, String)>, SourceError> {
        Ok(Vec::new())
    }

    /// The turns of a session `by_id` found, with when each was said where the
    /// source records it. Its order and numbering are the transcript's.
    fn timed_transcript(&self, session: &Session) -> Result<Vec<Turn>, SourceError> {
        Ok(self.transcript(session)?.into_iter().map(|(role, text)| Turn { role, text, when: None }).collect())
    }

    /// Build what a search could not finish inside its deadline: `--rebuild`.
    /// `report` hears each line of progress.
    fn rebuild(&self, _report: &mut dyn FnMut(&str)) -> Result<(), SourceError> {
        Ok(())
    }
}

/// The roles the sources give a match: `--role` takes these.
pub const ROLES: [&str; 6] = ["user", "assistant", "command", "tool", "system", "summary"];

/// Keep only the matches whose role is listed, and only the sessions left with one.
pub fn keep_roles(sessions: &mut Vec<Session>, roles: &[String]) {
    for session in sessions.iter_mut() {
        session.matches.retain(|found| roles.contains(&found.role));
    }
    sessions.retain(|session| !session.matches.is_empty());
}

/// Every source, in the order Python's REGISTRY lists them.
pub fn registry(home: &Path, cache_directory: &Path, hidden_models: HiddenModels) -> Vec<Arc<dyn Source>> {
    let cache = cache_directory.to_path_buf();
    vec![
        Arc::new(claude::Claude::new(home.join(".claude").join("projects"), cache.clone())),
        Arc::new(cursor::Cursor::new(home, cache.clone())),
        Arc::new(opencode::OpenCode::new(home, hidden_models.clone())),
        Arc::new(codex::Codex::new(home, cache)),
        Arc::new(gemini::Gemini::new(home)),
        Arc::new(grok::Grok::new(home)),
        Arc::new(grokbot::GrokBot::new(home)),
        Arc::new(prime::Prime::new(home)),
        Arc::new(openbot::OpenBot::new(home, hidden_models)),
    ]
}

/// Open another app's SQLite read-only, so it is safe while the app is running.
pub fn connect_read_only(database: &Path) -> rusqlite::Result<rusqlite::Connection> {
    let uri = format!("file:{}?mode=ro", crate::cache::uri_path(database));
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let connection = rusqlite::Connection::open_with_flags(uri, flags)?;
    connection.busy_timeout(crate::cache::BUSY_TIMEOUT)?;
    connection.execute_batch("PRAGMA query_only = ON;")?;
    Ok(connection)
}

/// Run the writes in one transaction, as Python's implicit BEGIN and commit() did.
pub fn in_one_commit(connection: &rusqlite::Connection, writes: impl FnOnce() -> rusqlite::Result<()>) -> rusqlite::Result<()> {
    connection.execute_batch("BEGIN")?;
    match writes() {
        Ok(()) => connection.execute_batch("COMMIT"),
        Err(error) => {
            let _ = connection.execute_batch("ROLLBACK");
            Err(error)
        }
    }
}
