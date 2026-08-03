"""Shared types and helpers for recall adapters.

Every adapter exposes:
    NAME: str
    search(pattern: re.Pattern, project: str | None) -> list[Session]
    count() -> int | None      # sessions available, None if unknown

An adapter whose sessions are addressable by id may also expose:
    by_id(session_id: str) -> Session | None
    transcript(session: Session) -> Iterator[tuple[str, str]]   # (role, text)
"""

import re
import sqlite3
from dataclasses import dataclass, field
from datetime import datetime
from pathlib import Path

SNIPPET_PAD = 100


@dataclass
class Match:
    role: str  # "user" | "assistant"
    snippet: str


@dataclass
class Session:
    source: str
    id: str
    project: str = ""
    when: datetime | None = None
    resume: str = ""
    matches: list[Match] = field(default_factory=list)
    partial: bool = False  # source only stores part of the conversation
    path: str = ""  # transcript on disk, when the source keeps one file per session


def parse_iso(stamp: str) -> datetime | None:
    """ISO-8601 (often with a Z) -> naive local time.

    Sessions come from five sources; some carry a timezone and some don't. Mixed
    aware/naive datetimes are not comparable, so everything lands as naive local.
    """
    try:
        parsed = datetime.fromisoformat(str(stamp).replace("Z", "+00:00"))
    except (ValueError, TypeError):
        return None
    if parsed.tzinfo is not None:
        parsed = parsed.astimezone().replace(tzinfo=None)
    return parsed


def connect_ro(db_path: Path) -> sqlite3.Connection:
    """Open a SQLite DB read-only so it is safe while the app is running."""
    conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True, timeout=30)
    conn.execute("PRAGMA query_only = ON;")
    return conn


BLANK = "\x00"  # stands in for "something we cannot assume is literal"
_NOT_LITERAL = [
    r"\\.",  # \d, \s, \b — the letter is a class, not a character
    r"\[[^\]]*\]",  # [abc] matches one of them, none guaranteed
    r"\([^)]*\)",  # groups may be optional or alternated
    r"\{[^}]*\}",  # {0,20} — the count, not text
]
_OPTIONAL_SUFFIX = "?*{"  # a? and a* may match zero a's; a{0,2} likewise
_RUN = re.compile(r"[^\x00.^$*+?{}()|\[\]]+")


def _longest_literal(branch: str) -> str:
    """Longest substring this branch *must* contain, to skip work before regex.

    Only literal runs count. A run ending right before `?`, `*` or `{` loses its
    last character, which the quantifier may make optional: `colou?r` yields
    "colo", never "colou" — the latter would reject a file containing "color".

    Returns "" when nothing is guaranteed, meaning the caller must scan it all.
    """
    masked = branch
    for meta in _NOT_LITERAL:
        masked = re.sub(meta, BLANK, masked)

    best = ""
    for run in _RUN.finditer(masked):
        text = run.group()
        following = masked[run.end() : run.end() + 1]
        if following and following in _OPTIONAL_SUFFIX:
            text = text[:-1]
        if len(text) > len(best):
            best = text
    return best.strip()


def _branches(query: str) -> list[str]:
    """Split on the `|` that separate alternatives, ignoring the ones that don't.

    A `|` only branches at the top level: escaped (`\\|`), inside a group, or
    inside a character class it is just a character. Groups are already masked
    away by `_longest_literal`, but the split happens before that masking, so it
    has to walk the string itself.
    """
    branches, current, depth, i = [], [], 0, 0
    while i < len(query):
        char = query[i]
        if char == "\\" and i + 1 < len(query):
            current.append(query[i : i + 2])
            i += 2
            continue
        if char == "[":  # a class runs to its unescaped closing bracket
            end = i + 1
            end += 1 if end < len(query) and query[end] == "^" else 0
            end += 1 if end < len(query) and query[end] == "]" else 0
            while end < len(query) and query[end] != "]":
                end += 2 if query[end] == "\\" else 1
            current.append(query[i : end + 1])
            i = end + 1
            continue
        if char == "(":
            depth += 1
        elif char == ")":
            depth -= 1
        elif char == "|" and depth == 0:
            branches.append("".join(current))
            current = []
            i += 1
            continue
        current.append(char)
        i += 1
    branches.append("".join(current))
    return branches


def like_prefilters(query: str) -> list[str]:
    """One required literal per alternative, or [] when the filter cannot help.

    `a|b` guarantees neither `a` nor `b` alone, so filtering by one of them drops
    the rows only the other one matches — the bug this replaces. It guarantees
    that *some* branch is present, which a chain of ORs expresses exactly.

    A single blind branch poisons the whole query: if `\\d+` can match anything,
    no filter may reject a row on behalf of the other branches. Hence [].
    """
    literals = []
    for branch in _branches(query):
        literal = _longest_literal(branch)
        if not literal:
            return []
        if literal not in literals:  # `erro|erro` is one LIKE, not two
            literals.append(literal)
    return literals


def like_clause(column: str, query: str) -> tuple[str, list[str]]:
    """SQL `AND (col LIKE ? OR col LIKE ? ...)` and its params, or ("", [])."""
    literals = like_prefilters(query)
    if not literals:
        return "", []
    ors = " OR ".join(f"{column} LIKE ? ESCAPE '\\'" for _ in literals)
    return f" AND ({ors})", [f"%{escape_like(literal)}%" for literal in literals]


def escape_like(literal: str) -> str:
    return literal.replace("\\", "\\\\").replace("%", "\\%").replace("_", "\\_")


def snippet_for(text: str, match: re.Match) -> str:
    start = max(0, match.start() - SNIPPET_PAD)
    end = min(len(text), match.end() + SNIPPET_PAD)
    snip = text[start:end]
    if start > 0:
        snip = "..." + snip
    if end < len(text):
        snip = snip + "..."
    return " ".join(snip.split())


def matches_project(project: str, needle: str | None) -> bool:
    if not needle:
        return True
    return needle.lower() in (project or "").lower()
