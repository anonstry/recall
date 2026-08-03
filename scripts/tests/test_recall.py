#!/usr/bin/env python3
"""Tests for recall. Run: python3 -m unittest discover -s tests -t ."""

import hashlib
import json
import re
import sqlite3
import sys
import tempfile
import unittest
from datetime import datetime
from pathlib import Path
from types import SimpleNamespace

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import recall
from adapters import cache, claude, codex, cursor, gemini
from adapters._common import Session, like_clause, like_prefilters, parse_iso


def fake_adapter(name, sessions=None, error=None):
    def search(pattern, project):
        if error:
            raise error
        return sessions or []

    return SimpleNamespace(NAME=name, search=search, count=lambda: 0)


class TestFanOut(unittest.TestCase):
    def test_one_broken_source_does_not_sink_the_others(self):
        good = fake_adapter("good", [Session(source="good", id="1")])
        broken = fake_adapter("broken", error=RuntimeError("db is locked"))

        sessions, failures = recall.run([good, broken], re.compile("x"), None)

        self.assertEqual([s.source for s in sessions], ["good"])
        self.assertEqual(len(failures), 1)
        self.assertEqual(failures[0][0], "broken")

    def test_sessions_merge_into_one_timeline_newest_first(self):
        old = fake_adapter("a", [Session(source="a", id="old", when=datetime(2026, 1, 1))])
        new = fake_adapter("b", [Session(source="b", id="new", when=datetime(2026, 6, 1))])

        sessions, _ = recall.run([old, new], re.compile("x"), None)
        sessions.sort(key=lambda s: s.when or datetime.min, reverse=True)

        self.assertEqual([s.id for s in sessions], ["new", "old"])

    def test_undated_session_sorts_last_instead_of_crashing(self):
        undated = Session(source="cursor", id="u", when=None)
        dated = Session(source="claude", id="d", when=datetime(2026, 1, 1))

        merged = sorted([undated, dated], key=lambda s: s.when or datetime.min, reverse=True)

        self.assertEqual([s.id for s in merged], ["d", "u"])


class TestCommon(unittest.TestCase):
    def test_prefilter_picks_longest_literal_run(self):
        self.assertEqual(like_prefilters("nginx.{0,20}401"), ["nginx"])

    def test_prefilter_is_empty_for_pure_regex(self):
        # \d is a class; taking the "d" would reject files with no letter d.
        self.assertEqual(like_prefilters(r"\d+\s*"), [])

    def test_prefilter_drops_a_character_an_optional_quantifier_may_skip(self):
        # "colou" would reject a file containing only "color", which matches.
        self.assertEqual(like_prefilters("colou?r"), ["colo"])
        self.assertEqual(like_prefilters("ab*c"), ["a"])

    def test_prefilter_keeps_a_character_that_plus_still_requires(self):
        self.assertEqual(like_prefilters("nginx+"), ["nginx"])

    def test_prefilter_ignores_char_classes_groups_and_counts(self):
        self.assertEqual(like_prefilters("(foo|bar)deploy"), ["deploy"])
        self.assertEqual(like_prefilters("[abc]otherproject"), ["otherproject"])
        self.assertEqual(like_prefilters("nginx.{0,20}401"), ["nginx"])

    def test_every_branch_of_a_top_level_alternation_is_kept(self):
        # Filtering by one branch drops the rows that only the other one matches.
        self.assertEqual(like_prefilters("statusline|jq"), ["statusline", "jq"])
        self.assertEqual(like_prefilters("a|b|c"), ["a", "b", "c"])

    def test_one_blind_branch_disables_the_filter_entirely(self):
        # \d+ constrains nothing, so any row could match through that branch.
        self.assertEqual(like_prefilters(r"deploy|\d+"), [])

    def test_alternation_inside_a_group_still_yields_the_required_literal(self):
        # The group is optional-ish, "deploy" is not: it must be there.
        self.assertEqual(like_prefilters("(foo|bar)deploy"), ["deploy"])

    def test_an_escaped_pipe_is_not_a_branch(self):
        # One branch, whose longest literal run stops at the escaped pipe.
        self.assertEqual(like_prefilters(r"deploy\|x"), ["deploy"])

    def test_a_pipe_inside_a_character_class_is_not_a_branch(self):
        self.assertEqual(like_prefilters("[|]otherproject"), ["otherproject"])

    def test_repeated_branches_are_not_queried_twice(self):
        self.assertEqual(like_prefilters("erro|erro"), ["erro"])

    def test_like_clause_ors_the_branches_and_escapes_them(self):
        sql, params = like_clause("m.text", "statusline|jq")
        self.assertEqual(sql.count("LIKE"), 2)
        self.assertIn(" OR ", sql)
        self.assertEqual(params, ["%statusline%", "%jq%"])

    def test_like_clause_is_empty_when_nothing_can_be_pushed_down(self):
        self.assertEqual(like_clause("m.text", r"\d+"), ("", []))

    def test_like_clause_escapes_wildcards_in_the_literal(self):
        _sql, params = like_clause("m.text", "100%")
        self.assertEqual(params, [r"%100\%%"])

    def test_parse_iso_normalises_aware_and_naive_to_comparable(self):
        aware = parse_iso("2026-07-09T07:27:54.039Z")
        naive = parse_iso("2026-07-09T07:27:54")
        self.assertIsNone(aware.tzinfo)
        self.assertLess(datetime.min, min(aware, naive))  # comparable, no TypeError


class TestCodexAdapter(unittest.TestCase):
    def setUp(self):
        real = codex.SESSIONS
        self.addCleanup(lambda: setattr(codex, "SESSIONS", real))

    def test_reads_session_meta_and_user_assistant_messages(self):
        with tempfile.TemporaryDirectory() as tmp:
            day = Path(tmp) / "2026" / "07" / "09"
            day.mkdir(parents=True)
            f = day / "rollout-2026-07-09T04-27-53-abc.jsonl"
            f.write_text(
                "\n".join(
                    [
                        json.dumps({
                            "type": "session_meta",
                            "payload": {
                                "session_id": "abc",
                                "cwd": "/home/x/work/myproject",
                                "timestamp": "2026-07-09T07:27:53.891Z",
                            },
                        }),
                        json.dumps({
                            "type": "response_item",
                            "payload": {
                                "type": "message",
                                "role": "developer",
                                "content": [{"type": "input_text", "text": "nginx scaffolding"}],
                            },
                        }),
                        json.dumps({
                            "type": "response_item",
                            "payload": {
                                "type": "message",
                                "role": "user",
                                "content": [{"type": "input_text", "text": "the nginx 401 again"}],
                            },
                        }),
                    ]
                )
            )
            codex.SESSIONS = Path(tmp)
            sessions = codex.search(re.compile("nginx", re.I), None)

        self.assertEqual(len(sessions), 1)
        session = sessions[0]
        self.assertEqual(session.id, "abc")
        self.assertEqual(session.project, "myproject")
        self.assertEqual(session.resume, "codex resume abc")
        # The developer-role scaffolding matched "nginx" but must not be a hit.
        self.assertEqual([m.role for m in session.matches], ["user"])

    def test_by_id_finds_the_rollout_whose_name_ends_in_that_uuid(self):
        with tempfile.TemporaryDirectory() as tmp:
            day = Path(tmp) / "2026" / "07" / "08"
            day.mkdir(parents=True)
            wanted = day / "rollout-2026-07-08T22-06-59-019f4469-e771.jsonl"
            wanted.write_text(
                json.dumps({
                    "type": "session_meta",
                    "payload": {"session_id": "019f4469-e771", "cwd": "/home/x/work/myproject"},
                })
            )
            (day / "rollout-2026-07-08T09-00-00-other-uuid.jsonl").write_text("{}")
            codex.SESSIONS = Path(tmp)

            session = codex.by_id("019f4469-e771")
            self.assertEqual(session.path, str(wanted))
            self.assertEqual(session.project, "myproject")
            self.assertEqual(session.resume, "codex resume 019f4469-e771")

    def test_by_id_prefers_session_meta_over_the_filename(self):
        # The uuid in the name is a suffix of the real id; session_meta is the source.
        with tempfile.TemporaryDirectory() as tmp:
            day = Path(tmp) / "2026" / "07" / "08"
            day.mkdir(parents=True)
            (day / "rollout-2026-07-08T22-06-59-abc.jsonl").write_text(
                json.dumps({"type": "session_meta", "payload": {"session_id": "abc", "cwd": "/x"}})
            )
            codex.SESSIONS = Path(tmp)
            self.assertEqual(codex.by_id("abc").id, "abc")

    def test_by_id_is_none_when_no_rollout_carries_the_id(self):
        with tempfile.TemporaryDirectory() as tmp:
            codex.SESSIONS = Path(tmp)
            self.assertIsNone(codex.by_id("no-such-id"))

    def test_transcript_yields_user_and_assistant_but_not_scaffolding(self):
        with tempfile.TemporaryDirectory() as tmp:
            day = Path(tmp) / "2026" / "07" / "08"
            day.mkdir(parents=True)
            f = day / "rollout-2026-07-08T22-06-59-abc.jsonl"
            f.write_text(
                "\n".join([
                    json.dumps({"type": "session_meta", "payload": {"session_id": "abc"}}),
                    json.dumps({
                        "type": "response_item",
                        "payload": {
                            "type": "message",
                            "role": "developer",
                            "content": [{"type": "input_text", "text": "scaffolding"}],
                        },
                    }),
                    json.dumps({
                        "type": "response_item",
                        "payload": {
                            "type": "message",
                            "role": "user",
                            "content": [{"type": "input_text", "text": "oi"}],
                        },
                    }),
                    json.dumps({
                        "type": "response_item",
                        "payload": {
                            "type": "message",
                            "role": "assistant",
                            "content": [{"type": "output_text", "text": "ola"}],
                        },
                    }),
                ])
            )
            codex.SESSIONS = Path(tmp)
            turns = list(codex.transcript(codex.by_id("abc")))

        self.assertEqual(turns, [("user", "oi"), ("assistant", "ola")])

    def test_project_filter_matches_on_full_cwd(self):
        with tempfile.TemporaryDirectory() as tmp:
            day = Path(tmp) / "2026" / "07" / "09"
            day.mkdir(parents=True)
            (day / "rollout-x.jsonl").write_text(
                json.dumps({
                    "type": "session_meta",
                    "payload": {"session_id": "s", "cwd": "/home/x/work/myproject"},
                })
                + "\n"
                + json.dumps({
                    "type": "response_item",
                    "payload": {
                        "type": "message",
                        "role": "user",
                        "content": [{"type": "input_text", "text": "hello"}],
                    },
                })
            )
            codex.SESSIONS = Path(tmp)
            self.assertEqual(len(codex.search(re.compile("hello"), "myproject")), 1)
            self.assertEqual(len(codex.search(re.compile("hello"), "otherproject")), 0)


class TestGeminiAdapter(unittest.TestCase):
    """Gemini has no history on this machine, so the fixture is the only proof."""

    def setUp(self):
        # These tests point module globals at fixtures; put them back afterwards
        # so one test cannot leak its stubs into the next.
        real_tmp, real_map = gemini.TMP, gemini.hash_to_path

        def restore():
            gemini.TMP, gemini.hash_to_path = real_tmp, real_map

        self.addCleanup(restore)

    def _tmpdir(self, root, project_path):
        digest = hashlib.sha256(project_path.encode()).hexdigest()
        d = Path(root) / digest
        d.mkdir(parents=True)
        return d

    def test_logs_are_user_only_and_flagged_partial(self):
        with tempfile.TemporaryDirectory() as tmp:
            d = self._tmpdir(tmp, "/home/x/work/myproject")
            (d / "logs.json").write_text(
                json.dumps([
                    {
                        "sessionId": "s1",
                        "messageId": 0,
                        "timestamp": "2026-07-09T07:27:54.039Z",
                        "type": "user",
                        "message": "why the nginx 401",
                    }
                ])
            )
            gemini.TMP = Path(tmp)
            gemini.hash_to_path = lambda: {d.name: "/home/x/work/myproject"}

            sessions = gemini.search(re.compile("nginx", re.I), None)

        self.assertEqual(len(sessions), 1)
        self.assertTrue(sessions[0].partial)
        self.assertEqual(sessions[0].project, "myproject")
        self.assertEqual([m.role for m in sessions[0].matches], ["user"])

    def test_saved_checkpoint_is_complete_and_not_partial(self):
        with tempfile.TemporaryDirectory() as tmp:
            d = self._tmpdir(tmp, "/home/x/work/myproject")
            (d / "checkpoint-bug.json").write_text(
                json.dumps({
                    "history": [
                        {"role": "user", "parts": [{"text": "why the nginx 401"}]},
                        {"role": "model", "parts": [{"text": "nginx forwards the wrong proto"}]},
                    ]
                })
            )
            gemini.TMP = Path(tmp)
            gemini.hash_to_path = lambda: {d.name: "/home/x/work/myproject"}

            sessions = gemini.search(re.compile("nginx", re.I), None)

        self.assertEqual(len(sessions), 1)
        self.assertFalse(sessions[0].partial)
        self.assertEqual([m.role for m in sessions[0].matches], ["user", "assistant"])
        self.assertIn("/chat resume bug", sessions[0].resume)

    def test_unknown_hash_degrades_instead_of_failing(self):
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp) / ("f" * 64)
            d.mkdir(parents=True)
            (d / "logs.json").write_text(
                json.dumps([{"sessionId": "s", "type": "user", "message": "nginx"}])
            )
            gemini.TMP = Path(tmp)
            gemini.hash_to_path = lambda: {}

            sessions = gemini.search(re.compile("nginx"), None)

        self.assertEqual(len(sessions), 1)
        self.assertIn("unknown", sessions[0].project)


class CacheTestCase(unittest.TestCase):
    """Point the cache and the source at throwaway dirs, restore afterwards."""

    def use_tmp_cache(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        real = cache.CACHE_DIR
        cache.CACHE_DIR = Path(tmp.name) / "cache"
        self.addCleanup(lambda: setattr(cache, "CACHE_DIR", real))
        return Path(tmp.name)


class TestClaudeCache(CacheTestCase):
    def setUp(self):
        real = claude.PROJECTS
        self.addCleanup(lambda: setattr(claude, "PROJECTS", real))
        root = self.use_tmp_cache()
        claude.PROJECTS = root / "projects"
        self.session = claude.PROJECTS / "-home-x-work-myproject" / "s1.jsonl"
        self.session.parent.mkdir(parents=True)

    def _write(self, texts):
        self.session.write_text(
            "\n".join(
                json.dumps({"type": "user", "message": {"content": [{"type": "text", "text": t}]}})
                for t in texts
            )
        )

    def _hits(self, term="nginx"):
        return claude.search(re.compile(term, re.I), None)

    def test_a_message_appended_after_the_first_sync_is_found(self):
        self._write(["the nginx 401"])
        self.assertEqual(len(self._hits()[0].matches), 1)

        # A live session grows; mtime and size both move, so the file is re-read.
        self._write(["the nginx 401", "nginx again"])
        self.assertEqual(len(self._hits()[0].matches), 2)

    def test_an_untouched_file_is_not_re_read(self):
        self._write(["the nginx 401"])
        self._hits()

        # Sabotage the source: if the cache re-read it, the hit would vanish.
        # Size and mtime must end up as they were, so restore the size FIRST —
        # truncate() stamps a new mtime, and doing it after utime() would undo it.
        import os

        stat = self.session.stat()
        self.session.write_text(json.dumps({"type": "user", "message": {"content": []}}))
        os.truncate(self.session, stat.st_size)
        os.utime(self.session, (stat.st_atime, stat.st_mtime))

        self.assertEqual(len(self._hits()), 1)  # served from cache, as designed

    def test_a_deleted_session_leaves_the_cache(self):
        self._write(["the nginx 401"])
        self.assertEqual(len(self._hits()), 1)

        self.session.unlink()
        self.assertEqual(self._hits(), [])

    def test_project_filter_uses_the_decoded_path(self):
        self._write(["the nginx 401"])
        self.assertEqual(len(claude.search(re.compile("nginx"), "myproject")), 1)
        self.assertEqual(len(claude.search(re.compile("nginx"), "otherproject")), 0)


class TestCursorCache(CacheTestCase):
    def setUp(self):
        real = cursor.DB
        self.addCleanup(lambda: setattr(cursor, "DB", real))
        root = self.use_tmp_cache()
        cursor.DB = root / "state.vscdb"
        conn = sqlite3.connect(cursor.DB)
        conn.execute("CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value TEXT)")
        conn.commit()
        conn.close()

    def _put(self, key, value):
        conn = sqlite3.connect(cursor.DB)
        conn.execute("INSERT OR REPLACE INTO cursorDiskKV VALUES (?,?)", (key, json.dumps(value)))
        conn.commit()
        conn.close()

    def _bubble(self, composer, bubble_id, text, type_=1):
        self._put(f"bubbleId:{composer}:{bubble_id}", {"text": text, "type": type_})

    def _hits(self, term="nginx"):
        return cursor.search(re.compile(term, re.I), None)

    def test_new_bubbles_appear_on_the_next_search(self):
        self._bubble("c1", "b1", "the nginx 401")
        self._put("composerData:c1", {"createdAt": 1_700_000_000_000})
        self.assertEqual(len(self._hits()[0].matches), 1)

        self._bubble("c1", "b2", "nginx again")
        self.assertEqual(len(self._hits()[0].matches), 2)

    def test_a_pruned_bubble_disappears(self):
        self._bubble("c1", "b1", "the nginx 401")
        self._bubble("c1", "b2", "nginx again")
        self.assertEqual(len(self._hits()[0].matches), 2)

        conn = sqlite3.connect(cursor.DB)
        conn.execute("DELETE FROM cursorDiskKV WHERE key = 'bubbleId:c1:b2'")
        conn.commit()
        conn.close()

        self.assertEqual(len(self._hits()[0].matches), 1)

    def test_role_and_date_come_from_the_source(self):
        self._bubble("c1", "b1", "nginx from me", type_=1)
        self._bubble("c1", "b2", "nginx from model", type_=2)
        self._put("composerData:c1", {"createdAt": 1_700_000_000_000})

        session = self._hits()[0]
        self.assertEqual({m.role for m in session.matches}, {"user", "assistant"})
        self.assertEqual(session.when, datetime.fromtimestamp(1_700_000_000))


class TestCacheSchema(CacheTestCase):
    def test_a_schema_bump_rebuilds_instead_of_serving_stale_rows(self):
        self.use_tmp_cache()
        conn = cache.open_cache("claude")
        conn.execute("INSERT INTO file VALUES ('/x', 1.0, 1, '/p')")
        conn.commit()
        conn.close()

        real = cache.SCHEMA_VERSION
        self.addCleanup(lambda: setattr(cache, "SCHEMA_VERSION", real))
        cache.SCHEMA_VERSION = real + 1

        conn = cache.open_cache("claude")
        rows = conn.execute("SELECT COUNT(*) FROM file").fetchone()[0]
        conn.close()
        self.assertEqual(rows, 0)


if __name__ == "__main__":
    unittest.main()
