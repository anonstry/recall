"""Adapter registry. Adding an agent means adding a module and a line here."""

from . import claude, codex, cursor, gemini, opencode

REGISTRY = [claude, cursor, opencode, codex, gemini]
BY_NAME = {mod.NAME: mod for mod in REGISTRY}
