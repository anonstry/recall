#!/usr/bin/env python3
"""recall — full-text search across every coding agent's conversation history.

Searches Claude Code, Cursor, OpenCode, Codex and Gemini CLI at once, merges the
hits into a single timeline and says which agent each one came from.
"""

import argparse
import re
import sys
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime

from adapters import BY_NAME, REGISTRY, cache

MAX_MATCHES_SHOWN = 3
SNIPPET_WIDTH = 200


def parse_sources(raw: str | None) -> list:
    if not raw:
        return REGISTRY
    wanted = [s.strip().lower() for s in raw.split(",") if s.strip()]
    unknown = [s for s in wanted if s not in BY_NAME]
    if unknown:
        known = ", ".join(BY_NAME)
        sys.exit(f"unknown source(s): {', '.join(unknown)}. known: {known}")
    return [BY_NAME[s] for s in wanted]


def run(sources: list, pattern: re.Pattern, project: str | None):
    """Fan out. One broken source must not sink the others."""
    sessions, failures = [], []

    def one(mod):
        try:
            return mod.NAME, mod.search(pattern, project), None
        except Exception as exc:  # a corrupt DB, a locked file, a schema change
            return mod.NAME, [], exc

    with ThreadPoolExecutor(max_workers=len(sources)) as pool:
        for name, found, error in pool.map(one, sources):
            if error:
                failures.append((name, error))
            sessions += found

    return sessions, failures


def render(sessions: list, failures: list, limit: int) -> None:
    if not sessions:
        print("No matches found.")
        _print_failures(failures)
        return

    # Undated sessions (Cursor sometimes) sort last rather than crash.
    sessions.sort(key=lambda s: s.when or datetime.min, reverse=True)

    total = sum(len(s.matches) for s in sessions)
    per_source = {}
    for s in sessions:
        per_source[s.source] = per_source.get(s.source, 0) + 1
    tally = " · ".join(f"{name} {n}" for name, n in sorted(per_source.items()))
    print(f"\n🔍 {total} matches in {len(sessions)} sessions · {tally}\n")

    for session in sessions[:limit]:
        when = session.when.strftime("%Y-%m-%d %H:%M") if session.when else "unknown date"
        print(f"═══ {when} · {session.source} ═══")
        if session.project:
            print(f"Project: {session.project}")
        if session.resume:
            print(f"Resume:  {session.resume}")
        else:
            print(f"Chat id: {session.id}")
        if session.partial:
            print("Note:    user messages only — this agent does not log replies")
        print()

        for match in session.matches[:MAX_MATCHES_SHOWN]:
            icon = "👤" if match.role == "user" else "🤖"
            print(f"  {icon} {match.snippet[:SNIPPET_WIDTH]}")
            print()

        hidden = len(session.matches) - MAX_MATCHES_SHOWN
        if hidden > 0:
            print(f"  ... and {hidden} more matches in this session\n")

    remaining = len(sessions) - limit
    if remaining > 0:
        print(f"... and {remaining} more sessions (use --limit to see more)")

    _print_failures(failures)


def _print_failures(failures: list) -> None:
    for name, error in failures:
        print(f"⚠  {name}: unavailable ({type(error).__name__}: {error})", file=sys.stderr)


def open_session(session_id: str, dump: bool) -> None:
    """Resolve a session id to the transcript that holds it.

    Searching for the id would be the wrong tool: it scans message text, where
    the id never appears. Only the adapters that keep one addressable file per
    session can answer this, so the ones without `by_id` are skipped.
    """
    for mod in REGISTRY:
        finder = getattr(mod, "by_id", None)
        if finder is None:
            continue
        session = finder(session_id)
        if session is None:
            continue

        when = session.when.strftime("%Y-%m-%d %H:%M") if session.when else "unknown date"
        print(f"\n═══ {when} · {session.source} ═══")
        if session.project:
            print(f"Project:    {session.project}")
        print(f"Transcript: {session.path}")
        if session.resume:
            print(f"Resume:     {session.resume}")

        if not dump:
            print("\nRead the transcript above, or re-run with --dump to print it here.\n")
            return

        print()
        for role, text in getattr(mod, "transcript")(session):
            icon = "👤" if role == "user" else "🤖"
            print(f"{icon} {text}\n")
        return

    sys.exit(f"no session with id {session_id!r} in any source that indexes sessions by id")


def list_sources() -> None:
    print()
    for mod in REGISTRY:
        try:
            n = mod.count()
        except Exception as exc:
            print(f"  {mod.NAME:<10} unavailable ({type(exc).__name__})")
            continue
        label = f"{n} sessions" if n else "no local history"
        print(f"  {mod.NAME:<10} {label}")
    print()


def main() -> None:
    parser = argparse.ArgumentParser(
        prog="recall", description="Search every coding agent's conversation history."
    )
    parser.add_argument("query", nargs="?", help="search query (regex, case-insensitive)")
    parser.add_argument(
        "--from", "-f", dest="sources", help="restrict to sources, e.g. claude,codex"
    )
    parser.add_argument("--project", "-p", help="filter by project path substring")
    parser.add_argument("--limit", "-l", type=int, default=20, help="max sessions to show")
    parser.add_argument(
        "--session", "-s", metavar="ID", help="open one session by its id instead of searching"
    )
    parser.add_argument(
        "--dump", action="store_true", help="with --session, print the whole conversation"
    )
    parser.add_argument(
        "--sources", action="store_true", dest="show_sources", help="list sources and exit"
    )
    parser.add_argument(
        "--rebuild", action="store_true", help="drop the local text cache and rebuild it"
    )
    args = parser.parse_args()

    if args.rebuild:
        cache.clear()
        print("cache cleared; the next search rebuilds it")
        if not args.query:
            return

    if args.show_sources:
        list_sources()
        return
    if args.session:
        open_session(args.session, args.dump)
        return
    if not args.query:
        parser.error("a query is required (or use --session / --sources)")

    try:
        pattern = re.compile(args.query, re.IGNORECASE)
    except re.error as exc:
        sys.exit(f"bad regex: {exc}")

    sessions, failures = run(parse_sources(args.sources), pattern, args.project)
    render(sessions, failures, args.limit)


if __name__ == "__main__":
    main()
