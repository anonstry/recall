"""Harvest the absolute project paths this machine has worked in.

Gemini CLI names its per-project temp dir sha256(<absolute project root>), a
one-way hash. We cannot invert it, but the other agents *do* record their cwd,
so we hash the paths they know about and look the Gemini dirs up in that map.
"""

import functools
import hashlib
import json
import sqlite3
from pathlib import Path

from ._common import connect_ro

CLAUDE_PROJECTS = Path.home() / ".claude" / "projects"
CODEX_SESSIONS = Path.home() / ".codex" / "sessions"
OPENCODE_DB = Path.home() / ".local" / "share" / "opencode" / "opencode.db"


def _from_claude() -> set[str]:
    """Claude encodes the path by swapping every "/" for "-", which is lossy
    when a directory itself contains a dash. Keep only what resolves on disk."""
    paths = set()
    if not CLAUDE_PROJECTS.is_dir():
        return paths
    for d in CLAUDE_PROJECTS.iterdir():
        if not d.is_dir():
            continue
        candidate = "/" + d.name.lstrip("-").replace("-", "/")
        if Path(candidate).is_dir():
            paths.add(candidate)
    return paths


def _from_codex() -> set[str]:
    paths = set()
    for f in CODEX_SESSIONS.glob("**/rollout-*.jsonl"):
        try:
            with f.open() as fh:
                for line in fh:  # session_meta is the first record
                    entry = json.loads(line)
                    if entry.get("type") == "session_meta":
                        cwd = entry.get("payload", {}).get("cwd")
                        if cwd:
                            paths.add(cwd)
                        break
        except (OSError, json.JSONDecodeError):
            continue
    return paths


def _from_opencode() -> set[str]:
    if not OPENCODE_DB.exists():
        return set()
    try:
        conn = connect_ro(OPENCODE_DB)
        rows = conn.execute(
            "SELECT DISTINCT directory FROM session WHERE directory IS NOT NULL"
        ).fetchall()
        conn.close()
        return {r[0] for r in rows if r[0]}
    except sqlite3.Error:
        return set()


@functools.lru_cache(maxsize=1)
def hash_to_path() -> dict[str, str]:
    """sha256(abs path) -> abs path, for every project path we can observe."""
    paths = _from_claude() | _from_codex() | _from_opencode()
    return {hashlib.sha256(p.encode()).hexdigest(): p for p in paths}


def name_of(path: str) -> str:
    """Last path component — how the other adapters label a project."""
    return Path(path).name if path else ""
