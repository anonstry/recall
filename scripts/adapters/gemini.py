"""Gemini CLI: ~/.gemini/tmp/<sha256 of project root>/

Two very different files live there:

  logs.json            every prompt YOU typed. The model's replies are never
                       written (MessageSenderType has a single value, USER), so
                       these sessions are flagged partial.
  checkpoint-<tag>.json  the full conversation, but only when you ran
                       `/chat save <tag>`. Complete, so not flagged.

The directory name is a one-way hash of the project path; project_paths maps it
back using the cwds the other agents recorded.
"""

import json
import re
from datetime import datetime
from pathlib import Path

from ._common import Match, Session, matches_project, parse_iso, snippet_for
from .project_paths import hash_to_path, name_of

NAME = "gemini"
TMP = Path.home() / ".gemini" / "tmp"


def _project_of(project_dir: Path) -> str:
    path = hash_to_path().get(project_dir.name)
    if path:
        return name_of(path)
    return f"unknown ({project_dir.name[:8]}…)"


def _from_logs(project_dir: Path, project: str, pattern: re.Pattern) -> list[Session]:
    logs = project_dir / "logs.json"
    if not logs.exists():
        return []
    try:
        entries = json.loads(logs.read_text(errors="ignore"))
    except (OSError, json.JSONDecodeError):
        return []
    if not isinstance(entries, list):
        return []

    sessions: dict[str, Session] = {}
    for entry in entries:
        if not isinstance(entry, dict):
            continue
        text = entry.get("message") or ""
        m = pattern.search(text)
        if not m:
            continue
        sid = str(entry.get("sessionId") or project_dir.name)
        session = sessions.get(sid)
        if session is None:
            session = sessions[sid] = Session(
                source=NAME, id=sid, project=project, partial=True
            )
        session.matches.append(Match(role="user", snippet=snippet_for(text, m)))
        when = parse_iso(entry.get("timestamp")) if entry.get("timestamp") else None
        if when and (session.when is None or when > session.when):
            session.when = when
    return list(sessions.values())


def _from_checkpoints(project_dir: Path, project: str, pattern: re.Pattern) -> list[Session]:
    sessions = []
    for f in list(project_dir.glob("checkpoint-*.json")) + list(
        project_dir.glob("checkpoints/checkpoint-*.json")
    ):
        try:
            data = json.loads(f.read_text(errors="ignore"))
        except (OSError, json.JSONDecodeError):
            continue
        history = data.get("history") if isinstance(data, dict) else data
        if not isinstance(history, list):
            continue

        tag = f.stem.removeprefix("checkpoint-")
        found = []
        for turn in history:
            if not isinstance(turn, dict):
                continue
            text = "\n".join(
                p.get("text", "") for p in turn.get("parts", []) if isinstance(p, dict)
            )
            m = pattern.search(text)
            if m:
                role = "user" if turn.get("role") == "user" else "assistant"
                found.append(Match(role=role, snippet=snippet_for(text, m)))
        if found:
            sessions.append(
                Session(
                    source=NAME,
                    id=f"{tag} (saved chat)",
                    project=project,
                    when=datetime.fromtimestamp(f.stat().st_mtime),
                    resume=f"gemini, then /chat resume {tag}",
                    matches=found,
                )
            )
    return sessions


def search(pattern: re.Pattern, project: str | None) -> list[Session]:
    if not TMP.is_dir():
        return []
    out = []
    for project_dir in TMP.iterdir():
        if not project_dir.is_dir():
            continue
        name = _project_of(project_dir)
        if not matches_project(name, project):
            continue
        out += _from_logs(project_dir, name, pattern)
        out += _from_checkpoints(project_dir, name, pattern)
    return out


def count() -> int | None:
    if not TMP.is_dir():
        return 0
    return sum(1 for d in TMP.iterdir() if d.is_dir() and (d / "logs.json").exists())
