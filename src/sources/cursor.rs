//! Cursor: one SQLite key-value store, `~/.config/Cursor/User/globalStorage/state.vscdb`.
//!
//! Rows `bubbleId:<composerId>:<bubbleId>` hold a message each (JSON: text,
//! type, createdAt). `composerData:<composerId>` holds conversation metadata;
//! its createdAt is reliable where the per-bubble one often is not.
//!
//! The store is 14 GB and the message rows alone are 3.7 GB of JSON, around
//! 60 MB of which is conversation text. We mirror just that text into a local
//! cache and sync the difference on every run. Cursor has no resume command,
//! so we surface the composerId instead.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::sync::LazyLock;

use regex::Regex;
use rusqlite::types::ValueRef;
use rusqlite::{Connection, OptionalExtension, params_from_iter};
use serde_json::Value;

use super::{Source, connect_read_only, in_one_commit};
use crate::cache;
use crate::failure::SourceError;
use crate::json::{equals_one, python_int, text_or_empty};
use crate::pattern::Pattern;
use crate::prefilter::like_clause;
use crate::session::{Match, Session, local_time_of_timestamp, matches_project, snippet_for};

pub const NAME: &str = "cursor";

/// Re-reading the source in one sequential scan beats N indexed lookups once N
/// gets big. Measured on Cursor: full scan ~25 s, lookups ~0.12 ms each.
const FULL_SCAN_THRESHOLD: usize = 20_000;

/// A first sync reads the whole 15 GB store and may outlast the deadline of a
/// search (72 s on a loaded machine, against 60). It commits each this many
/// bubbles, so the next search goes on from there instead of starting over.
const BUBBLES_PER_COMMIT: usize = 20_000;

/// A file changed this recently may change again within the same tick of the
/// file system's clock and keep its stamp, so it is not trusted yet: the next
/// search syncs again (the "racy git" problem).
const STAMP_SETTLE: Duration = Duration::from_secs(2);

/// Cursor never records a cwd; best effort is a path mentioned in the message.
static PROJECT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"/(?:Documents/work|Documents|dev|projects|repos)/([^/\s"']+)"#).unwrap());

pub struct Cursor {
    pub database: PathBuf,
    pub cache_directory: PathBuf,
}

impl Cursor {
    pub fn new(home: &std::path::Path, cache_directory: PathBuf) -> Cursor {
        let database = home.join(".config").join("Cursor").join("User").join("globalStorage").join("state.vscdb");
        Cursor { database, cache_directory }
    }
}

/// A bubble as the cache keeps it.
struct Bubble {
    key: String,
    composer: String,
    role: &'static str,
    text: String,
}

/// The cached row of a bubble, or None when the row is not a message.
fn bubble_row(key: &str, value: Option<&str>) -> Option<Bubble> {
    let bubble: Value = serde_json::from_str(value?).ok()?;
    if !bubble.is_object() {
        return None;
    }
    let composer = if key.matches(':').count() >= 2 { key.split(':').nth(1).unwrap_or(key) } else { key };
    let role = if equals_one(bubble.get("type")) { "user" } else { "assistant" };
    Some(Bubble { key: key.to_string(), composer: composer.to_string(), role, text: text_or_empty(bubble.get("text")).to_string() })
}

fn text_column(value: ValueRef) -> Option<String> {
    match value {
        ValueRef::Text(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
        _ => None,
    }
}

/// The text in the first column of every row; rows without text are passed over.
fn keys(connection: &Connection, sql: &str) -> rusqlite::Result<Vec<String>> {
    let mut statement = connection.prepare(sql)?;
    let mut rows = statement.query([])?;
    let mut keys = Vec::new();
    while let Some(row) = rows.next()? {
        if let Some(key) = text_column(row.get_ref(0)?) {
            keys.push(key);
        }
    }
    Ok(keys)
}

/// The keys only the store has (new) and only the cache has (gone), both sorted.
///
/// Both lists come sorted from their key index, so one pass in step finds the
/// difference without holding either list: listing keys hits the primary-key
/// index and never touches the 3.7 GB of values, the whole reason an
/// incremental sync is affordable. SQLite's BINARY order is the byte order
/// Rust compares in.
fn difference_of_keys(source: &Connection, cache: &Connection) -> rusqlite::Result<(Vec<String>, Vec<String>)> {
    let mut in_store = source.prepare("SELECT key FROM cursorDiskKV WHERE key LIKE 'bubbleId:%' ORDER BY key")?;
    let mut in_cache = cache.prepare("SELECT key FROM bubble ORDER BY key")?;
    let (mut store_rows, mut cache_rows) = (in_store.query([])?, in_cache.query([])?);
    let next_key = |rows: &mut rusqlite::Rows| -> rusqlite::Result<Option<Vec<u8>>> {
        while let Some(row) = rows.next()? {
            if let ValueRef::Text(key) = row.get_ref(0)? {
                return Ok(Some(key.to_vec()));
            }
        }
        Ok(None)
    };
    let (mut new, mut gone) = (Vec::new(), Vec::new());
    let (mut stored, mut cached) = (next_key(&mut store_rows)?, next_key(&mut cache_rows)?);
    loop {
        match (&stored, &cached) {
            (None, None) => break,
            (Some(key), None) => {
                new.push(String::from_utf8_lossy(key).into_owned());
                stored = next_key(&mut store_rows)?;
            }
            (None, Some(key)) => {
                gone.push(String::from_utf8_lossy(key).into_owned());
                cached = next_key(&mut cache_rows)?;
            }
            (Some(in_store), Some(in_cache)) => match in_store.cmp(in_cache) {
                std::cmp::Ordering::Less => {
                    new.push(String::from_utf8_lossy(in_store).into_owned());
                    stored = next_key(&mut store_rows)?;
                }
                std::cmp::Ordering::Greater => {
                    gone.push(String::from_utf8_lossy(in_cache).into_owned());
                    cached = next_key(&mut cache_rows)?;
                }
                std::cmp::Ordering::Equal => {
                    stored = next_key(&mut store_rows)?;
                    cached = next_key(&mut cache_rows)?;
                }
            },
        }
    }
    Ok((new, gone))
}

/// (file, modified in nanoseconds, size) of the store and of its write-ahead
/// log; a missing log has size -1. The `-shm` file is left out: readers change it.
fn stamps_of(database: &Path) -> Vec<(String, i64, i64)> {
    let write_ahead_log = PathBuf::from(format!("{}-wal", database.display()));
    [database.to_path_buf(), write_ahead_log]
        .iter()
        .map(|file| {
            let (modified, size) = match std::fs::metadata(file) {
                Ok(metadata) => {
                    let modified = metadata.modified().ok().and_then(|time| time.duration_since(UNIX_EPOCH).ok());
                    (modified.map_or(0, |time| time.as_nanos() as i64), metadata.len() as i64)
                }
                Err(_) => (0, -1),
            };
            (file.display().to_string(), modified, size)
        })
        .collect()
}

fn stored_stamps(cache: &Connection) -> Vec<(String, i64, i64)> {
    // An older cache opened read-only has no stamp table: then nothing is stored.
    let Ok(mut statement) = cache.prepare("SELECT file, modified_ns, size FROM stamp ORDER BY file") else { return Vec::new() };
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .and_then(|rows| rows.collect())
        .unwrap_or_default()
}

fn settled(stamps: &[(String, i64, i64)]) -> bool {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos() as i64;
    stamps.iter().all(|(_, modified, _)| now - modified > STAMP_SETTLE.as_nanos() as i64)
}

impl Cursor {
    /// Sync only when the store changed since the last sync.
    fn sync_if_changed(&self, cache: &Connection) -> Result<(), SourceError> {
        // Read before the sync, so that a write during it leaves a newer stamp.
        let mut stamps = stamps_of(&self.database);
        stamps.sort();
        if stamps == stored_stamps(cache) {
            return Ok(());
        }
        self.sync(cache)?;
        // After the sync's commit: lost, it costs one more sync, never a miss.
        // In the read-only overlay there may be no table to keep it in.
        let _ = in_one_commit(cache, || {
            cache.execute("DELETE FROM stamp", [])?;
            if settled(&stamps) {
                for (file, modified, size) in &stamps {
                    cache.execute("INSERT INTO stamp VALUES (?, ?, ?)", (file, modified, size))?;
                }
            }
            Ok(())
        });
        Ok(())
    }

    fn sync(&self, cache: &Connection) -> Result<(), SourceError> {
        let source = connect_read_only(&self.database)?;
        // The conversations are listed in another thread meanwhile.
        let (difference, live_conversations) = std::thread::scope(|scope| {
            let conversations = scope.spawn(|| -> Result<BTreeSet<String>, SourceError> {
                let source = connect_read_only(&self.database)?;
                Ok(keys(&source, "SELECT key FROM cursorDiskKV WHERE key LIKE 'composerData:%'")?
                    .into_iter()
                    .map(|key| key.split_once(':').map_or(String::new(), |(_, composer)| composer.to_string()))
                    .collect())
            });
            let difference = difference_of_keys(&source, cache);
            (difference, conversations.join().unwrap_or_else(|_| Err(SourceError::new("RuntimeError", "listing the store failed"))))
        });
        let (new, gone) = difference?;
        let live_conversations = live_conversations?;

        in_one_commit(cache, || {
            for key in &gone {
                cache.execute("DELETE FROM bubble WHERE key = ?", [key])?;
            }

            if !new.is_empty() {
                let mut insert = cache.prepare("INSERT OR REPLACE INTO bubble VALUES (?, ?, ?, ?)")?;
                let mut kept = 0;
                let mut keep = |bubble: Option<Bubble>| -> rusqlite::Result<()> {
                    if let Some(bubble) = bubble {
                        insert.execute((&bubble.key, &bubble.composer, bubble.role, &bubble.text))?;
                        kept += 1;
                        if kept % BUBBLES_PER_COMMIT == 0 {
                            cache.execute_batch("COMMIT; BEGIN")?; // what is read so far stays
                        }
                    }
                    Ok(())
                };
                // One sequential pass beats hundreds of thousands of seeks, but
                // only from an empty cache: a pass reads the whole store again
                // before it reaches what is missing, so a sync that was cut
                // would never get there. With rows already kept, the missing
                // ones are fetched one by one.
                let nothing_kept: bool = cache.query_row("SELECT NOT EXISTS (SELECT 1 FROM bubble)", [], |row| row.get(0))?;
                if nothing_kept && new.len() > FULL_SCAN_THRESHOLD {
                    let wanted: HashSet<&String> = new.iter().collect();
                    let mut statement = source.prepare("SELECT key, value FROM cursorDiskKV WHERE key LIKE 'bubbleId:%'")?;
                    let mut rows = statement.query([])?;
                    while let Some(row) = rows.next()? {
                        let Some(key) = text_column(row.get_ref(0)?) else { continue };
                        if wanted.contains(&key) {
                            keep(bubble_row(&key, text_column(row.get_ref(1)?).as_deref()))?;
                        }
                    }
                } else {
                    let mut value_of = source.prepare("SELECT value FROM cursorDiskKV WHERE key = ?")?;
                    for key in &new {
                        let value: Option<Option<String>> =
                            value_of.query_row([key], |row| Ok(text_column(row.get_ref(0)?))).optional()?;
                        if let Some(value) = value {
                            keep(bubble_row(key, value.as_deref()))?;
                        }
                    }
                }
            }

            // Conversation metadata: fetch only for composers we have not dated yet.
            let known_conversations: HashSet<String> = keys(cache, "SELECT composer FROM convo")?.into_iter().collect();
            let mut value_of = source.prepare("SELECT value FROM cursorDiskKV WHERE key = ?")?;
            for composer in live_conversations.iter().filter(|composer| !known_conversations.contains(*composer)) {
                let value: Option<Option<String>> = value_of
                    .query_row([format!("composerData:{composer}")], |row| Ok(text_column(row.get_ref(0)?)))
                    .optional()?;
                let created = value
                    .flatten()
                    .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                    .and_then(|data| data.get("createdAt").cloned())
                    .filter(|created| crate::json::truthy(Some(created)))
                    .and_then(|created| python_int(&created))
                    .unwrap_or(0);
                cache.execute("INSERT OR REPLACE INTO convo VALUES (?, ?)", (composer, created))?;
            }
            Ok(())
        })?;
        Ok(())
    }
}

impl Source for Cursor {
    fn name(&self) -> &'static str {
        NAME
    }

    fn search(&self, pattern: &Pattern, project: Option<&str>) -> Result<Vec<Session>, SourceError> {
        if !self.database.exists() {
            return Ok(Vec::new());
        }
        let cache = cache::open(&self.cache_directory, NAME)?;
        self.sync_if_changed(&cache)?;

        let (clause, params) = like_clause("b.text", pattern.source());
        let sql = format!(
            "
        SELECT b.key, b.composer, b.role, b.text, c.created
        FROM bubble b LEFT JOIN convo c ON c.composer = b.composer
        WHERE b.text != ''
    {clause}"
        );
        let mut sessions: Vec<Session> = Vec::new();
        let mut session_at: HashMap<String, usize> = HashMap::new();
        let mut statement = cache.prepare(&sql)?;
        let mut rows = statement.query(params_from_iter(params.iter()))?;
        while let Some(row) = rows.next()? {
            let text = text_column(row.get_ref(3)?).unwrap_or_default();
            let Some(found) = pattern.find(&text) else { continue };
            let composer: String = row.get(1)?;
            let at = match session_at.get(&composer) {
                Some(&at) => at,
                None => {
                    session_at.insert(composer.clone(), sessions.len());
                    let created: Option<i64> = row.get(4)?;
                    let when = created.filter(|created| *created != 0).and_then(|created| local_time_of_timestamp(created as f64 / 1000.0));
                    sessions.push(Session { source: NAME.into(), id: composer, when, ..Session::default() });
                    sessions.len() - 1
                }
            };
            let session = &mut sessions[at];
            session.matches.push(Match { role: row.get(2)?, snippet: snippet_for(&text, found.start, found.end), when: None });
            if session.project.is_empty()
                && let Some(path) = PROJECT.captures(&text)
            {
                session.project = path[1].to_string();
            }
        }
        Ok(sessions.into_iter().filter(|session| matches_project(&session.project, project)).collect())
    }

    /// The first sync after the cache was dropped, outside the deadline of a search.
    fn rebuild(&self, report: &mut dyn FnMut(&str)) -> Result<(), SourceError> {
        if !self.database.exists() {
            return Ok(());
        }
        let started = std::time::Instant::now();
        report(&format!("{NAME}: reading the store"));
        let cache = cache::open(&self.cache_directory, NAME)?;
        self.sync_if_changed(&cache)?;
        report(&format!("{NAME}: cache ready in {:.0}s", started.elapsed().as_secs_f64()));
        Ok(())
    }

    fn count(&self) -> Result<usize, SourceError> {
        if !self.database.exists() {
            return Ok(0);
        }
        let source = connect_read_only(&self.database)?;
        let count: i64 = source.query_row("SELECT COUNT(*) FROM cursorDiskKV WHERE key LIKE 'composerData:%'", [], |row| row.get(0))?;
        Ok(count as usize)
    }
}
