"""Local text cache, so a search reads megabytes instead of gigabytes.

Cursor's message table is 3.7 GB of JSON wrapping 60 MB of actual conversation;
Claude's is 701 MB of JSONL wrapping 115 MB. Every query used to read all of it.
We keep the extracted text in ~/.cache/recall/<source>.db and re-sync only what
changed, so results are never stale.

Each source gets its own file: the adapters run in parallel threads and would
otherwise contend on one SQLite writer.
"""

import sqlite3
from pathlib import Path

CACHE_DIR = Path.home() / ".cache" / "recall"

# Bump when a schema below changes; the cache is then rebuilt from scratch.
SCHEMA_VERSION = 1

# Re-reading the source in one sequential scan beats N indexed lookups once N
# gets big. Measured on Cursor: full scan ~25s, lookups ~0.12ms each.
FULL_SCAN_THRESHOLD = 20_000

SCHEMAS = {
    "cursor": """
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
    """,
    "claude": """
        CREATE TABLE IF NOT EXISTS file (
            path    TEXT PRIMARY KEY,
            mtime   REAL NOT NULL,
            size    INTEGER NOT NULL,
            project TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS msg (
            path TEXT NOT NULL,
            seq  INTEGER NOT NULL,
            role TEXT NOT NULL,
            text TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS msg_path ON msg(path);
    """,
}


def open_cache(source: str) -> sqlite3.Connection:
    """Open (creating if needed) the cache for one source, schema applied."""
    CACHE_DIR.mkdir(parents=True, exist_ok=True)
    path = CACHE_DIR / f"{source}.db"

    conn = sqlite3.connect(path, timeout=30)
    conn.execute("PRAGMA journal_mode = WAL;")
    conn.execute("PRAGMA synchronous = NORMAL;")

    version = conn.execute("PRAGMA user_version").fetchone()[0]
    if version != SCHEMA_VERSION:
        conn.close()
        path.unlink(missing_ok=True)  # a stale layout is not worth migrating
        conn = sqlite3.connect(path, timeout=30)
        conn.execute("PRAGMA journal_mode = WAL;")
        conn.execute(f"PRAGMA user_version = {SCHEMA_VERSION};")

    conn.executescript(SCHEMAS[source])
    conn.commit()
    return conn


def clear() -> None:
    """Drop every cached source. Next search rebuilds from the real history."""
    if not CACHE_DIR.is_dir():
        return
    for f in CACHE_DIR.iterdir():
        f.unlink(missing_ok=True)
