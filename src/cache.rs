//! Local text cache, so a search reads megabytes instead of gigabytes.
//!
//! Cursor's message table is 3.7 GB of JSON wrapping 60 MB of actual
//! conversation; Claude's is gigabytes of JSONL wrapping far less text. Every
//! query used to read all of it. We keep the extracted text in
//! `~/.cache/recall/<source>.db` and re-sync only what changed, so results are
//! never stale.
//!
//! Each source gets its own file: the sources run in parallel and would
//! otherwise contend on one SQLite writer.
//!
//! A sandbox that may read the cache but not write to it (Codex Desktop's)
//! still gets fresh results: the stored cache is opened immutable and the
//! sync's writes land in an in-memory overlay that dies with the connection.
//!
//! Claude's cache also keeps a trigram index of its text (`TextIndex`), because
//! a LIKE over all of it costs 1 to 3 s on every search.
//!
//! The schema, the index, its mark and its triggers are the Python version's,
//! statement for statement, so a cache it wrote is read as it is.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags, OptionalExtension};

use crate::failure::SourceError;
use crate::prefilter::{like_clause, like_prefilters, match_expression};

/// Bump when a schema below changes, or what a source stores in it; the cache
/// is then rebuilt from scratch.
pub const SCHEMA_VERSION: i64 = 5;

/// How long a connection waits for another one's write lock, as Python's `timeout=30`.
pub const BUSY_TIMEOUT: Duration = Duration::from_secs(30);

/// Where the caches live: `RECALL_CACHE_DIR`, or `~/.cache/recall`.
pub fn default_directory() -> PathBuf {
    match std::env::var_os("RECALL_CACHE_DIR") {
        Some(directory) if !directory.is_empty() => PathBuf::from(directory),
        _ => home_directory().join(".cache").join("recall"),
    }
}

pub fn home_directory() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

const SCHEMAS: [(&str, &str); 3] = [
    (
        "cursor",
        "
        CREATE TABLE IF NOT EXISTS bubble (
            key      TEXT PRIMARY KEY,
            composer TEXT NOT NULL,
            role     TEXT NOT NULL,
            text     TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS convo (
            composer TEXT PRIMARY KEY,
            created  INTEGER
        );
        CREATE INDEX IF NOT EXISTS bubble_composer ON bubble(composer);
        CREATE TABLE IF NOT EXISTS stamp (
            file        TEXT PRIMARY KEY,
            modified_ns INTEGER NOT NULL,
            size        INTEGER NOT NULL
        );
    ",
    ),
    (
        "claude",
        "
        CREATE TABLE IF NOT EXISTS file (
            path    TEXT PRIMARY KEY,
            mtime   REAL NOT NULL,
            size    INTEGER NOT NULL,
            project TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS msg (
            path    TEXT NOT NULL,
            seq     INTEGER NOT NULL,
            role    TEXT NOT NULL,
            text    TEXT NOT NULL,
            said_at TEXT
        );
        CREATE INDEX IF NOT EXISTS msg_path ON msg(path);
    ",
    ),
    (
        "codex",
        "
        CREATE TABLE IF NOT EXISTS file (
            path       TEXT PRIMARY KEY,
            mtime      REAL NOT NULL,
            size       INTEGER NOT NULL,
            session_id TEXT NOT NULL,
            cwd        TEXT NOT NULL,
            started    TEXT
        );
        CREATE TABLE IF NOT EXISTS msg (
            path TEXT NOT NULL,
            seq  INTEGER NOT NULL,
            role TEXT NOT NULL,
            text TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS msg_path ON msg(path);
    ",
    ),
];

fn schema_of(source: &str) -> &'static str {
    SCHEMAS.iter().find(|(name, _)| *name == source).map(|(_, schema)| *schema).expect("every cached source has a schema")
}

/// The big text tables are overlaid, not copied: a view shows the stored rows
/// minus the keys the sync deleted or rewrote, plus the rows it inserted. The
/// value is the key column and whether it is unique. Every other table is small
/// enough to copy into a temp table of the same name, which shadows the stored one.
fn overlaid_key(table: &str) -> Option<(&'static str, bool)> {
    match table {
        "msg" => Some(("path", false)),
        "bubble" => Some(("key", true)),
        _ => None,
    }
}

/// Only Claude's cache is big enough to need an index: Cursor's and Codex's are
/// 0.2 and 0.06 GB and answer in about a second. Another source adopts it here.
pub fn text_index_of(source: &str) -> Option<TextIndex> {
    (source == "claude").then_some(TextIndex::CLAUDE)
}

/// Open (creating if needed) the cache for one source, schema applied.
pub fn open(directory: &Path, source: &str) -> Result<Connection, SourceError> {
    let path = directory.join(format!("{source}.db"));
    match open_writable(directory, &path, source) {
        Ok(connection) => Ok(connection),
        Err(error) if error.falls_back_to_read_only() => open_read_only(&path, source),
        Err(error) => Err(error),
    }
}

fn connect(path: &Path) -> rusqlite::Result<Connection> {
    let connection = Connection::open(path)?;
    connection.busy_timeout(BUSY_TIMEOUT)?;
    Ok(connection)
}

fn use_write_ahead_log(connection: &Connection) -> rusqlite::Result<()> {
    connection.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))
}

fn open_writable(directory: &Path, path: &Path, source: &str) -> Result<Connection, SourceError> {
    std::fs::create_dir_all(directory)?;
    let mut connection = connect(path)?;
    use_write_ahead_log(&connection)?;
    connection.execute_batch("PRAGMA synchronous = NORMAL;")?;

    let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version != SCHEMA_VERSION {
        drop(connection);
        // A stale layout is not worth migrating.
        if let Err(error) = std::fs::remove_file(path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(error.into());
        }
        connection = connect(path)?;
        use_write_ahead_log(&connection)?;
        connection.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION};"))?;
    }

    connection.execute_batch(schema_of(source))?;
    if let Some(index) = text_index_of(source) {
        index.create(&connection)?;
    }
    // SQLite may open a read-only file without complaint; taking the write lock tells.
    connection.execute_batch("BEGIN IMMEDIATE; COMMIT;")?;
    Ok(connection)
}

/// The stored cache, immutable, under an in-memory layer the sync writes to.
fn open_read_only(path: &Path, source: &str) -> Result<Connection, SourceError> {
    if path.exists() {
        let uri = format!("file:{}?mode=ro&immutable=1", uri_path(path));
        let connection = Connection::open_with_flags(
            uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version == SCHEMA_VERSION {
            overlay(&connection)?;
            return Ok(connection);
        }
    }

    // Nothing usable on disk: build the whole cache in memory, as slow as --rebuild.
    let connection = Connection::open_in_memory()?;
    connection.execute_batch(schema_of(source))?;
    Ok(connection)
}

/// A path as the path part of an SQLite URI.
pub fn uri_path(path: &Path) -> String {
    let mut escaped = String::new();
    for byte in path.to_string_lossy().bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            escaped.push(byte as char);
        } else {
            escaped.push_str(&format!("%{byte:02X}"));
        }
    }
    escaped
}

/// Open the stored file of a cache read-only, for a search thread of its own.
pub fn open_for_reading(database_file: &str) -> rusqlite::Result<Connection> {
    let uri = format!("file:{}?mode=ro", uri_path(Path::new(database_file)));
    let connection = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(BUSY_TIMEOUT)?;
    Ok(connection)
}

/// Shadow each stored table with a writable temp one, or a view for the big ones.
///
/// The text index is left out, with its shadow tables and its mark: the overlay
/// never uses it (`TextIndex::applies_to`), and copying it would put 4 GB in memory.
fn overlay(connection: &Connection) -> rusqlite::Result<()> {
    connection.execute_batch("PRAGMA temp_store = MEMORY")?;
    let tables: Vec<(String, String)> = connection
        .prepare(
            "
        SELECT m.name, m.sql FROM main.sqlite_master m
        JOIN pragma_table_list t ON t.schema = 'main' AND t.name = m.name
        WHERE m.type = 'table' AND t.type = 'table' AND m.name NOT LIKE 'sqlite\\_%' ESCAPE '\\'
    ",
        )?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    for (table, create) in tables {
        if table == INDEX_MARK {
            continue;
        }
        let Some((key, unique)) = overlaid_key(&table) else {
            connection.execute_batch(&create.replacen("CREATE TABLE", "CREATE TEMP TABLE", 1))?;
            connection.execute_batch(&format!("INSERT INTO temp.{table} SELECT * FROM main.{table}"))?;
            continue;
        };

        let columns: Vec<String> = connection
            .prepare(&format!("PRAGMA main.table_info({table})"))?
            .query_map([], |row| row.get(1))?
            .collect::<Result<_, _>>()?;
        // A unique key is replaced by an insert. A shared one (a session's path)
        // only gains a row: the sync appends the new turns of a session, and
        // deletes first when it reads a session again from the start.
        let replace_stored = if unique {
            format!(
                "
            INSERT OR IGNORE INTO {table}_gone VALUES (new.{key});
            DELETE FROM {table}_new WHERE {key} = new.{key};
        "
            )
        } else {
            String::new()
        };
        let new_values: Vec<String> = columns.iter().map(|column| format!("new.{column}")).collect();
        let new_values = new_values.join(", ");
        connection.execute_batch(&format!(
            "
            CREATE TEMP TABLE {table}_new AS SELECT * FROM main.{table} WHERE 0;
            CREATE INDEX temp.{table}_new_key ON {table}_new({key});
            CREATE TEMP TABLE {table}_gone ({key} PRIMARY KEY);
            CREATE TEMP VIEW {table} AS
                SELECT * FROM main.{table} WHERE {key} NOT IN (SELECT {key} FROM {table}_gone)
                UNION ALL SELECT * FROM {table}_new;
            CREATE TEMP TRIGGER {table}_delete INSTEAD OF DELETE ON {table} BEGIN
                INSERT OR IGNORE INTO {table}_gone VALUES (old.{key});
                DELETE FROM {table}_new WHERE {key} = old.{key};
            END;
            CREATE TEMP TRIGGER {table}_insert INSTEAD OF INSERT ON {table} BEGIN
                {replace_stored}
                INSERT INTO {table}_new VALUES ({new_values});
            END;
        "
        ))?;
    }
    Ok(())
}

/// The file of the connection's main database; empty for one in memory.
pub fn stored_file(connection: &Connection) -> rusqlite::Result<String> {
    let mut statement = connection.prepare("PRAGMA database_list")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        if row.get::<_, String>(1)? == "main" {
            return row.get(2);
        }
    }
    Ok(String::new())
}

/// Drop every cached source. Next search rebuilds from the real history.
///
/// Only recall's own files go: a sandbox may leave empty mount points here
/// (`.git`, `.codex`, `.agents`), and unlinking a directory fails.
pub fn clear(directory: &Path) -> std::io::Result<()> {
    for (source, _) in SCHEMAS {
        for suffix in ["", "-wal", "-shm"] {
            match std::fs::remove_file(directory.join(format!("{source}.db{suffix}"))) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
    }
    Ok(())
}

/// The table that says how far each text index reaches; see `TextIndex`.
pub const INDEX_MARK: &str = "text_index_mark";

/// How a fill runs: how long, and how big its chunks are.
#[derive(Debug, Clone, Copy)]
pub struct FillPlan {
    /// None: no limit.
    pub budget: Option<Duration>,
    /// A chunk aims at this long. Short enough to stop near the budget, long
    /// enough that the commits and the index's own merging stay a small part
    /// of the work.
    pub seconds_per_chunk: f64,
    /// About half a second.
    pub first_chunk_bytes: i64,
    pub min_chunk_bytes: i64,
}

/// A search fills the index for at most this long after its sync, so that the
/// fill, the query and the regex stay well inside recall's 60 s deadline per
/// source. Each chunk commits, so a search stopped by the deadline loses nothing.
pub const FILL_BUDGET: Duration = Duration::from_secs(20);

impl Default for FillPlan {
    fn default() -> FillPlan {
        FillPlan { budget: Some(FILL_BUDGET), seconds_per_chunk: 2.0, first_chunk_bytes: 1_000_000, min_chunk_bytes: 64_000 }
    }
}

/// An FTS5 trigram index over one text column, to find candidate rows fast.
///
/// A trigram index finds any piece of three characters or more, inside a word
/// too, as the regex does, and its MATCH folds case beyond ASCII ("não" finds
/// "NÃO"), which LIKE does not. The regex still decides each row it returns.
///
/// The index holds no copy of the text (external content), so it must hear of
/// every insert and delete, and it fills over many searches. One number keeps
/// the two apart, the mark: a row is in the index exactly when its rowid is at
/// or below the mark. The triggers index a new row, or remove a deleted one,
/// only below the mark; telling FTS5 to remove a row it never indexed corrupts
/// it. `fill` indexes the rows above the mark in rowid order and raises the
/// mark in the same commit. New rows get the next rowid, above the mark, so the
/// fill after each sync picks them up. The index is complete when the mark
/// reaches the last rowid.
///
/// The rowid of a table without an INTEGER PRIMARY KEY may change on VACUUM;
/// the cache is never vacuumed, and `--rebuild` starts it again from nothing.
#[derive(Debug, Clone, Copy)]
pub struct TextIndex {
    pub table: &'static str,
    pub column: &'static str,
    /// False only in tests, to compare the index with the LIKE path.
    pub answers_queries: bool,
}

impl TextIndex {
    pub const CLAUDE: TextIndex = TextIndex { table: "msg", column: "text", answers_queries: true };

    pub fn name(&self) -> String {
        format!("{}_fts", self.table)
    }

    fn mark(&self) -> String {
        format!("(SELECT mark FROM {INDEX_MARK} WHERE index_name = '{}')", self.name())
    }

    /// The index, its mark at 0 and its triggers; a no-op on a cache that has them.
    pub fn create(&self, connection: &Connection) -> rusqlite::Result<()> {
        let (table, column, name, mark) = (self.table, self.column, self.name(), self.mark());
        connection.execute_batch(&format!(
            "
            CREATE TABLE IF NOT EXISTS {INDEX_MARK} (
                index_name TEXT PRIMARY KEY,
                mark       INTEGER NOT NULL
            );
            INSERT OR IGNORE INTO {INDEX_MARK} VALUES ('{name}', 0);
            CREATE VIRTUAL TABLE IF NOT EXISTS {name} USING fts5(
                {column}, content='{table}', content_rowid='rowid', tokenize='trigram'
            );
            CREATE TRIGGER IF NOT EXISTS {name}_insert AFTER INSERT ON {table} BEGIN
                INSERT INTO {name}(rowid, {column})
                    SELECT new.rowid, new.{column} WHERE new.rowid <= {mark};
            END;
            CREATE TRIGGER IF NOT EXISTS {name}_delete AFTER DELETE ON {table} BEGIN
                INSERT INTO {name}({name}, rowid, {column})
                    SELECT 'delete', old.rowid, old.{column} WHERE old.rowid <= {mark};
            END;
            CREATE TRIGGER IF NOT EXISTS {name}_update AFTER UPDATE ON {table} BEGIN
                INSERT INTO {name}({name}, rowid, {column})
                    SELECT 'delete', old.rowid, old.{column} WHERE old.rowid <= {mark};
                INSERT INTO {name}(rowid, {column})
                    SELECT new.rowid, new.{column} WHERE new.rowid <= {mark};
            END;
        "
        ))
    }

    /// Whether this connection reads the rows the index covers.
    ///
    /// The read-only overlay shows a temp view in place of the stored table,
    /// with rows the index never saw, and the in-memory cache has no index.
    pub fn applies_to(&self, connection: &Connection) -> rusqlite::Result<bool> {
        let exists = connection
            .query_row("SELECT 1 FROM main.sqlite_master WHERE name = ?", [self.name()], |_| Ok(()))
            .optional()?
            .is_some();
        Ok(exists && !self.is_shadowed(connection)?)
    }

    /// Whether a temp view (the read-only overlay) stands in for the stored table.
    pub fn is_shadowed(&self, connection: &Connection) -> rusqlite::Result<bool> {
        Ok(connection
            .query_row("SELECT 1 FROM temp.sqlite_master WHERE name = ?", [self.table], |_| Ok(()))
            .optional()?
            .is_some())
    }

    pub fn is_complete(&self, connection: &Connection) -> rusqlite::Result<bool> {
        if !self.applies_to(connection)? {
            return Ok(false);
        }
        let sql = format!("SELECT {} >= coalesce((SELECT max(rowid) FROM {}), 0)", self.mark(), self.table);
        connection.query_row(&sql, [], |row| row.get::<_, Option<bool>>(0)).map(|complete| complete.unwrap_or(false))
    }

    /// Index the rows above the mark, oldest first, one committed chunk at a time.
    ///
    /// Stops when the index is complete, or once the plan's budget has passed.
    /// A chunk is measured in bytes of text, not in rows, since a row may be one
    /// word or megabytes of tool output; its size comes from the speed of the
    /// chunk before. `report`, if given, hears (bytes indexed so far, bytes that
    /// were missing) after each chunk. Returns whether the index is complete.
    pub fn fill(
        &self,
        connection: &Connection,
        plan: &FillPlan,
        mut report: Option<&mut dyn FnMut(i64, i64)>,
    ) -> rusqlite::Result<bool> {
        if !self.applies_to(connection)? {
            return Ok(false);
        }
        let started = Instant::now();
        let give_up_at = plan.budget.map(|budget| started + budget);
        // octet_length reads the size from the row header, not the text itself.
        let size = format!("octet_length({})", self.column);
        let (table, mark) = (self.table, self.mark());
        let mut missing = 0;
        if report.is_some() {
            missing = connection.query_row(
                &format!("SELECT coalesce(sum({size}), 0) FROM {table} WHERE rowid > {mark}"),
                [],
                |row| row.get(0),
            )?;
        }
        let (mut indexed, mut chunk_bytes) = (0i64, plan.first_chunk_bytes);

        loop {
            let chunk_started = Instant::now();
            connection.execute_batch("BEGIN IMMEDIATE")?; // two searches must not index the same rows
            let chunk = || -> rusqlite::Result<Option<i64>> {
                let (mut upto, mut done) = (None, 0i64);
                {
                    let mut statement = connection
                        .prepare(&format!("SELECT rowid, {size} FROM {table} WHERE rowid > {mark} ORDER BY rowid"))?;
                    let mut rows = statement.query([])?;
                    while let Some(row) = rows.next()? {
                        upto = Some(row.get::<_, i64>(0)?);
                        done += row.get::<_, Option<i64>>(1)?.unwrap_or(0);
                        if done >= chunk_bytes {
                            break;
                        }
                    }
                }
                let Some(upto) = upto else {
                    return Ok(None);
                };
                connection.execute(
                    &format!(
                        "
                    INSERT INTO {name}(rowid, {column})
                        SELECT rowid, {column} FROM {table}
                        WHERE rowid > {mark} AND rowid <= ?
                ",
                        name = self.name(),
                        column = self.column
                    ),
                    [upto],
                )?;
                connection.execute(&format!("UPDATE {INDEX_MARK} SET mark = ? WHERE index_name = ?"), (upto, self.name()))?;
                Ok(Some(done))
            };
            let done = match chunk() {
                Ok(done) => done,
                Err(error) => {
                    let _ = connection.execute_batch("ROLLBACK");
                    return Err(error);
                }
            };
            connection.execute_batch("COMMIT")?;
            let Some(done) = done else {
                return Ok(true);
            };

            indexed += done;
            if let Some(report) = report.as_mut() {
                report(indexed, missing);
            }
            let now = Instant::now();
            let mut target = plan.seconds_per_chunk;
            if let Some(give_up_at) = give_up_at {
                if now >= give_up_at {
                    return self.is_complete(connection);
                }
                target = target.min((give_up_at - now).as_secs_f64());
            }
            let bytes_per_second = done as f64 / (now - chunk_started).as_secs_f64().max(1e-3);
            chunk_bytes = plan.min_chunk_bytes.max((bytes_per_second * target) as i64);
        }
    }

    /// SQL that narrows `alias` to the rows the regex may match, and its params.
    ///
    /// It asks the index when the index is complete and can answer for every
    /// literal the query needs (see `match_expression`); otherwise it is the
    /// LIKE of `like_clause`. Run it and the query in one transaction, so that
    /// a sync in another search cannot add rows between the check and the read.
    pub fn candidate_filter(
        &self,
        connection: &Connection,
        alias: &str,
        query: &str,
    ) -> rusqlite::Result<(String, Vec<String>)> {
        match self.expression_the_index_answers(connection, query)? {
            None => Ok(like_clause(&format!("{alias}.{}", self.column), query)),
            Some(expression) => {
                let name = self.name();
                Ok((format!(" AND {alias}.rowid IN (SELECT rowid FROM {name} WHERE {name} MATCH ?)"), vec![expression]))
            }
        }
    }

    /// The rowids the index finds for the query, up to `up_to`, oldest first;
    /// None when it cannot answer.
    ///
    /// The same candidates as `candidate_filter` gives, as a list a search can
    /// split among threads. Rows above `up_to` are left out: they came after
    /// the snapshot the caller decided on.
    pub fn candidate_rowids(&self, connection: &Connection, query: &str, up_to: i64) -> rusqlite::Result<Option<Vec<i64>>> {
        let Some(expression) = self.expression_the_index_answers(connection, query)? else {
            return Ok(None);
        };
        let name = self.name();
        let mut statement =
            connection.prepare(&format!("SELECT rowid FROM {name} WHERE {name} MATCH ? AND rowid <= ? ORDER BY rowid"))?;
        let rowids = statement.query_map((expression, up_to), |row| row.get(0))?.collect::<Result<_, _>>()?;
        Ok(Some(rowids))
    }

    fn expression_the_index_answers(&self, connection: &Connection, query: &str) -> rusqlite::Result<Option<String>> {
        if !self.answers_queries {
            return Ok(None);
        }
        let Some(expression) = match_expression(&like_prefilters(query)) else {
            return Ok(None);
        };
        if !self.is_complete(connection)? {
            return Ok(None);
        }
        Ok(Some(expression))
    }
}
