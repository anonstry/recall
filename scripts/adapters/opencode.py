"""OpenCode: SQLite at ~/.local/share/opencode/opencode.db (part/message/session)."""

import re
import sqlite3
from datetime import datetime
from pathlib import Path

from ._common import (
    Match,
    Session,
    connect_ro,
    like_clause,
    snippet_for,
)
from .project_paths import name_of

NAME = "opencode"
DB = Path.home() / ".local" / "share" / "opencode" / "opencode.db"

_SQL = """
    SELECT s.id AS session_id, s.title, s.directory, s.time_created,
           json_extract(m.data, '$.role')  AS role,
           json_extract(p.data, '$.text')  AS text
    FROM part p
    JOIN message m ON m.id = p.message_id
    JOIN session s ON s.id = p.session_id
    WHERE json_extract(p.data, '$.type') = 'text'
      AND json_extract(p.data, '$.text') IS NOT NULL
"""


def search(pattern: re.Pattern, project: str | None) -> list[Session]:
    if not DB.exists():
        return []

    # Push the literals down to SQLite so it never hands us the whole table.
    clause, params = like_clause("json_extract(p.data, '$.text')", pattern.pattern)
    sql = _SQL + clause
    if project:
        sql += " AND instr(lower(s.directory), lower(?)) > 0"
        params.append(project)
    sql += " ORDER BY p.time_created DESC"

    conn = connect_ro(DB)
    conn.row_factory = sqlite3.Row
    rows = conn.execute(sql, params).fetchall()
    conn.close()

    sessions: dict[str, Session] = {}
    for r in rows:
        text = r["text"] or ""
        m = pattern.search(text)
        if not m:
            continue
        sid = r["session_id"]
        if sid not in sessions:
            directory = r["directory"] or ""
            sessions[sid] = Session(
                source=NAME,
                id=sid,
                project=name_of(directory) or directory,
                when=datetime.fromtimestamp(r["time_created"] / 1000),
                resume=f"opencode -s {sid}",
            )
        role = "user" if r["role"] == "user" else "assistant"
        sessions[sid].matches.append(Match(role=role, snippet=snippet_for(text, m)))

    return list(sessions.values())


def count() -> int:
    if not DB.exists():
        return 0
    conn = connect_ro(DB)
    n = conn.execute("SELECT COUNT(*) FROM session").fetchone()[0]
    conn.close()
    return n
