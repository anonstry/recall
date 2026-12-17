//! The Claude source and its cache, as Python's TestClaudeCache, TestClaudeSubagents,
//! TestReadOnlyCache, TestTextIndex, TestParallelSearch and TestCacheSchema check them.

mod common;

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::time::Duration;

use common::{Locked, Workspace, fixture, search, user_line, write_lines, write_turns};
use recall::cache::{self, FillPlan, TextIndex};
use recall::report::render;
use recall::session::{Session, name_of, parse_iso};
use recall::sources::Source;
use recall::sources::claude::{Claude, SlicePlan};
use serde_json::json;

/// (seq, text) of every cached turn of one file, in order, after a search syncs it.
fn cached(workspace: &Workspace, file: &std::path::Path) -> Vec<(i64, String)> {
    search(&workspace.claude(), "nginx", None);
    let connection = cache::open(&workspace.cache(), "claude").unwrap();
    let mut statement = connection.prepare("SELECT seq, text FROM msg WHERE path = ? ORDER BY seq").unwrap();
    statement
        .query_map([file.to_string_lossy()], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn pairs(items: &[(i64, &str)]) -> Vec<(i64, String)> {
    items.iter().map(|(seq, text)| (*seq, text.to_string())).collect()
}

// ---- TestClaudeCache ------------------------------------------------------

#[test]
fn a_message_appended_after_the_first_sync_is_found() {
    let workspace = Workspace::new();
    let session = workspace.harbor().join("s1.jsonl");
    write_turns(&session, &["the nginx 401"]);
    assert_eq!(search(&workspace.claude(), "nginx", None)[0].matches.len(), 1);

    // A live session grows; mtime and size both move, so the file is re-read.
    write_turns(&session, &["the nginx 401", "nginx again"]);
    assert_eq!(search(&workspace.claude(), "nginx", None)[0].matches.len(), 2);
}

#[test]
fn an_untouched_file_is_not_re_read() {
    let workspace = Workspace::new();
    let session = workspace.harbor().join("s1.jsonl");
    write_turns(&session, &["the nginx 401"]);
    search(&workspace.claude(), "nginx", None);

    // Sabotage the source: if the cache re-read it, the hit would vanish.
    // Size and mtime must end up as they were, so restore the size first.
    let before = fs::metadata(&session).unwrap();
    fs::write(&session, json!({"type": "user", "message": {"content": []}}).to_string()).unwrap();
    let file = OpenOptions::new().write(true).open(&session).unwrap();
    file.set_len(before.len()).unwrap();
    file.set_modified(before.modified().unwrap()).unwrap();
    drop(file);

    assert_eq!(search(&workspace.claude(), "nginx", None).len(), 1); // served from cache, as designed
}

#[test]
fn a_deleted_session_leaves_the_cache() {
    let workspace = Workspace::new();
    let session = workspace.harbor().join("s1.jsonl");
    write_turns(&session, &["the nginx 401"]);
    assert_eq!(search(&workspace.claude(), "nginx", None).len(), 1);

    fs::remove_file(&session).unwrap();
    assert!(search(&workspace.claude(), "nginx", None).is_empty());
}

#[test]
fn project_filter_uses_the_decoded_path() {
    let workspace = Workspace::new();
    write_turns(&workspace.harbor().join("s1.jsonl"), &["the nginx 401"]);
    assert_eq!(search(&workspace.claude(), "nginx", Some("harbor")).len(), 1);
    assert_eq!(search(&workspace.claude(), "nginx", Some("lantern")).len(), 0);
}

#[test]
fn a_grown_file_is_read_only_past_the_lines_already_cached() {
    let workspace = Workspace::new();
    let session = workspace.harbor().join("s1.jsonl");
    fs::write(&session, user_line("nginx one") + &user_line("nginx two")).unwrap();
    search(&workspace.claude(), "nginx", None);

    // Garble the cached lines in place, keeping their length, then append: a
    // sync that read from the start would lose the two first turns.
    let garbled = "x".repeat(fs::metadata(&session).unwrap().len() as usize - 1) + "\n";
    fs::write(&session, garbled + &user_line("nginx three")).unwrap();

    assert_eq!(search(&workspace.claude(), "nginx", None)[0].matches.len(), 3);
    assert_eq!(cached(&workspace, &session), pairs(&[(0, "nginx one"), (1, "nginx two"), (2, "nginx three")]));
}

#[test]
fn a_line_still_being_written_is_read_whole_on_the_next_sync() {
    let workspace = Workspace::new();
    let session = workspace.harbor().join("s1.jsonl");
    let whole = user_line("nginx second");
    fs::write(&session, user_line("nginx first") + &whole[..20]).unwrap();
    assert_eq!(search(&workspace.claude(), "nginx", None)[0].matches.len(), 1);

    OpenOptions::new().append(true).open(&session).unwrap().write_all(&whole.as_bytes()[20..]).unwrap();
    assert_eq!(cached(&workspace, &session), pairs(&[(0, "nginx first"), (1, "nginx second")]));
}

#[test]
fn a_shrunk_file_is_read_again_from_the_start() {
    let workspace = Workspace::new();
    let session = workspace.harbor().join("s1.jsonl");
    write_lines(&session, &["nginx one", "nginx two", "nginx three"]);
    search(&workspace.claude(), "nginx", None);

    write_lines(&session, &["nginx new"]);
    assert_eq!(cached(&workspace, &session), pairs(&[(0, "nginx new")]));
}

#[test]
fn a_file_rewritten_to_the_same_size_is_read_again() {
    let workspace = Workspace::new();
    let session = workspace.harbor().join("s1.jsonl");
    write_lines(&session, &["nginx aaa"]);
    search(&workspace.claude(), "nginx", None);
    let before = fs::metadata(&session).unwrap();

    write_lines(&session, &["nginx bbb"]);
    let file = OpenOptions::new().write(true).open(&session).unwrap();
    file.set_modified(before.modified().unwrap() + Duration::from_secs(5)).unwrap();
    drop(file);
    assert_eq!(cached(&workspace, &session), pairs(&[(0, "nginx bbb")]));
}

// The shape of a real Claude Code session, with the text made up.
// A line typed while a turn runs is a queued_command attachment, written after
// the tool result that delivered it, and never a user message.
fn said(term: &str) -> Vec<(String, Option<chrono::NaiveDateTime>, String)> {
    let workspace = Workspace::new();
    fs::write(workspace.harbor().join("s1.jsonl"), fixture("claude-typed-mid-turn.jsonl")).unwrap();
    search(&workspace.claude(), term, None)
        .into_iter()
        .flat_map(|session| session.matches)
        .map(|found| (found.role, found.when, found.snippet))
        .collect()
}

#[test]
fn a_line_typed_mid_turn_is_the_users_with_its_own_time() {
    let found = said("duas drawer");

    // Typed at 06:12:41; the tool result that delivered it came at 06:13:29.
    let roles_and_times: Vec<_> = found.iter().map(|(role, when, _)| (role.as_str(), *when)).collect();
    assert_eq!(roles_and_times, vec![("user", parse_iso("2026-11-12T06:12:41.103Z"))]);
    assert!(!found[0].2.contains("system-reminder")); // the prompt, not its rendered wrapper
}

#[test]
fn queued_lines_are_labelled_by_their_origin_and_images_stay_out() {
    // The same attachment carries task notifications, other agents' messages
    // and app events: each keeps its own label, and only the user's is "user".
    let found = said("drawer");

    let roles: Vec<&str> = found.iter().map(|(role, _, _)| role.as_str()).collect();
    assert_eq!(roles, ["user", "user", "system", "assistant", "system"]);
    assert!(found[1].2.contains("[Image #1] olha a drawer aberta"));
    assert!(said("iVBORw0KGgo").is_empty());
}

#[test]
fn every_turn_carries_the_time_it_was_said() {
    let found = said("menu do mobile|uma sidebar só");

    let roles_and_times: Vec<_> = found.iter().map(|(role, when, _)| (role.as_str(), *when)).collect();
    assert_eq!(
        roles_and_times,
        vec![("user", parse_iso("2026-11-12T06:10:02.000Z")), ("assistant", parse_iso("2026-11-12T06:13:41.000Z"))]
    );
}

#[test]
fn the_transcript_shows_a_line_typed_mid_turn_as_the_users() {
    let workspace = Workspace::new();
    fs::write(workspace.harbor().join("s1.jsonl"), fixture("claude-typed-mid-turn.jsonl")).unwrap();
    let claude = workspace.claude();

    let turns = claude.transcript(&claude.by_id("s1").unwrap().unwrap()).unwrap();

    assert!(turns.contains(&("user".to_string(), "e a sidebar tambem, nao era duas drawer, era uma so".to_string())));
}

// Shapes seen in real sessions (Claude Code, July to November 2026), text made up.
// Claude Code stores every one of these as a user turn.
#[test]
fn every_turn_says_who_produced_it() {
    let who_produced = [
        ("menu do mobile ficou torto", "user"),               // typed, origin human
        ("Sidebar.tsx", "tool"),                              // a tool result
        ("git status: clean", "tool"),                        // a tool result that carries...
        ("remover ela logo", "user"),                         // ...a line typed beside it (older Claude Code)
        ("continued from a previous conversation", "summary"), // the compaction summary
        ("Base directory for this skill", "system"),          // text Claude Code injects (isMeta)
        ("terminei o build", "assistant"),                    // another session's message
        ("task-id", "system"),                                // a task notification
        ("Request interrupted", "system"),                    // Esc pressed during a turn
        ("command-name", "user"),                             // a slash command typed
        ("Compacted the conversation", "tool"),               // that command's output
        ("tarefas pendentes", "user"),                        // typed before Claude Code wrote an origin
    ];
    let workspace = Workspace::new();
    fs::write(workspace.harbor().join("s1.jsonl"), fixture("claude-who-said-it.jsonl")).unwrap();

    for (term, role) in who_produced {
        let roles: Vec<String> =
            search(&workspace.claude(), term, None).into_iter().flat_map(|s| s.matches).map(|m| m.role).collect();
        assert_eq!(roles, [role], "{term}");
    }
}

// ---- TestClaudeSubagents --------------------------------------------------
// A subagent's conversation: <project>/<parent id>/subagents/agent-<id>.jsonl, a .meta.json beside it.

const PARENT: &str = "11111111-aaaa";

struct Subagent {
    workspace: Workspace,
    agent: std::path::PathBuf,
    meta: std::path::PathBuf,
}

impl Subagent {
    fn new() -> Subagent {
        let workspace = Workspace::new();
        let agent_directory = workspace.harbor().join(PARENT).join("subagents");
        fs::create_dir_all(&agent_directory).unwrap();
        Subagent { agent: agent_directory.join("agent-abc123.jsonl"), meta: agent_directory.join("agent-abc123.meta.json"), workspace }
    }

    fn line(kind: &str, text: &str) -> String {
        let content = if kind == "tool" {
            json!([{"type": "tool_result", "tool_use_id": "t", "content": text}])
        } else {
            json!([{"type": "text", "text": text}])
        };
        let role = if kind == "assistant" { "assistant" } else { "user" };
        json!({"type": role, "isSidechain": true, "agentId": "abc123", "message": {"content": content}}).to_string() + "\n"
    }

    fn write_agent(&self) {
        fs::write(
            &self.agent,
            Subagent::line("user", "brief: fix the nginx 401")
                + &Subagent::line("assistant", "looking at nginx")
                + &Subagent::line("tool", "nginx output"),
        )
        .unwrap();
        fs::write(&self.meta, json!({"agentType": "general-purpose", "description": "Fix nginx"}).to_string()).unwrap();
    }

    fn hits(&self, term: &str) -> Vec<Session> {
        search(&self.workspace.claude(), term, None)
    }
}

#[test]
fn tool_output_keeps_text_and_drops_images() {
    let subagent = Subagent::new();
    let screenshot = json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "iVBORnginxQmCC"}});
    let blocks = json!([{"type": "text", "text": "page 1 says nginx"}, screenshot]);
    let entry = json!({"type": "user", "isSidechain": true, "agentId": "abc123",
        "message": {"content": [{"type": "tool_result", "tool_use_id": "t", "content": blocks}]}});
    fs::write(&subagent.agent, Subagent::line("user", "brief") + &entry.to_string() + "\n").unwrap();
    fs::write(&subagent.meta, json!({"agentType": "general-purpose", "description": "Read"}).to_string()).unwrap();

    let sessions = subagent.hits("nginx");
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].matches.iter().map(|m| m.snippet.as_str()).collect::<Vec<_>>(), ["page 1 says nginx"]);
    assert!(subagent.hits("iVBOR").is_empty());
}

#[test]
fn a_subagent_file_is_synced_and_searchable_by_index_and_by_like() {
    let subagent = Subagent::new();
    subagent.write_agent();
    let by_index = subagent.hits("nginx");
    assert_eq!(by_index.iter().map(|s| s.matches.len()).collect::<Vec<_>>(), [3]);
    let connection = cache::open(&subagent.workspace.cache(), "claude").unwrap();
    assert!(TextIndex::CLAUDE.is_complete(&connection).unwrap());

    // A query with no literal of three letters cannot use the index, so it takes the LIKE path.
    assert!(TextIndex::CLAUDE.candidate_filter(&connection, "m", "ng.?n?x").unwrap().0.contains("LIKE"));
    assert!(TextIndex::CLAUDE.candidate_filter(&connection, "m", "nginx").unwrap().0.contains("msg_fts"));
    drop(connection);
    let by_like = subagent.hits("ng.?n?x");
    let shape = |sessions: &[Session]| -> Vec<(String, String)> {
        sessions[0].matches.iter().map(|m| (m.role.clone(), m.snippet.clone())).collect()
    };
    assert_eq!(shape(&by_like), shape(&by_index));
}

#[test]
fn the_brief_is_stored_and_shown_as_assistant_never_user() {
    let subagent = Subagent::new();
    subagent.write_agent();
    subagent.hits("nginx");
    let connection = cache::open(&subagent.workspace.cache(), "claude").unwrap();
    let roles: Vec<String> = connection
        .prepare("SELECT role FROM msg WHERE path = ? ORDER BY seq")
        .unwrap()
        .query_map([subagent.agent.to_string_lossy()], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(roles, ["assistant", "assistant", "tool"]);
}

#[test]
fn a_session_file_keeps_its_user_turn() {
    let subagent = Subagent::new();
    fs::write(subagent.workspace.harbor().join("s1.jsonl"), Subagent::line("user", "nginx from the user")).unwrap();
    assert_eq!(subagent.hits("nginx")[0].matches[0].role, "user");
}

#[test]
fn the_session_names_the_agent_the_parent_and_the_parent_resume() {
    let subagent = Subagent::new();
    subagent.write_agent();
    let session = &subagent.hits("nginx")[0];
    assert_eq!(session.id, "abc123");
    assert_eq!(session.project, name_of("/home/x/work/harbor"));
    assert_eq!(session.resume, format!("claude --resume {PARENT}"));
    assert_eq!(session.subagent, format!("\"Fix nginx\" (general-purpose) of session {PARENT}"));
}

#[test]
fn a_missing_or_broken_meta_file_still_works() {
    let subagent = Subagent::new();
    subagent.write_agent();
    fs::remove_file(&subagent.meta).unwrap();
    assert_eq!(subagent.hits("nginx")[0].subagent, format!("of session {PARENT}"));
    fs::write(&subagent.meta, "{not json").unwrap();
    assert_eq!(subagent.workspace.claude().by_id("abc123").unwrap().unwrap().subagent, format!("of session {PARENT}"));
}

#[test]
fn the_subagent_is_named_on_its_header_line() {
    let subagent = Subagent::new();
    subagent.write_agent();
    let (mut out, mut errors) = (Vec::new(), Vec::new());
    render(&mut out, &mut errors, subagent.hits("nginx"), &[], 20, Default::default()).unwrap();
    let out = String::from_utf8(out).unwrap();
    // The id is the one `--session` takes; `--session` prints the parent and its resume.
    assert!(out.contains(" · harbor · abc123 · 3 matches (2 assistant, 1 tool) · subagent \"Fix nginx\"\n"), "{out}");
    let session = subagent.workspace.claude().by_id("abc123").unwrap().unwrap();
    assert_eq!(session.subagent, format!("\"Fix nginx\" (general-purpose) of session {PARENT}"));
}

#[test]
fn by_id_opens_a_subagent_by_its_id_or_its_file_stem() {
    let subagent = Subagent::new();
    subagent.write_agent();
    let claude = subagent.workspace.claude();
    for given in ["abc123", "agent-abc123"] {
        let session = claude.by_id(given).unwrap().unwrap();
        assert_eq!(session.path, subagent.agent.to_string_lossy());
        assert_eq!(session.id, "abc123");
    }
    assert!(claude.by_id("nope").unwrap().is_none());
}

#[test]
fn the_transcript_of_a_subagent_has_no_user_turn() {
    let subagent = Subagent::new();
    subagent.write_agent();
    let claude = subagent.workspace.claude();
    let turns = claude.transcript(&claude.by_id("abc123").unwrap().unwrap()).unwrap();
    assert_eq!(turns.iter().map(|(role, _)| role.as_str()).collect::<Vec<_>>(), ["assistant", "assistant", "tool"]);
}

#[test]
fn a_grown_subagent_file_is_read_only_past_the_cached_lines() {
    let subagent = Subagent::new();
    fs::write(&subagent.agent, Subagent::line("user", "nginx one") + &Subagent::line("assistant", "nginx two")).unwrap();
    subagent.hits("nginx");

    // Garbled in place: a sync from the start would lose the two first turns.
    let garbled = "x".repeat(fs::metadata(&subagent.agent).unwrap().len() as usize - 1) + "\n";
    fs::write(&subagent.agent, garbled + &Subagent::line("assistant", "nginx three")).unwrap();
    assert_eq!(subagent.hits("nginx")[0].matches.len(), 3);
}

// ---- TestReadOnlyCache: a sandbox that can read the cache but not write to it

fn hit_counts(workspace: &Workspace, term: &str) -> std::collections::BTreeMap<String, usize> {
    search(&workspace.claude(), term, None).into_iter().map(|session| (session.id, session.matches.len())).collect()
}

fn counts(items: &[(&str, usize)]) -> std::collections::BTreeMap<String, usize> {
    items.iter().map(|(id, count)| (id.to_string(), *count)).collect()
}

#[test]
fn changes_after_the_last_sync_are_found_without_writing() {
    let workspace = Workspace::new();
    let project = workspace.harbor();
    write_turns(&project.join("s1.jsonl"), &["the nginx 401"]);
    write_turns(&project.join("s2.jsonl"), &["nginx on s2"]);
    assert_eq!(hit_counts(&workspace, "nginx"), counts(&[("s1", 1), ("s2", 1)]));
    let _locked = Locked::cache_of(&workspace);
    let stored = fs::metadata(workspace.cache().join("claude.db")).unwrap().modified().unwrap();

    write_turns(&project.join("s1.jsonl"), &["the nginx 401", "nginx again"]); // grew
    fs::remove_file(project.join("s2.jsonl")).unwrap(); // vanished
    write_turns(&project.join("s3.jsonl"), &["a new nginx"]); // born after the last sync

    assert_eq!(hit_counts(&workspace, "nginx"), counts(&[("s1", 2), ("s3", 1)]));
    assert_eq!(fs::metadata(workspace.cache().join("claude.db")).unwrap().modified().unwrap(), stored);
}

#[test]
fn the_overlay_leaves_the_index_on_disk_and_still_finds_everything() {
    let workspace = Workspace::new();
    let project = workspace.harbor();
    write_turns(&project.join("s1.jsonl"), &["the nginx 401", "NÃO deploy"]);
    assert_eq!(hit_counts(&workspace, "nginx"), counts(&[("s1", 1)]));
    let stored = rusqlite::Connection::open(workspace.cache().join("claude.db")).unwrap();
    let has_index: bool =
        stored.query_row("SELECT count(*) FROM sqlite_master WHERE name = 'msg_fts_data'", [], |row| row.get(0)).unwrap();
    assert!(has_index);
    drop(stored);
    let _locked = Locked::cache_of(&workspace);

    write_turns(&project.join("s1.jsonl"), &["the nginx 401", "NÃO deploy", "não deploy de novo"]);
    assert_eq!(hit_counts(&workspace, "não deploy"), counts(&[("s1", 2)]));

    let connection = cache::open(&workspace.cache(), "claude").unwrap();
    let mut copied: Vec<String> = connection
        .prepare("SELECT name FROM temp.sqlite_master WHERE type = 'table'")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    copied.sort();
    assert!(!TextIndex::CLAUDE.applies_to(&connection).unwrap());
    assert_eq!(copied, ["file", "msg_gone", "msg_new"]);
}

#[test]
fn no_stored_cache_still_searches() {
    let workspace = Workspace::new();
    fs::create_dir_all(workspace.cache()).unwrap();
    let _locked = Locked::cache_of(&workspace);
    write_turns(&workspace.harbor().join("s1.jsonl"), &["the nginx 401"]);
    assert_eq!(hit_counts(&workspace, "nginx"), counts(&[("s1", 1)]));
}

// ---- TestTextIndex: the index must find every row the LIKE filter finds, and stay true

const TURNS: [(&str, &[&str]); 3] = [
    ("s1.jsonl", &["Isso NÃO funciona", "não sei", "nao sem acento", "AÇÃO rápida", "o deploy feito"]),
    ("s2.jsonl", &["a ação de hoje", "o DEPLOY caiu", "refund please", "Cancel it now", "aspas \"citadas\" aqui"]),
    ("s3.jsonl", &["nada aqui", "jq -r .x", "deploy again", "refunds e cancels"]),
];

fn write_all(workspace: &Workspace) {
    for (name, texts) in TURNS {
        write_lines(&workspace.harbor().join(name), texts);
    }
}

fn turns_of(name: &str) -> Vec<&'static str> {
    TURNS.iter().find(|(file, _)| *file == name).unwrap().1.to_vec()
}

type Shape = Vec<(String, Vec<(String, String)>)>;

fn found_with(claude: &Claude, term: &str) -> Shape {
    let mut shape: Shape = search(claude, term, None)
        .into_iter()
        .map(|session| (session.id, session.matches.into_iter().map(|m| (m.role, m.snippet)).collect()))
        .collect();
    shape.sort();
    shape
}

fn found(workspace: &Workspace, term: &str) -> Shape {
    found_with(&workspace.claude(), term)
}

fn found_by_like(workspace: &Workspace, term: &str) -> Shape {
    let mut claude = workspace.claude();
    claude.index.answers_queries = false;
    found_with(&claude, term)
}

fn asks_the_index(workspace: &Workspace, term: &str) -> bool {
    let connection = cache::open(&workspace.cache(), "claude").unwrap();
    TextIndex::CLAUDE.candidate_filter(&connection, "m", term).unwrap().0.contains("MATCH")
}

/// rank 1 compares the index with the rows of msg; without it, only the index's own structure.
fn assert_index_true(connection: &rusqlite::Connection) {
    connection.execute("INSERT INTO msg_fts(msg_fts, rank) VALUES ('integrity-check', 1)", []).unwrap();
}

#[test]
fn the_index_returns_what_like_returns() {
    let workspace = Workspace::new();
    write_all(&workspace);
    for term in ["não", "NÃO", "ação", "deploy", "(refund|cancel)", "deploy|refund", "\"citadas\"", "ão de"] {
        let by_index = found(&workspace, term);
        assert!(asks_the_index(&workspace, term), "{term}");
        assert!(!by_index.is_empty(), "{term}");
        assert_eq!(by_index, found_by_like(&workspace, term), "{term}");
    }

    let snippets: Vec<String> = found(&workspace, "NÃO").into_iter().flat_map(|(_, matches)| matches).map(|(_, s)| s).collect();
    assert_eq!(snippets, ["Isso NÃO funciona", "não sei"]);
}

#[test]
fn a_literal_the_index_cannot_answer_for_uses_like() {
    let workspace = Workspace::new();
    write_all(&workspace);
    found(&workspace, "deploy");
    for term in ["jq|deploy", "jq", r"\d+"] {
        assert!(!asks_the_index(&workspace, term), "{term}");
    }
    assert_eq!(found(&workspace, "jq|deploy"), found_by_like(&workspace, "jq|deploy"));
    assert!(!found(&workspace, "jq|deploy").is_empty());
}

#[test]
fn a_letter_the_index_folds_otherwise_than_the_regex_uses_like() {
    // Python's test asks this of "ı", which Python's regex folds with "I"; the
    // Rust regex does not (the accepted Turkish difference), so it asks it of a
    // Georgian letter, whose Mtavruli capital the regex folds with it and
    // SQLite's trigram does not.
    let workspace = Workspace::new();
    write_all(&workspace);
    found(&workspace, "deploy");
    assert!(!asks_the_index(&workspace, "აxyz"));
    assert!(asks_the_index(&workspace, "ãxyz"));
}

#[test]
fn an_index_not_yet_complete_uses_like_and_still_finds_everything() {
    let workspace = Workspace::new();
    write_all(&workspace);
    let mut claude = workspace.claude();
    claude.fill = FillPlan { first_chunk_bytes: 30, budget: Some(Duration::ZERO), ..FillPlan::default() };
    let found_early = found_with(&claude, "deploy");
    assert!(!asks_the_index(&workspace, "deploy"));
    assert_eq!(found_early.iter().map(|(_, matches)| matches.len()).sum::<usize>(), 3);
    assert_eq!(found_early, found_by_like(&workspace, "deploy"));
}

#[test]
fn small_chunks_fill_it_and_inserts_and_deletes_keep_it_true() {
    let workspace = Workspace::new();
    write_all(&workspace);
    let claude = workspace.claude();
    let connection = cache::open(&workspace.cache(), "claude").unwrap();
    claude.sync(&connection).unwrap();
    let index = TextIndex::CLAUDE;
    let small = FillPlan { budget: Some(Duration::ZERO), first_chunk_bytes: 40, min_chunk_bytes: 40, ..FillPlan::default() };

    assert!(!index.fill(&connection, &small, None).unwrap());
    let mark: i64 = connection.query_row("SELECT mark FROM text_index_mark", [], |row| row.get(0)).unwrap();
    assert!(2 < mark && mark < 9, "a few turns of about 15 bytes each, mark {mark}");

    // Below and above the mark: a delete, a session that grew, one rewritten smaller.
    connection.execute("DELETE FROM msg WHERE rowid IN (2, 9)", []).unwrap();
    let mut grown = turns_of("s1.jsonl");
    grown.push("deploy appended");
    write_lines(&workspace.harbor().join("s1.jsonl"), &grown);
    write_lines(&workspace.harbor().join("s2.jsonl"), &["deploy rewritten"]);
    claude.sync(&connection).unwrap();

    let mut chunks = 1;
    while !index.fill(&connection, &small, None).unwrap() {
        chunks += 1;
    }
    assert!(chunks > 1);
    assert!(index.is_complete(&connection).unwrap());
    assert_index_true(&connection);

    // Complete now: the rows the triggers see are all below the mark, or the
    // next rowid, which may be one a delete just freed.
    connection.execute("DELETE FROM msg WHERE rowid = (SELECT max(rowid) FROM msg)", []).unwrap();
    let mut grown = turns_of("s3.jsonl");
    grown.push("deploy at the end");
    write_lines(&workspace.harbor().join("s3.jsonl"), &grown);
    claude.sync(&connection).unwrap();
    index.fill(&connection, &FillPlan { budget: None, ..FillPlan::default() }, None).unwrap();
    assert_index_true(&connection);
    drop(connection);

    assert_eq!(found(&workspace, "deploy"), found_by_like(&workspace, "deploy"));
    assert!(asks_the_index(&workspace, "deploy"));
}

#[test]
fn rebuild_builds_the_cache_and_the_whole_index() {
    let workspace = Workspace::new();
    write_all(&workspace);
    let mut claude = workspace.claude();
    claude.fill = FillPlan { first_chunk_bytes: 40, min_chunk_bytes: 40, ..FillPlan::default() };
    let mut said = Vec::new();
    claude.rebuild(&mut |line: &str| said.push(line.to_string())).unwrap();

    let connection = cache::open(&workspace.cache(), "claude").unwrap();
    assert!(TextIndex::CLAUDE.is_complete(&connection).unwrap());
    assert_index_true(&connection);
    assert!(said.iter().any(|line| line.contains("indexed")));
    assert!(said.last().unwrap().contains("ready"));
}

// ---- TestParallelSearch: slices searched in threads answer as one thread does

fn many_sessions() -> Workspace {
    let workspace = Workspace::new();
    for number in 0..6 {
        let turns: Vec<String> = (0..40)
            .map(|n| format!("turn {n} of s{number}: deploy {} jq", if n % 3 != 0 { "ok" } else { "ui broke" }))
            .collect();
        let turns: Vec<&str> = turns.iter().map(String::as_str).collect();
        write_lines(&workspace.harbor().join(format!("s{number}.jsonl")), &turns);
    }
    workspace
}

type Timed = Vec<(String, Vec<(String, String, Option<chrono::NaiveDateTime>)>)>;

fn shape(claude: &Claude, term: &str, project: Option<&str>) -> Timed {
    search(claude, term, project)
        .into_iter()
        .map(|session| (session.id, session.matches.into_iter().map(|m| (m.role, m.snippet, m.when)).collect()))
        .collect()
}

fn serially(workspace: &Workspace) -> Claude {
    let mut claude = workspace.claude();
    claude.slices = SlicePlan { threads_max: 1, ..SlicePlan::default() };
    claude
}

/// Small enough to split on 240 rows.
fn split_finely(workspace: &Workspace) -> Claude {
    let mut claude = workspace.claude();
    claude.slices = SlicePlan { threads_max: 8, rows_per_slice_min: 10 };
    assert!(claude.slices.threads_for(240) > 1, "the search would not split");
    claude
}

#[test]
fn the_index_path_answers_as_one_thread_does() {
    let workspace = many_sessions();
    for (term, project) in [("deploy ok", None), ("ui broke", None), ("ui broke", Some("harbor")), ("nothing here", None)] {
        let serial = shape(&serially(&workspace), term, project);
        if term == "nothing here" {
            assert!(serial.is_empty());
        } else {
            assert!(!serial.is_empty(), "{term}");
        }
        assert!(asks_the_index(&workspace, term), "{term}");
        assert_eq!(shape(&split_finely(&workspace), term, project), serial, "{term} {project:?}");
    }
}

#[test]
fn the_like_path_answers_as_one_thread_does() {
    let workspace = many_sessions();
    for term in ["jq", "ui|ok"] {
        // shorter than a trigram, or one blind branch
        let serial = shape(&serially(&workspace), term, None);
        assert!(!serial.is_empty());
        assert!(!asks_the_index(&workspace, term), "{term}");
        assert_eq!(shape(&split_finely(&workspace), term, None), serial, "{term}");
    }
}

#[test]
fn the_readonly_overlay_searches_on_its_own_connection_and_finds_everything() {
    let workspace = many_sessions();
    shape(&workspace.claude(), "deploy", None);
    let _locked = Locked::cache_of(&workspace);
    let found = shape(&split_finely(&workspace), "deploy ok", None);
    assert_eq!(found.iter().map(|(_, matches)| matches.len()).sum::<usize>(), 6 * 26);
    assert_eq!(found, shape(&serially(&workspace), "deploy ok", None));
}

// ---- TestCacheSchema ------------------------------------------------------

#[test]
fn a_schema_change_rebuilds_instead_of_serving_stale_rows() {
    let workspace = Workspace::new();
    let connection = cache::open(&workspace.cache(), "claude").unwrap();
    connection.execute("INSERT INTO file VALUES ('/x', 1.0, 1, '/p')", []).unwrap();
    // A cache written by another version of the layout.
    connection.execute_batch(&format!("PRAGMA user_version = {}", cache::SCHEMA_VERSION - 1)).unwrap();
    drop(connection);

    let connection = cache::open(&workspace.cache(), "claude").unwrap();
    let rows: i64 = connection.query_row("SELECT count(*) FROM file", [], |row| row.get(0)).unwrap();
    assert_eq!(rows, 0);
}

#[test]
fn rebuild_drops_the_cache_and_leaves_a_sandbox_mount_point_alone() {
    let workspace = Workspace::new();
    drop(cache::open(&workspace.cache(), "claude").unwrap());
    fs::create_dir(workspace.cache().join(".git")).unwrap(); // sandboxes leave empty mount points here

    cache::clear(&workspace.cache()).unwrap();

    let left: Vec<String> =
        fs::read_dir(workspace.cache()).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(left, [".git"]);
}

#[test]
fn the_cache_python_writes_is_the_cache_rust_writes() {
    // The schema and the triggers, statement for statement: both versions share one file.
    let workspace = Workspace::new();
    drop(cache::open(&workspace.cache(), "claude").unwrap());
    let connection = rusqlite::Connection::open(workspace.cache().join("claude.db")).unwrap();
    let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap();
    let journal: String = connection.query_row("PRAGMA journal_mode", [], |row| row.get(0)).unwrap();
    let names: Vec<String> = connection
        .prepare("SELECT type || ' ' || name FROM sqlite_master WHERE name NOT LIKE 'msg_fts_%' OR type = 'trigger' ORDER BY name")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(version, cache::SCHEMA_VERSION);
    assert_eq!(journal, "wal");
    assert_eq!(
        names,
        [
            "table file",
            "table msg",
            "table msg_fts",
            "trigger msg_fts_delete",
            "trigger msg_fts_insert",
            "trigger msg_fts_update",
            "index msg_path",
            "index sqlite_autoindex_file_1",
            "index sqlite_autoindex_text_index_mark_1",
            "table text_index_mark",
        ]
    );
}
