"""Codex CLI: ~/.codex/sessions/YYYY/MM/DD/rollout-<ts>-<uuid>.jsonl

Records are typed. `session_meta` (first line) carries the session id and cwd;
`response_item` carries the messages. Roles other than user/assistant are
scaffolding (developer prompts, permission blurbs) and are skipped.
"""

import json
import re
from datetime import datetime
from pathlib import Path

from ._common import (
    Match,
    Session,
    like_prefilters,
    matches_project,
    parse_iso,
    snippet_for,
)
from .project_paths import name_of

NAME = "codex"
SESSIONS = Path.home() / ".codex" / "sessions"


def _text_of(payload: dict) -> str:
    parts = []
    for item in payload.get("content", []):
        if isinstance(item, dict) and item.get("type") in ("input_text", "output_text", "text"):
            parts.append(item.get("text", ""))
    return "\n".join(parts)


def _parse(path: Path, pattern: re.Pattern, prefilter: re.Pattern | None):
    raw = path.read_text(errors="ignore")
    if prefilter and not prefilter.search(raw):
        return None

    session_id, cwd, when = path.stem, "", None
    found = []
    for line in raw.splitlines():
        try:
            entry = json.loads(line)
        except json.JSONDecodeError:
            continue

        kind = entry.get("type")
        payload = entry.get("payload", {})

        if kind == "session_meta":
            session_id = payload.get("session_id") or session_id
            cwd = payload.get("cwd", "")
            stamp = payload.get("timestamp") or entry.get("timestamp")
            if stamp:
                when = parse_iso(stamp) or when
        elif kind == "response_item" and payload.get("type") == "message":
            role = payload.get("role")
            if role not in ("user", "assistant"):
                continue
            text = _text_of(payload)
            m = pattern.search(text)
            if m:
                found.append(Match(role=role, snippet=snippet_for(text, m)))

    if not found:
        return None
    return session_id, cwd, when, found


def search(pattern: re.Pattern, project: str | None) -> list[Session]:
    if not SESSIONS.is_dir():
        return []
    # A file is worth parsing when it holds any one of the branches' literals.
    literals = like_prefilters(pattern.pattern)
    union = "|".join(re.escape(literal) for literal in literals)
    prefilter = re.compile(union, re.IGNORECASE) if literals else None
    sessions = []

    for f in SESSIONS.glob("**/rollout-*.jsonl"):
        try:
            parsed = _parse(f, pattern, prefilter)
        except OSError:
            continue
        if not parsed:
            continue
        session_id, cwd, when, found = parsed
        if not matches_project(cwd, project):
            continue
        sessions.append(
            Session(
                source=NAME,
                id=session_id,
                project=name_of(cwd) or cwd,
                when=when or datetime.fromtimestamp(f.stat().st_mtime),
                resume=f"codex resume {session_id}",
                matches=found,
            )
        )
    return sessions


def _meta_of(path: Path) -> tuple[str, str, datetime | None]:
    """(session_id, cwd, when) from the first record, without reading the rest."""
    session_id, cwd, when = "", "", None
    try:
        with path.open(errors="ignore") as fh:
            for line in fh:
                try:
                    entry = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if entry.get("type") != "session_meta":
                    continue
                payload = entry.get("payload", {})
                session_id = payload.get("session_id") or ""
                cwd = payload.get("cwd", "")
                stamp = payload.get("timestamp") or entry.get("timestamp")
                when = parse_iso(stamp) if stamp else None
                break
    except OSError:
        pass
    return session_id, cwd, when


def by_id(session_id: str) -> Session | None:
    """Find one rollout by its session id.

    The filename carries a *suffix* of the id, so the name narrows the search but
    `session_meta` decides: a rollout whose name ends in the id still has to
    confirm it, and one whose meta names it wins even if the name does not.
    """
    if not SESSIONS.is_dir():
        return None

    fallback = None
    for f in SESSIONS.glob("**/rollout-*.jsonl"):
        found_id, cwd, when = _meta_of(f)
        if found_id == session_id:
            match = f
        elif f.stem.endswith(session_id):
            fallback = fallback or (f, found_id, cwd, when)
            continue
        else:
            continue
        return Session(
            source=NAME,
            id=session_id,
            project=name_of(cwd) or cwd,
            when=when or datetime.fromtimestamp(match.stat().st_mtime),
            resume=f"codex resume {session_id}",
            path=str(match),
        )

    if fallback is None:
        return None
    f, found_id, cwd, when = fallback
    return Session(
        source=NAME,
        id=found_id or session_id,
        project=name_of(cwd) or cwd,
        when=when or datetime.fromtimestamp(f.stat().st_mtime),
        resume=f"codex resume {session_id}",
        path=str(f),
    )


def transcript(session: Session):
    """(role, text) for every turn, oldest first. Scaffolding roles are skipped."""
    try:
        raw = Path(session.path).read_text(errors="ignore")
    except OSError:
        return
    for line in raw.splitlines():
        try:
            entry = json.loads(line)
        except json.JSONDecodeError:
            continue
        if entry.get("type") != "response_item":
            continue
        payload = entry.get("payload", {})
        if payload.get("type") != "message":
            continue
        role = payload.get("role")
        if role not in ("user", "assistant"):
            continue
        text = _text_of(payload)
        if text:
            yield role, text


def count() -> int:
    if not SESSIONS.is_dir():
        return 0
    return sum(1 for _ in SESSIONS.glob("**/rollout-*.jsonl"))
