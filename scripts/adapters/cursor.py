"""Cursor: one SQLite key-value store, ~/.config/Cursor/User/globalStorage/state.vscdb

Rows `bubbleId:<composerId>:<bubbleId>` hold a message each (JSON: text, type,
createdAt). `composerData:<composerId>` holds conversation metadata; its
createdAt is reliable where the per-bubble one often is not.

The store is 14 GB and the message rows alone are 3.7 GB of JSON — around 60 MB
of which is conversation text. We mirror just that text into a local cache and
sync the difference on every run. Cursor has no resume command, so we surface
the composerId instead.
"""

import json
import re
import sqlite3
from datetime import datetime
from pathlib import Path

from ._common import (
    Match,
    Session,
    connect_ro,
    like_clause,
    matches_project,
    snippet_for,
)
from .cache import FULL_SCAN_THRESHOLD, open_cache

NAME = "cursor"
DB = Path.home() / ".config" / "Cursor" / "User" / "globalStorage" / "state.vscdb"

# Cursor never records a cwd; best effort is a path mentioned in the message.
PROJECT_RE = re.compile(r"/(?:Documents/work|Documents|dev|projects|repos)/([^/\s\"']+)")


def _bubble_row(key: str, value: str):
    """(key, composer, role, text) or None when the row is not a message."""
    try:
        bubble = json.loads(value)
    except (json.JSONDecodeError, TypeError):
        return None
    composer = key.split(":")[1] if key.count(":") >= 2 else key
    role = "user" if bubble.get("type") == 1 else "assistant"
    return key, composer, role, bubble.get("text") or ""


def _sync(cache: sqlite3.Connection) -> None:
    src = connect_ro(DB)

    # Listing keys hits the primary-key index and never touches the 3.7 GB of
    # values — the whole reason an incremental sync is affordable.
    live = {row[0] for row in src.execute("SELECT key FROM cursorDiskKV WHERE key LIKE 'bubbleId:%'")}
    known = {row[0] for row in cache.execute("SELECT key FROM bubble")}

    gone = known - live
    if gone:
        cache.executemany("DELETE FROM bubble WHERE key = ?", ((k,) for k in gone))

    new = live - known
    if new:
        if len(new) > FULL_SCAN_THRESHOLD:
            # One sequential pass beats hundreds of thousands of seeks.
            rows = (
                _bubble_row(k, v)
                for k, v in src.execute("SELECT key, value FROM cursorDiskKV WHERE key LIKE 'bubbleId:%'")
                if k in new
            )
        else:
            rows = (
                _bubble_row(k, src.execute("SELECT value FROM cursorDiskKV WHERE key = ?", (k,)).fetchone()[0])
                for k in new
            )
        cache.executemany(
            "INSERT OR REPLACE INTO bubble VALUES (?, ?, ?, ?)", (r for r in rows if r)
        )

    # Conversation metadata: fetch only for composers we have not dated yet.
    live_convos = {
        row[0].split(":", 1)[1]
        for row in src.execute("SELECT key FROM cursorDiskKV WHERE key LIKE 'composerData:%'")
    }
    known_convos = {row[0] for row in cache.execute("SELECT composer FROM convo")}
    for composer in live_convos - known_convos:
        row = src.execute(
            "SELECT value FROM cursorDiskKV WHERE key = ?", (f"composerData:{composer}",)
        ).fetchone()
        created = 0
        if row:
            try:
                created = int(json.loads(row[0]).get("createdAt") or 0)
            except (json.JSONDecodeError, TypeError, ValueError):
                created = 0
        cache.execute("INSERT OR REPLACE INTO convo VALUES (?, ?)", (composer, created))

    src.close()
    cache.commit()


def search(pattern: re.Pattern, project: str | None) -> list[Session]:
    if not DB.exists():
        return []

    cache = open_cache(NAME)
    _sync(cache)

    sql = """
        SELECT b.key, b.composer, b.role, b.text, c.created
        FROM bubble b LEFT JOIN convo c ON c.composer = b.composer
        WHERE b.text != ''
    """
    clause, params = like_clause("b.text", pattern.pattern)
    sql += clause

    sessions: dict[str, Session] = {}
    for _key, composer, role, text, created in cache.execute(sql, params):
        m = pattern.search(text)
        if not m:
            continue
        session = sessions.get(composer)
        if session is None:
            session = sessions[composer] = Session(
                source=NAME,
                id=composer,
                when=datetime.fromtimestamp(created / 1000) if created else None,
            )
        session.matches.append(Match(role=role, snippet=snippet_for(text, m)))
        if not session.project:
            found = PROJECT_RE.search(text)
            if found:
                session.project = found.group(1)
    cache.close()

    return [s for s in sessions.values() if matches_project(s.project, project)]


def count() -> int:
    if not DB.exists():
        return 0
    conn = connect_ro(DB)
    n = conn.execute(
        "SELECT COUNT(*) FROM cursorDiskKV WHERE key LIKE 'composerData:%'"
    ).fetchone()[0]
    conn.close()
    return n
