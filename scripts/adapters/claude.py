"""Claude Code: one JSONL per session under ~/.claude/projects/<encoded-path>/.

701 MB of JSONL holding 115 MB of conversation text. We mirror the text into a
local cache, keyed by file; a file whose mtime and size are unchanged is never
re-read. Only the live session grows between runs, so a sync costs milliseconds.
"""

import json
import re
import sqlite3
from datetime import datetime
from pathlib import Path

from ._common import Match, Session, like_clause, snippet_for
from .cache import open_cache
from .project_paths import name_of

NAME = "claude"
PROJECTS = Path.home() / ".claude" / "projects"


def _text_of(content) -> str:
    if isinstance(content, str):
        return content
    if not isinstance(content, list):
        return ""
    parts = []
    for item in content:
        if isinstance(item, str):
            parts.append(item)
        elif isinstance(item, dict):
            if item.get("type") == "text":
                parts.append(item.get("text", ""))
            elif item.get("type") == "tool_result":
                parts.append(str(item.get("content", "")))
    return "\n".join(parts)


def _messages(path: Path):
    """(seq, role, text) for every user/assistant turn in a session file."""
    seq = 0
    with path.open(errors="ignore") as fh:
        for line in fh:
            try:
                entry = json.loads(line)
            except json.JSONDecodeError:
                continue
            if entry.get("type") not in ("user", "assistant"):
                continue
            message = entry.get("message", {})
            content = message.get("content", message) if isinstance(message, dict) else message
            text = _text_of(content)
            if text:
                yield seq, entry["type"], text
                seq += 1


def _session_files():
    for project_dir in PROJECTS.iterdir():
        if not project_dir.is_dir():
            continue
        project = "/" + project_dir.name.lstrip("-").replace("-", "/")
        for f in project_dir.glob("*.jsonl"):
            if f.name.startswith("agent-"):
                continue  # sub-agent transcripts, not conversations
            yield f, project


def _sync(cache: sqlite3.Connection) -> None:
    known = {row[0]: (row[1], row[2]) for row in cache.execute("SELECT path, mtime, size FROM file")}
    seen = set()

    for path, project in _session_files():
        key = str(path)
        seen.add(key)
        try:
            stat = path.stat()
        except OSError:
            continue
        if known.get(key) == (stat.st_mtime, stat.st_size):
            continue  # untouched since the last sync

        try:
            rows = [(key, seq, role, text) for seq, role, text in _messages(path)]
        except OSError:
            continue
        cache.execute("DELETE FROM msg WHERE path = ?", (key,))
        cache.executemany("INSERT INTO msg VALUES (?, ?, ?, ?)", rows)
        cache.execute(
            "INSERT OR REPLACE INTO file VALUES (?, ?, ?, ?)",
            (key, stat.st_mtime, stat.st_size, project),
        )

    for stale in set(known) - seen:
        cache.execute("DELETE FROM msg WHERE path = ?", (stale,))
        cache.execute("DELETE FROM file WHERE path = ?", (stale,))

    cache.commit()


def search(pattern: re.Pattern, project: str | None) -> list[Session]:
    if not PROJECTS.is_dir():
        return []

    cache = open_cache(NAME)
    _sync(cache)

    sql = """
        SELECT m.path, f.project, m.role, m.text
        FROM msg m JOIN file f ON f.path = m.path
        WHERE 1 = 1
    """
    clause, params = like_clause("m.text", pattern.pattern)
    sql += clause
    if project:
        sql += " AND instr(lower(f.project), lower(?)) > 0"
        params.append(project)
    sql += " ORDER BY m.path, m.seq"

    sessions: dict[str, Session] = {}
    for path, project_path, role, text in cache.execute(sql, params):
        m = pattern.search(text)
        if not m:
            continue
        session = sessions.get(path)
        if session is None:
            stem = Path(path).stem
            session = sessions[path] = Session(
                source=NAME,
                id=stem,
                project=name_of(project_path),
                when=datetime.fromtimestamp(Path(path).stat().st_mtime),
                resume=f"claude --resume {stem}",
            )
        session.matches.append(Match(role=role, snippet=snippet_for(text, m)))
    cache.close()

    return list(sessions.values())


def by_id(session_id: str) -> Session | None:
    """Find one session by its id, which is the stem of its .jsonl.

    `search` cannot do this. It matches the *text* of messages, and a session's
    id is not written inside its own transcript — so searching for the id finds
    whatever other session happened to print it, not the session it names. The
    id lives in the filename, so the lookup is a filesystem walk, not a query.
    """
    if not PROJECTS.is_dir():
        return None
    for path, project in _session_files():
        if path.stem != session_id:
            continue
        return Session(
            source=NAME,
            id=session_id,
            project=name_of(project),
            when=datetime.fromtimestamp(path.stat().st_mtime),
            resume=f"claude --resume {session_id}",
            path=str(path),
        )
    return None


def transcript(session: Session):
    """(role, text) for every turn, oldest first."""
    for _seq, role, text in _messages(Path(session.path)):
        yield role, text


def count() -> int:
    if not PROJECTS.is_dir():
        return 0
    return sum(1 for _f, _p in _session_files())
