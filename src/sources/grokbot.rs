//! Grok Bot desktop app: `~/.config/Grok Bot/sand-client-persistence/<base32 name>.blob`.
//!
//! Every file name is a key encoded in lowercase base32 without padding. A
//! conversation is the key `...account.<account>.transcript.replicas.<agent id>`:
//! one per agent, JSON `{"value": {"entries": [...]}}`. The agent's display
//! name lives in a sibling key, `...roster.last-roster`.
//!
//! The app keeps only the newest entries of each conversation on disk (about
//! 200); the rest stays on the Grok Bot server. A conversation whose first
//! entry is not seq 1 is flagged partial, so a "not found" there is not an absence.
//!
//! Messages one agent sends another arrive with `role: user` and `fromAgent`
//! set; they are labelled assistant so another agent's words never pass for
//! the user's. `GROK_BOT_HOME` overrides the root (default `~/.config/Grok Bot`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use chrono::NaiveDateTime;
use regex::Regex;
use serde_json::{Map, Value};

use super::Source;
use super::files::{entries_named, path_text, stem_of};
use crate::failure::SourceError;
use crate::json::{is_python_int, number_of, python_str, read_json, truthy};
use crate::pattern::Pattern;
use crate::session::{Match, Session, Turn, local_time_of_timestamp, matches_project, snippet_for};
use crate::text::strip;

pub const NAME: &str = "grokbot";

/// Python's `$` also matches before a final newline.
static TRANSCRIPT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\.transcript\.replicas\.([0-9a-f-]+)\n?\z").unwrap());
const ROSTER: &str = ".roster.last-roster";
pub const PARTIAL_NOTE: &str = "only the newest messages are on this machine; the older ones stay on the Grok Bot server";

pub struct GrokBot {
    pub store: PathBuf,
}

impl GrokBot {
    pub fn new(home: &Path) -> GrokBot {
        let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config"));
        let root = std::env::var_os("GROK_BOT_HOME").map(PathBuf::from).unwrap_or_else(|| config.join("Grok Bot"));
        GrokBot { store: root.join("sand-client-persistence") }
    }
}

/// Python's `base64.b32decode(name.upper() + padding).decode()`; "" where it raises.
fn key_of(path: &Path) -> String {
    let raw = stem_of(path).to_uppercase();
    let padding = (8 - raw.len() % 8) % 8;
    // The quanta Python accepts end in 0, 1, 3, 4 or 6 pad characters, which keep 5, 4, 3, 2 or 1 bytes.
    let kept_of_last = match padding {
        0 => 5,
        1 => 4,
        3 => 3,
        4 => 2,
        6 => 1,
        _ => return String::new(),
    };
    let mut bytes = Vec::with_capacity(raw.len() * 5 / 8 + 5);
    for quantum in raw.as_bytes().chunks(8) {
        let mut bits: u64 = 0;
        for at in 0..8 {
            let value = match quantum.get(at) {
                None => 0,
                Some(letter @ b'A'..=b'Z') => (letter - b'A') as u64,
                Some(digit @ b'2'..=b'7') => (digit - b'2' + 26) as u64,
                Some(_) => return String::new(),
            };
            bits = bits << 5 | value;
        }
        bytes.extend_from_slice(&bits.to_be_bytes()[3..]);
    }
    if !raw.is_empty() {
        bytes.truncate(bytes.len() - 5 + kept_of_last);
    }
    String::from_utf8(bytes).unwrap_or_default()
}

/// The `value` object of a blob, or None.
fn load(path: &Path) -> Option<Map<String, Value>> {
    match read_json(path)?.get("value") {
        Some(Value::Object(value)) => Some(value.clone()),
        _ => None,
    }
}

/// (role, text) for an entry a person would read as conversation, else None.
fn said(entry: &Value) -> Option<(&'static str, String)> {
    let non_blank = |text: Option<&Value>| text.and_then(Value::as_str).filter(|text| !strip(text).is_empty()).map(str::to_string);
    match entry.get("kind").and_then(Value::as_str) {
        Some("message") => {
            let text = non_blank(entry.get("content"))?;
            let typed_by_the_user = entry.get("role").and_then(Value::as_str) == Some("user") && !truthy(entry.get("fromAgent"));
            Some((if typed_by_the_user { "user" } else { "assistant" }, text))
        }
        Some("send-message") => {
            let message = entry.get("message")?;
            let text = match message.get("type").and_then(Value::as_str) {
                Some("text") => message.get("content"),
                Some("widget") => message.get("widget").and_then(|widget| widget.get("prompt")),
                _ => return None,
            };
            non_blank(text).map(|text| ("assistant", text))
        }
        _ => None,
    }
}

/// One transcript file: its turns, oldest first, when it was last written, and whether it is cut.
struct Conversation {
    turns: Vec<Turn>,
    when: Option<NaiveDateTime>,
    partial: bool,
}

fn conversation(path: &Path) -> Conversation {
    let value = load(path).unwrap_or_default();
    let mut entries: Vec<&Value> =
        value.get("entries").and_then(Value::as_array).map(|entries| entries.iter().filter(|entry| entry.is_object()).collect()).unwrap_or_default();
    let seq_of = |entry: &&Value| entry.get("seq").filter(|seq| truthy(Some(seq))).and_then(number_of).unwrap_or(0.0);
    entries.sort_by(|one, other| seq_of(one).total_cmp(&seq_of(other)));

    let turns = entries
        .iter()
        .filter_map(|entry| {
            let (role, text) = said(entry)?;
            let when = entry.get("timestampMs").and_then(number_of).and_then(|milliseconds| local_time_of_timestamp(milliseconds / 1000.0));
            Some(Turn { role: role.to_string(), text, when })
        })
        .collect();
    let latest = entries.iter().filter_map(|entry| entry.get("timestampMs").and_then(number_of)).reduce(f64::max);
    let when = latest.and_then(|milliseconds| local_time_of_timestamp(milliseconds / 1000.0));
    let first_seq = entries
        .iter()
        .filter_map(|entry| entry.get("seq").filter(|seq| is_python_int(seq)).and_then(number_of))
        .reduce(f64::min);
    Conversation { turns, when, partial: first_seq.is_some_and(|first| first > 1.0) }
}

impl GrokBot {
    fn blobs(&self) -> Vec<PathBuf> {
        entries_named(&self.store, |name| name.ends_with(".blob"))
    }

    /// (agent id, path) for every conversation kept on disk.
    fn transcripts(&self) -> Vec<(String, PathBuf)> {
        if !self.store.is_dir() {
            return Vec::new();
        }
        self.blobs()
            .into_iter()
            .filter_map(|path| TRANSCRIPT.captures(&key_of(&path)).map(|found| (found[1].to_string(), path.clone())))
            .collect()
    }

    /// Agent id -> its display name, from the first roster on disk.
    fn names(&self) -> HashMap<String, String> {
        for path in self.blobs() {
            if !key_of(&path).ends_with(ROSTER) {
                continue;
            }
            let rows = load(&path).and_then(|value| value.get("rows").cloned());
            let Some(Value::Array(rows)) = rows else { return HashMap::new() };
            return rows
                .iter()
                .filter_map(|row| {
                    let id = row.get("id")?.as_str()?;
                    let name = row.get("name").filter(|name| truthy(Some(name))).map(python_str).unwrap_or_default();
                    Some((id.to_string(), name))
                })
                .collect();
        }
        HashMap::new()
    }

    fn session(agent_id: &str, path: &Path, names: &HashMap<String, String>, conversation: &Conversation, matches: Vec<Match>) -> Session {
        let named = names.get(agent_id).filter(|name| !name.is_empty()).cloned();
        Session {
            source: NAME.into(),
            id: agent_id.into(),
            project: named.unwrap_or_else(|| format!("removed agent {}", agent_id.chars().take(8).collect::<String>())),
            when: conversation.when,
            matches,
            partial: conversation.partial,
            note: if conversation.partial { PARTIAL_NOTE.into() } else { String::new() },
            tag: if conversation.partial { "newest messages only".into() } else { String::new() },
            path: path_text(path),
            ..Session::default()
        }
    }
}

impl Source for GrokBot {
    fn name(&self) -> &'static str {
        NAME
    }

    fn search(&self, pattern: &Pattern, project: Option<&str>) -> Result<Vec<Session>, SourceError> {
        if !self.store.is_dir() {
            return Ok(Vec::new());
        }
        let names = self.names();
        let mut sessions = Vec::new();
        for (agent_id, path) in self.transcripts() {
            let conversation = conversation(&path);
            let found: Vec<Match> = conversation
                .turns
                .iter()
                .filter_map(|turn| {
                    let range = pattern.find(&turn.text)?;
                    Some(Match { role: turn.role.clone(), snippet: snippet_for(&turn.text, range.start, range.end), when: None })
                })
                .collect();
            if found.is_empty() {
                continue;
            }
            let session = GrokBot::session(&agent_id, &path, &names, &conversation, found);
            if matches_project(&session.project, project) {
                sessions.push(session);
            }
        }
        Ok(sessions)
    }

    fn count(&self) -> Result<usize, SourceError> {
        Ok(self.transcripts().len())
    }

    fn by_id(&self, session_id: &str) -> Result<Option<Session>, SourceError> {
        for (agent_id, path) in self.transcripts() {
            if agent_id == session_id {
                return Ok(Some(GrokBot::session(&agent_id, &path, &self.names(), &conversation(&path), Vec::new())));
            }
        }
        Ok(None)
    }

    fn transcript(&self, session: &Session) -> Result<Vec<(String, String)>, SourceError> {
        Ok(self.timed_transcript(session)?.into_iter().map(|turn| (turn.role, turn.text)).collect())
    }

    fn timed_transcript(&self, session: &Session) -> Result<Vec<Turn>, SourceError> {
        Ok(conversation(Path::new(&session.path)).turns)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_decode_as_python_decodes_them() {
        // base64.b32encode(b"ab.transcript").decode().rstrip("=").lower()
        assert_eq!(key_of(Path::new("/x/mfrc45dsmfxhgy3snfyhi.blob")), "ab.transcript");
        assert_eq!(key_of(Path::new("/x/not-base32!.blob")), "");
    }
}
