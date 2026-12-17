//! Cursor, Codex, Gemini, Grok and Grok Bot, as Python's TestCursorCache,
//! TestReadOnlyCursorCache, TestCodexAdapter, TestGeminiAdapter, TestGrokAdapter
//! and TestGrokBotAdapter check them. OpenCode had no Python test; its own are at the end.

mod common;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use common::{Locked, Workspace};
use recall::hidden_models::HiddenModels;
use recall::pattern::Pattern;
use recall::session::{Session, local_time_of_timestamp};
use recall::sources::Source;
use recall::sources::codex::Codex;
use recall::sources::cursor::Cursor;
use recall::sources::gemini::Gemini;
use recall::sources::grok::Grok;
use recall::sources::grokbot::GrokBot;
use recall::sources::prime::Prime;
use recall::sources::project_paths::{ProjectRoots, hex_sha256};
use serde_json::{Value, json};

fn search(source: &dyn Source, term: &str, project: Option<&str>) -> Vec<Session> {
    source.search(&Pattern::new(term).unwrap(), project).unwrap()
}

fn roles(session: &Session) -> Vec<&str> {
    session.matches.iter().map(|found| found.role.as_str()).collect()
}

fn lines(entries: &[Value]) -> String {
    entries.iter().map(Value::to_string).collect::<Vec<_>>().join("\n")
}

// ---- Cursor ---------------------------------------------------------------

struct CursorStore {
    workspace: Workspace,
}

impl CursorStore {
    fn new() -> CursorStore {
        let store = CursorStore { workspace: Workspace::new() };
        fs::create_dir_all(store.database().parent().unwrap()).unwrap();
        let connection = rusqlite::Connection::open(store.database()).unwrap();
        connection.execute("CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value TEXT)", []).unwrap();
        store
    }

    fn database(&self) -> PathBuf {
        self.workspace.home().join(".config/Cursor/User/globalStorage/state.vscdb")
    }

    fn cursor(&self) -> Cursor {
        Cursor::new(self.workspace.home(), self.workspace.cache())
    }

    fn put(&self, key: &str, value: Value) {
        let connection = rusqlite::Connection::open(self.database()).unwrap();
        connection.execute("INSERT OR REPLACE INTO cursorDiskKV VALUES (?, ?)", (key, value.to_string())).unwrap();
    }

    fn bubble(&self, composer: &str, bubble: &str, text: &str, kind: i64) {
        self.put(&format!("bubbleId:{composer}:{bubble}"), json!({"text": text, "type": kind}));
    }

    fn delete(&self, key: &str) {
        let connection = rusqlite::Connection::open(self.database()).unwrap();
        connection.execute("DELETE FROM cursorDiskKV WHERE key = ?", [key]).unwrap();
    }

    fn hits(&self) -> Vec<Session> {
        search(&self.cursor(), "nginx", None)
    }
}

#[test]
fn new_bubbles_appear_on_the_next_search() {
    let store = CursorStore::new();
    store.bubble("c1", "b1", "the nginx 401", 1);
    store.put("composerData:c1", json!({"createdAt": 1_700_000_000_000i64}));
    assert_eq!(store.hits()[0].matches.len(), 1);

    store.bubble("c1", "b2", "nginx again", 1);
    assert_eq!(store.hits()[0].matches.len(), 2);
}

/// Sets the store's modification time; a delete keeps the file's size, since
/// SQLite keeps the freed page.
fn set_modified(file: &std::path::Path, time: std::time::SystemTime) {
    fs::File::options().write(true).open(file).unwrap().set_modified(time).unwrap();
}

#[test]
fn a_first_sync_longer_than_one_commit_keeps_every_bubble() {
    let store = CursorStore::new();
    let connection = rusqlite::Connection::open(store.database()).unwrap();
    connection.execute_batch("BEGIN").unwrap();
    for number in 0..45_000 {
        let text = if number % 9_000 == 0 { "the nginx 401" } else { "nothing here" };
        connection
            .execute("INSERT INTO cursorDiskKV VALUES (?, ?)", (format!("bubbleId:c{}:b{number}", number % 7), json!({"text": text, "type": 1}).to_string()))
            .unwrap();
    }
    connection.execute_batch("COMMIT").unwrap();
    drop(connection);

    let matches: usize = store.hits().iter().map(|session| session.matches.len()).sum();
    assert_eq!(matches, 5);
    let cached = rusqlite::Connection::open(store.workspace.cache().join("cursor.db")).unwrap();
    assert_eq!(cached.query_row("SELECT count(*) FROM bubble", [], |row| row.get::<_, i64>(0)).unwrap(), 45_000);
}

#[test]
fn rebuild_builds_the_cursor_and_codex_caches() {
    let store = CursorStore::new();
    store.bubble("c1", "b1", "the nginx 401", 1);
    let mut said = Vec::new();
    store.cursor().rebuild(&mut |line: &str| said.push(line.to_string())).unwrap();
    assert_eq!(said[0], "cursor: reading the store");
    assert!(said[1].starts_with("cursor: cache ready in"), "{said:?}");
    let cached = rusqlite::Connection::open(store.workspace.cache().join("cursor.db")).unwrap();
    assert_eq!(cached.query_row("SELECT count(*) FROM bubble", [], |row| row.get::<_, i64>(0)).unwrap(), 1);
}

#[test]
fn an_unchanged_store_is_not_read_again() {
    let store = CursorStore::new();
    store.bubble("c1", "b1", "the nginx 401", 1);
    let an_hour_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
    set_modified(&store.database(), an_hour_ago);
    assert_eq!(store.hits().len(), 1);

    // Same time, same size: the search trusts the cache, and still sees b1.
    let size = fs::metadata(store.database()).unwrap().len();
    store.delete("bubbleId:c1:b1");
    assert_eq!(fs::metadata(store.database()).unwrap().len(), size);
    set_modified(&store.database(), an_hour_ago);
    assert_eq!(store.hits().len(), 1);

    // A newer time: the search reads the store again.
    set_modified(&store.database(), an_hour_ago + std::time::Duration::from_secs(60));
    assert!(store.hits().is_empty());
}

#[test]
fn a_store_changed_a_moment_ago_is_read_again() {
    let store = CursorStore::new();
    store.bubble("c1", "b1", "the nginx 401", 1);
    let just_now = fs::metadata(store.database()).unwrap().modified().unwrap();
    assert_eq!(store.hits().len(), 1);

    // Its clock may not have moved since: the stamp of a fresh change is not kept.
    store.delete("bubbleId:c1:b1");
    set_modified(&store.database(), just_now);
    assert!(store.hits().is_empty());
}

#[test]
fn a_pruned_bubble_disappears() {
    let store = CursorStore::new();
    store.bubble("c1", "b1", "the nginx 401", 1);
    store.bubble("c1", "b2", "nginx again", 1);
    assert_eq!(store.hits()[0].matches.len(), 2);

    store.delete("bubbleId:c1:b2");
    assert_eq!(store.hits()[0].matches.len(), 1);
}

#[test]
fn role_and_date_come_from_the_source() {
    let store = CursorStore::new();
    store.bubble("c1", "b1", "nginx from me", 1);
    store.bubble("c1", "b2", "nginx from model", 2);
    store.put("composerData:c1", json!({"createdAt": 1_700_000_000_000i64}));

    let session = &store.hits()[0];
    let mut said = roles(session);
    said.sort();
    assert_eq!(said, ["assistant", "user"]);
    assert_eq!(session.when, local_time_of_timestamp(1_700_000_000.0));
    assert!(session.resume.is_empty());
}

#[test]
fn new_and_pruned_bubbles_without_writing() {
    let store = CursorStore::new();
    store.bubble("c1", "b1", "the nginx 401", 1);
    store.bubble("c1", "b2", "nginx again", 1);
    store.put("composerData:c1", json!({"createdAt": 1_700_000_000_000i64}));
    assert_eq!(store.hits()[0].matches.len(), 2);
    let _locked = Locked::cache_of(&store.workspace);

    store.delete("bubbleId:c1:b2");
    store.bubble("c1", "b3", "nginx third", 1);
    store.bubble("c1", "b4", "nginx fourth", 1);

    let session = &store.hits()[0];
    assert_eq!(session.matches.len(), 3);
    assert_eq!(session.when, local_time_of_timestamp(1_700_000_000.0));
}

#[test]
fn a_cursor_project_is_the_first_path_a_matching_message_names() {
    let store = CursorStore::new();
    store.bubble("c1", "b1", "nginx at /home/x/Documents/work/harbor/conf", 1);
    assert_eq!(store.hits()[0].project, "harbor");
    assert_eq!(search(&store.cursor(), "nginx", Some("lantern")).len(), 0);
}

// ---- Codex ----------------------------------------------------------------

fn codex_in(workspace: &Workspace) -> Codex {
    Codex::new(workspace.home(), workspace.cache())
}

fn codex_day(workspace: &Workspace, day: &str) -> PathBuf {
    let directory = workspace.home().join(".codex/sessions").join(day);
    fs::create_dir_all(&directory).unwrap();
    directory
}

fn meta(session_id: &str, cwd: &str) -> Value {
    json!({"type": "session_meta", "payload": {"session_id": session_id, "cwd": cwd, "timestamp": "2026-07-09T07:27:53.891Z"}})
}

fn said_in_codex(role: &str, text: &str) -> Value {
    let kind = if role == "assistant" { "output_text" } else { "input_text" };
    json!({"type": "response_item", "payload": {"type": "message", "role": role, "content": [{"type": kind, "text": text}]}})
}

#[test]
fn reads_session_meta_and_user_assistant_messages() {
    let workspace = Workspace::new();
    let day = codex_day(&workspace, "2026/07/09");
    fs::write(
        day.join("rollout-2026-07-09T04-27-53-abc.jsonl"),
        lines(&[meta("abc", "/home/x/work/harbor"), said_in_codex("developer", "nginx scaffolding"), said_in_codex("user", "the nginx 401 again")]),
    )
    .unwrap();

    let sessions = search(&codex_in(&workspace), "nginx", None);

    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, "abc");
    assert_eq!(sessions[0].project, "harbor");
    assert_eq!(sessions[0].resume, "codex resume abc");
    // The developer-role scaffolding matched "nginx" but must not be a hit.
    assert_eq!(roles(&sessions[0]), ["user"]);
}

#[test]
fn by_id_finds_the_rollout_whose_name_ends_in_that_uuid() {
    let workspace = Workspace::new();
    let day = codex_day(&workspace, "2026/07/08");
    let wanted = day.join("rollout-2026-07-08T22-06-59-019f4469-e771.jsonl");
    fs::write(&wanted, json!({"type": "session_meta", "payload": {"session_id": "019f4469-e771", "cwd": "/home/x/work/harbor"}}).to_string())
        .unwrap();
    fs::write(day.join("rollout-2026-07-08T09-00-00-other-uuid.jsonl"), "{}").unwrap();

    let session = codex_in(&workspace).by_id("019f4469-e771").unwrap().unwrap();
    assert_eq!(session.path, wanted.to_string_lossy());
    assert_eq!(session.project, "harbor");
    assert_eq!(session.resume, "codex resume 019f4469-e771");
}

#[test]
fn by_id_prefers_session_meta_over_the_filename() {
    // The id in the name is the thread's; session_meta names the conversation.
    let workspace = Workspace::new();
    let day = codex_day(&workspace, "2026/07/08");
    fs::write(day.join("rollout-2026-07-08T22-06-59-thread.jsonl"), meta("conversation", "/x").to_string()).unwrap();
    assert_eq!(codex_in(&workspace).by_id("thread").unwrap().unwrap().id, "conversation");
}

#[test]
fn by_id_is_none_when_no_rollout_carries_the_id() {
    let workspace = Workspace::new();
    codex_day(&workspace, "2026/07/08");
    assert!(codex_in(&workspace).by_id("nao-existe").unwrap().is_none());
}

#[test]
fn transcript_yields_user_and_assistant_but_not_scaffolding() {
    let workspace = Workspace::new();
    let day = codex_day(&workspace, "2026/07/08");
    fs::write(
        day.join("rollout-2026-07-08T22-06-59-abc.jsonl"),
        lines(&[
            json!({"type": "session_meta", "payload": {"session_id": "abc"}}),
            said_in_codex("developer", "scaffolding"),
            said_in_codex("user", "oi"),
            said_in_codex("assistant", "ola"),
        ]),
    )
    .unwrap();
    let codex = codex_in(&workspace);
    let turns = codex.transcript(&codex.by_id("abc").unwrap().unwrap()).unwrap();
    assert_eq!(turns, [("user".to_string(), "oi".to_string()), ("assistant".to_string(), "ola".to_string())]);
}

#[test]
fn project_filter_matches_on_full_cwd() {
    let workspace = Workspace::new();
    let day = codex_day(&workspace, "2026/07/09");
    fs::write(day.join("rollout-x.jsonl"), lines(&[meta("s", "/home/x/work/harbor"), said_in_codex("user", "hello")])).unwrap();
    assert_eq!(search(&codex_in(&workspace), "hello", Some("harbor")).len(), 1);
    assert_eq!(search(&codex_in(&workspace), "hello", Some("lantern")).len(), 0);
}

#[test]
fn cache_picks_up_appended_messages_and_forgets_deleted_files() {
    let workspace = Workspace::new();
    let file = codex_day(&workspace, "").join("rollout-s.jsonl");
    fs::write(&file, lines(&[meta("s", "/home/x/work/harbor"), said_in_codex("user", "first")])).unwrap();
    assert_eq!(search(&codex_in(&workspace), "second", None).len(), 0);

    fs::write(&file, lines(&[meta("s", "/home/x/work/harbor"), said_in_codex("user", "first"), said_in_codex("user", "second")])).unwrap();
    assert_eq!(search(&codex_in(&workspace), "second", None).len(), 1);

    fs::remove_file(&file).unwrap();
    assert_eq!(search(&codex_in(&workspace), "first", None).len(), 0);
}

#[test]
fn reads_zstd_compressed_rollouts_and_skips_a_corrupt_archive() {
    let workspace = Workspace::new();
    let day = codex_day(&workspace, "2026/05/30");
    let plain = lines(&[meta("z", "/home/x/work/harbor"), said_in_codex("user", "zstd hello")]);
    let compressed = ruzstd::encoding::compress_to_vec(plain.as_bytes(), ruzstd::encoding::CompressionLevel::Fastest);
    fs::write(day.join("rollout-2026-05-30T18-32-07-z.jsonl.zst"), compressed).unwrap();
    fs::write(day.join("rollout-2026-05-30T19-00-00-broken.jsonl.zst"), b"not zstd at all").unwrap();

    let codex = codex_in(&workspace);
    assert_eq!(search(&codex, "zstd hello", None).iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["z"]);
    assert_eq!(codex.count().unwrap(), 2);
}

#[test]
fn a_codex_app_folder_is_labelled_with_its_date_and_the_session_with_its_start() {
    let workspace = Workspace::new();
    let day = codex_day(&workspace, "2026/07/09");
    fs::write(day.join("rollout-a.jsonl"), lines(&[meta("a", "/home/x/Documents/Codex/2026-07-09/mano"), said_in_codex("user", "hi")])).unwrap();
    let session = &search(&codex_in(&workspace), "hi", None)[0];
    assert_eq!(session.project, "Codex/2026-07-09/mano");
    assert_eq!(session.when, recall::session::parse_iso("2026-07-09T07:27:53.891Z"));
}

#[test]
fn codex_without_writing_the_cache_still_finds_new_turns() {
    let workspace = Workspace::new();
    let file = codex_day(&workspace, "").join("rollout-s.jsonl");
    fs::write(&file, lines(&[meta("s", "/v"), said_in_codex("user", "first")])).unwrap();
    assert_eq!(search(&codex_in(&workspace), "first", None).len(), 1);
    let _locked = Locked::cache_of(&workspace);
    fs::write(&file, lines(&[meta("s", "/v"), said_in_codex("user", "first"), said_in_codex("user", "second")])).unwrap();
    assert_eq!(search(&codex_in(&workspace), "second", None).len(), 1);
}

// ---- Gemini: no history on this machine, so the fixture is the only proof ----

fn gemini_with(workspace: &Workspace, known: HashMap<String, String>) -> Gemini {
    let gemini = Gemini::new(workspace.home());
    gemini.paths_by_hash.set(known).unwrap();
    gemini
}

fn gemini_project(workspace: &Workspace, project_path: &str) -> PathBuf {
    let directory = workspace.home().join(".gemini/tmp").join(hex_sha256(project_path));
    fs::create_dir_all(&directory).unwrap();
    directory
}

fn harbor_known(directory: &Path) -> HashMap<String, String> {
    HashMap::from([(directory.file_name().unwrap().to_string_lossy().into_owned(), "/home/x/work/harbor".to_string())])
}

#[test]
fn logs_are_user_only_and_flagged_partial() {
    let workspace = Workspace::new();
    let directory = gemini_project(&workspace, "/home/x/work/harbor");
    let logs = json!([{"sessionId": "s1", "messageId": 0, "timestamp": "2026-07-09T07:27:54.039Z", "type": "user", "message": "why the nginx 401"}]);
    fs::write(directory.join("logs.json"), logs.to_string()).unwrap();

    let sessions = search(&gemini_with(&workspace, harbor_known(&directory)), "nginx", None);

    assert_eq!(sessions.len(), 1);
    assert!(sessions[0].partial);
    assert_eq!(sessions[0].project, "harbor");
    assert_eq!(roles(&sessions[0]), ["user"]);
}

#[test]
fn saved_checkpoint_is_complete_and_not_partial() {
    let workspace = Workspace::new();
    let directory = gemini_project(&workspace, "/home/x/work/harbor");
    let checkpoint = json!({"history": [
        {"role": "user", "parts": [{"text": "why the nginx 401"}]},
        {"role": "model", "parts": [{"text": "nginx forwards the wrong proto"}]},
    ]});
    fs::write(directory.join("checkpoint-bug.json"), checkpoint.to_string()).unwrap();

    let sessions = search(&gemini_with(&workspace, harbor_known(&directory)), "nginx", None);

    assert_eq!(sessions.len(), 1);
    assert!(!sessions[0].partial);
    assert_eq!(roles(&sessions[0]), ["user", "assistant"]);
    assert!(sessions[0].resume.contains("/chat resume bug"));
}

#[test]
fn unknown_hash_degrades_instead_of_failing() {
    let workspace = Workspace::new();
    let directory = workspace.home().join(".gemini/tmp").join("f".repeat(64));
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join("logs.json"), json!([{"sessionId": "s", "type": "user", "message": "nginx"}]).to_string()).unwrap();

    let sessions = search(&gemini_with(&workspace, HashMap::new()), "nginx", None);

    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].project, "unknown (ffffffff…)");
}

#[test]
fn the_project_map_hashes_the_folders_other_agents_worked_in() {
    let workspace = Workspace::new();
    let project = workspace.home().join("work").join("harbor");
    fs::create_dir_all(&project).unwrap();
    let encoded = project.to_string_lossy().replace('/', "-");
    fs::create_dir_all(workspace.projects().join(encoded)).unwrap();
    let codex = codex_day(&workspace, "2026/07/09");
    fs::write(codex.join("rollout-a.jsonl"), meta("a", "/somewhere/codex").to_string() + "\n").unwrap();

    let known = ProjectRoots::new(workspace.home()).hash_to_path();

    assert_eq!(known.get(&hex_sha256(&project.to_string_lossy())), Some(&project.to_string_lossy().into_owned()));
    assert_eq!(known.get(&hex_sha256("/somewhere/codex")).map(String::as_str), Some("/somewhere/codex"));
}

// ---- Grok -----------------------------------------------------------------

struct GrokHome {
    root: tempfile::TempDir,
}

impl GrokHome {
    fn new() -> GrokHome {
        GrokHome { root: tempfile::tempdir().unwrap() }
    }

    fn grok(&self) -> Grok {
        Grok { sessions: self.root.path().to_path_buf() }
    }

    /// One session folder; `summary` None writes the default, Some(Null) writes none.
    fn session(&self, cwd: &str, id: &str, updates: &[Value], summary: Option<Value>, cwd_file: Option<&str>, group: Option<&str>) -> PathBuf {
        let group = self.root.path().join(group.map(str::to_string).unwrap_or_else(|| quote(cwd)));
        fs::create_dir_all(&group).unwrap();
        if let Some(cwd_file) = cwd_file {
            fs::write(group.join(".cwd"), cwd_file).unwrap();
        }
        let directory = group.join(id);
        fs::create_dir(&directory).unwrap();
        fs::write(directory.join("updates.jsonl"), lines(updates) + "\n").unwrap();
        match summary {
            Some(Value::Null) => {}
            Some(summary) => fs::write(directory.join("summary.json"), summary.to_string()).unwrap(),
            None => fs::write(
                directory.join("summary.json"),
                json!({"info": {"id": id, "cwd": cwd}, "updated_at": "2026-07-09T07:27:53.891Z"}).to_string(),
            )
            .unwrap(),
        }
        directory
    }
}

fn quote(text: &str) -> String {
    text.bytes()
        .map(|byte| if byte.is_ascii_alphanumeric() || b"_.-~".contains(&byte) { (byte as char).to_string() } else { format!("%{byte:02X}") })
        .collect()
}

fn update(kind: &str, text: Option<&str>) -> Value {
    let mut update = json!({"sessionUpdate": kind});
    if let Some(text) = text {
        update["content"] = json!({"type": "text", "text": text});
    }
    json!({"params": {"update": update}})
}

fn update_with(kind: &str, content: Value) -> Value {
    json!({"params": {"update": {"sessionUpdate": kind, "content": content}}})
}

#[test]
fn reads_user_and_assistant_and_skips_thoughts_tools_images() {
    let home = GrokHome::new();
    home.session(
        "/home/x/work/harbor",
        "abc",
        &[
            update("user_message_chunk", Some("the nginx 401 again")),
            update("agent_thought_chunk", Some("nginx scaffolding in a thought")),
            update_with("tool_call", json!({"title": "read_file", "rawInput": {"path": "/nginx.conf"}})),
            update_with("user_message_chunk", json!({"type": "image", "data": "nginx-in-image-payload"})),
            update("agent_message_chunk", Some("nginx forwards the wrong proto")),
            update("turn_completed", None),
        ],
        None,
        None,
        None,
    );

    let sessions = search(&home.grok(), "nginx", None);

    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, "abc");
    assert_eq!(sessions[0].project, "harbor");
    assert_eq!(sessions[0].resume, "grok --resume abc");
    assert_eq!(roles(&sessions[0]), ["user", "assistant"]);
    assert!(!sessions[0].matches.iter().any(|m| m.snippet.contains("scaffolding") || m.snippet.contains("image-payload")));
}

#[test]
fn concatenates_assistant_chunks_inside_one_turn() {
    let home = GrokHome::new();
    home.session(
        "/home/x/work/harbor",
        "abc",
        &[
            update("user_message_chunk", Some("status?")),
            update("agent_message_chunk", Some("checking nginx. ")),
            update("agent_thought_chunk", Some("ignore me")),
            update("agent_message_chunk", Some("it is down")),
            update("turn_completed", None),
        ],
        None,
        None,
        None,
    );
    let sessions = search(&home.grok(), "nginx", None);
    assert_eq!(sessions[0].matches.len(), 1);
    assert_eq!(sessions[0].matches[0].role, "assistant");
    assert!(sessions[0].matches[0].snippet.contains("it is down"));
}

#[test]
fn grok_by_id_and_transcript() {
    let home = GrokHome::new();
    let directory = home.session(
        "/home/x/work/harbor",
        "abc",
        &[update("user_message_chunk", Some("oi")), update("agent_message_chunk", Some("ola")), update("turn_completed", None)],
        None,
        None,
        None,
    );
    let grok = home.grok();
    let session = grok.by_id("abc").unwrap().unwrap();
    assert_eq!(session.path, directory.join("updates.jsonl").to_string_lossy());
    assert_eq!(session.project, "harbor");
    assert_eq!(session.resume, "grok --resume abc");
    assert_eq!(grok.transcript(&session).unwrap(), [("user".into(), "oi".into()), ("assistant".into(), "ola".into())]);
    assert!(grok.by_id("nao-existe").unwrap().is_none());
}

#[test]
fn project_filter_and_cwd_file() {
    let home = GrokHome::new();
    home.session(
        "/home/x/work/harbor",
        "abc",
        &[update("user_message_chunk", Some("hello"))],
        Some(Value::Null),
        Some("/home/x/work/harbor"),
        Some("slug-deadbeef"),
    );
    assert_eq!(search(&home.grok(), "hello", Some("harbor")).len(), 1);
    assert_eq!(search(&home.grok(), "hello", Some("lantern")).len(), 0);
}

#[test]
fn count_is_the_number_of_session_dirs() {
    let home = GrokHome::new();
    home.session("/home/x/work/harbor", "a", &[update("user_message_chunk", Some("x"))], None, None, None);
    home.session("/home/x/work/lantern", "b", &[update("user_message_chunk", Some("y"))], None, None, None);
    assert_eq!(home.grok().count().unwrap(), 2);
}

// ---- Grok Bot -------------------------------------------------------------

const ACCOUNT: &str = "sand.client.slice.account.grok%7Cuser_X.";

struct GrokBotStore {
    root: tempfile::TempDir,
}

fn base32(key: &str) -> String {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut bits = String::new();
    for byte in key.bytes() {
        bits += &format!("{byte:08b}");
    }
    while !bits.len().is_multiple_of(5) {
        bits.push('0');
    }
    bits.as_bytes().chunks(5).map(|chunk| ALPHABET[usize::from_str_radix(std::str::from_utf8(chunk).unwrap(), 2).unwrap()] as char).collect()
}

impl GrokBotStore {
    fn new() -> GrokBotStore {
        GrokBotStore { root: tempfile::tempdir().unwrap() }
    }

    fn bot(&self) -> GrokBot {
        GrokBot { store: self.root.path().to_path_buf() }
    }

    fn blob(&self, key: &str, value: Value) -> PathBuf {
        let path = self.root.path().join(format!("{}.blob", base32(key)));
        fs::write(&path, json!({"schemaVersion": 1, "value": value}).to_string()).unwrap();
        path
    }

    fn conversation(&self, agent_id: &str, entries: Value) -> PathBuf {
        self.blob(&format!("{ACCOUNT}transcript.replicas.{agent_id}"), json!({"entries": entries}))
    }

    fn roster(&self, names: &[(&str, &str)]) {
        let rows: Vec<Value> = names.iter().map(|(id, name)| json!({"id": id, "name": name})).collect();
        self.blob(&format!("{ACCOUNT}roster.last-roster"), json!({"rows": rows}));
    }
}

#[test]
fn reads_user_and_agent_text_and_skips_permissions_and_attachments() {
    let store = GrokBotStore::new();
    store.roster(&[("a1", "Monitor de updates")]);
    store.conversation(
        "a1",
        json!([
            {"kind": "message", "role": "user", "content": "checa o pacman", "seq": 1, "timestampMs": 1_790_000_000_000i64},
            {"kind": "send-message", "message": {"type": "text", "content": "o pacman tem 3 updates"}, "seq": 2, "timestampMs": 1_790_000_060_000i64},
            {"kind": "send-message", "message": {"type": "local-tool-permission", "content": "pacman -Syu"}, "seq": 3},
            {"kind": "user-attachment", "file_name": "pacman.png", "seq": 4},
            {"kind": "send-message", "message": {"type": "widget", "widget": {"prompt": "Rodo o pacman agora?"}}, "seq": 5},
        ]),
    );

    let sessions = search(&store.bot(), "pacman", None);

    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, "a1");
    assert_eq!(sessions[0].project, "Monitor de updates");
    assert_eq!(roles(&sessions[0]), ["user", "assistant", "assistant"]);
    assert_eq!(sessions[0].when, local_time_of_timestamp(1_790_000_060.0));
    assert!(!sessions[0].partial);
}

#[test]
fn a_message_from_another_agent_is_not_the_users_words() {
    let store = GrokBotStore::new();
    store.conversation("a1", json!([{"kind": "message", "role": "user", "content": "salve isso na memoria", "fromAgent": {"id": "a2"}, "seq": 1}]));
    assert_eq!(search(&store.bot(), "memoria", None)[0].matches[0].role, "assistant");
}

#[test]
fn a_conversation_cut_at_the_start_is_partial_and_says_why() {
    let store = GrokBotStore::new();
    store.conversation("a1", json!([{"kind": "message", "role": "user", "content": "oi", "seq": 303}]));
    let session = &search(&store.bot(), "oi", None)[0];
    assert!(session.partial);
    assert!(session.note.contains("Grok Bot server"));
}

#[test]
fn an_agent_missing_from_the_roster_is_named_by_its_id_and_filterable() {
    let store = GrokBotStore::new();
    store.roster(&[("a1", "Feed watcher")]);
    store.conversation("a1", json!([{"kind": "message", "role": "user", "content": "livro", "seq": 1}]));
    store.conversation("deadbeef-0000", json!([{"kind": "message", "role": "user", "content": "livro", "seq": 1}]));

    let mut projects: Vec<String> = search(&store.bot(), "livro", None).into_iter().map(|s| s.project).collect();
    projects.sort();
    let filtered: Vec<String> = search(&store.bot(), "livro", Some("feed")).into_iter().map(|s| s.id).collect();

    assert_eq!(projects, ["Feed watcher", "removed agent deadbeef"]);
    assert_eq!(filtered, ["a1"]);
}

#[test]
fn grokbot_by_id_transcript_and_count() {
    let store = GrokBotStore::new();
    let path = store.conversation(
        "a1",
        json!([
            {"kind": "send-message", "message": {"type": "text", "content": "ola"}, "seq": 2},
            {"kind": "message", "role": "user", "content": "oi", "seq": 1},
        ]),
    );
    store.roster(&[("a1", "Grok Bot")]);
    fs::write(store.root.path().join("not-base32!.blob"), "{}").unwrap();
    let bot = store.bot();

    let session = bot.by_id("a1").unwrap().unwrap();
    assert_eq!(session.path, path.to_string_lossy());
    assert_eq!(bot.transcript(&session).unwrap(), [("user".into(), "oi".into()), ("assistant".into(), "ola".into())]);
    assert!(bot.by_id("nao-existe").unwrap().is_none());
    assert_eq!(bot.count().unwrap(), 1);
}

#[test]
fn no_store_is_no_history() {
    let bot = GrokBot { store: PathBuf::from("/nonexistent/grok-bot") };
    assert!(search(&bot, "x", None).is_empty());
    assert_eq!(bot.count().unwrap(), 0);
}

// ---- OpenCode -------------------------------------------------------------

/// A database with the tables and columns recall reads, and two sessions.
fn open_code_store(workspace: &Workspace, hidden_models: HiddenModels) -> recall::sources::opencode::OpenCode {
    let open_code = recall::sources::opencode::OpenCode::new(workspace.home(), hidden_models);
    fs::create_dir_all(open_code.database.parent().unwrap()).unwrap();
    let connection = rusqlite::Connection::open(&open_code.database).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, title TEXT, directory TEXT, time_created INTEGER);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, data TEXT);
             CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, data TEXT);
             INSERT INTO session VALUES ('ses_one', 'Fix nginx', '/home/x/work/harbor', 1700000000000);
             INSERT INTO session VALUES ('ses_two', 'Other', '/home/x/work/other', 1700000100000);
             INSERT INTO session VALUES ('ses_quietmodel_assistant', 'a', '/home/x/work/a', 1700000200000);
             INSERT INTO session VALUES ('ses_quietmodel_user', 'b', '/home/x/work/b', 1700000300000);
             INSERT INTO session VALUES ('ses_openrouter', 'c', '/home/x/work/c', 1700000400000);
             INSERT INTO session VALUES ('ses_mixed', 'd', '/home/x/work/d', 1700000500000);
             INSERT INTO session VALUES ('ses_summary_only', 'e', '/home/x/work/e', 1700000600000);
             INSERT INTO session VALUES ('ses_othermodel', 'f', '/home/x/work/f', 1700000700000);",
        )
        .unwrap();
    let say_with = |part: &str, message: &str, session: &str, message_data: Value, at: i64, data: Value| {
        connection.execute("INSERT OR IGNORE INTO message VALUES (?, ?, ?)", (message, session, message_data.to_string())).unwrap();
        connection.execute("INSERT INTO part VALUES (?, ?, ?, ?, ?)", (part, message, session, at, data.to_string())).unwrap();
    };
    let say = |part: &str, message: &str, session: &str, role: &str, at: i64, data: Value| {
        say_with(part, message, session, json!({"role": role}), at, data);
    };
    let text = |words: &str| json!({"type": "text", "text": words});
    // Inserted out of order: the turns come back by time.
    say("p3", "m2", "ses_one", "assistant", 1_700_000_003_000, json!({"type": "text", "text": "nginx needs the header"}));
    say("p1", "m1", "ses_one", "user", 1_700_000_001_000, json!({"type": "text", "text": "the nginx 401"}));
    say("p2", "m2", "ses_one", "assistant", 1_700_000_002_000, json!({"type": "tool", "tool": "bash"}));
    say("p4", "m3", "ses_two", "user", 1_700_000_101_000, json!({"type": "text", "text": "nginx elsewhere"}));
    // Sessions of hidden models, and one that only mentions the name.
    let assistant = |provider: &str, model: &str| json!({"role": "assistant", "providerID": provider, "modelID": model});
    say_with("h1", "h1m", "ses_quietmodel_assistant", assistant("quietmodel", "quietmodel-chat"), 1_700_000_201_000, text("nginx by chat"));
    say_with("h2", "h2m", "ses_quietmodel_user", json!({"role": "user", "model": {"providerID": "quietmodel", "modelID": "quietmodel-reasoner"}}), 1_700_000_301_000, text("nginx by user"));
    say_with("h3", "h3m", "ses_openrouter", assistant("openrouter", "QuietModel/QuietModel-R1"), 1_700_000_401_000, text("nginx by router"));
    say_with("h4", "h4m", "ses_mixed", assistant("anthropic", "claude-opus"), 1_700_000_501_000, text("nginx by claude"));
    say_with("h5", "h5m", "ses_mixed", assistant("quietmodel", "quietmodel-chat"), 1_700_000_502_000, text("nginx by quietmodel"));
    say_with(
        "h6",
        "h6m",
        "ses_summary_only",
        json!({"role": "assistant", "providerID": "anthropic", "modelID": "claude-opus", "summary": {"title": "talk about quietmodel"}}),
        1_700_000_601_000,
        text("nginx summary"),
    );
    // Othermodel is hidden whole, its own models included.
    say_with("h7", "h7m", "ses_othermodel", assistant("othermodel", "othermodel-large"), 1_700_000_701_000, text("nginx by othermodel"));
    open_code
}

const HIDDEN_SESSIONS: [&str; 5] = ["ses_quietmodel_assistant", "ses_quietmodel_user", "ses_mixed", "ses_openrouter", "ses_othermodel"];
const VISIBLE_SESSIONS: [&str; 3] = ["ses_one", "ses_summary_only", "ses_two"];

fn found_ids(open_code: &dyn Source) -> Vec<String> {
    let mut ids: Vec<String> = search(open_code, "nginx", None).into_iter().map(|session| session.id).collect();
    ids.sort();
    ids
}

#[test]
fn an_open_code_session_opens_by_its_id() {
    let workspace = Workspace::new();
    let open_code = open_code_store(&workspace, HiddenModels::named(&["quietmodel", "othermodel"]));

    let session = open_code.by_id("ses_one").unwrap().expect("the session");
    assert_eq!((session.project.as_str(), session.resume.as_str()), ("harbor", "opencode -s ses_one"));
    assert_eq!(session.when, local_time_of_timestamp(1_700_000_000.0));
    assert!(session.path.is_empty());
    assert!(open_code.by_id("ses_missing").unwrap().is_none());

    let turns = open_code.timed_transcript(&session).unwrap();
    let said: Vec<(&str, &str)> = turns.iter().map(|turn| (turn.role.as_str(), turn.text.as_str())).collect();
    assert_eq!(said, [("user", "the nginx 401"), ("assistant", "nginx needs the header")]);
    assert_eq!(turns[0].when, local_time_of_timestamp(1_700_000_001.0));
}

#[test]
fn an_open_code_search_lists_the_id_that_opens_the_session() {
    let workspace = Workspace::new();
    let open_code = open_code_store(&workspace, HiddenModels::named(&["quietmodel", "othermodel"]));
    let found = search(&open_code, "nginx", None);
    for session in &found {
        assert!(open_code.by_id(&session.id).unwrap().is_some());
    }
}

#[test]
fn an_open_code_search_leaves_out_sessions_of_hidden_models() {
    let workspace = Workspace::new();
    let open_code = open_code_store(&workspace, HiddenModels::named(&["quietmodel", "othermodel"]));
    assert_eq!(found_ids(&open_code), VISIBLE_SESSIONS);
}

#[test]
fn an_open_code_search_with_no_hidden_names_lists_every_session() {
    let workspace = Workspace::new();
    let open_code = open_code_store(&workspace, HiddenModels::none());
    let mut every: Vec<&str> = [HIDDEN_SESSIONS.as_slice(), VISIBLE_SESSIONS.as_slice()].concat();
    every.sort();
    assert_eq!(found_ids(&open_code), every);
}

#[test]
fn an_open_code_count_follows_the_hidden_models() {
    let workspace = Workspace::new();
    assert_eq!(open_code_store(&workspace, HiddenModels::named(&["quietmodel", "othermodel"])).count().unwrap(), VISIBLE_SESSIONS.len());
    let showing = recall::sources::opencode::OpenCode::new(workspace.home(), HiddenModels::none());
    assert_eq!(showing.count().unwrap(), VISIBLE_SESSIONS.len() + HIDDEN_SESSIONS.len());
}

#[test]
fn an_open_code_session_of_a_hidden_model_opens_only_with_the_flag() {
    let workspace = Workspace::new();
    let hiding = open_code_store(&workspace, HiddenModels::named(&["quietmodel", "othermodel"]));
    let showing = recall::sources::opencode::OpenCode::new(workspace.home(), HiddenModels::none());
    for id in HIDDEN_SESSIONS {
        let error = hiding.by_id(id).unwrap_err();
        assert_eq!(error.kind, "HiddenModel");
        assert!(error.message.contains(id) && error.message.contains("--include-hidden-models"), "{}", error.message);
        assert!(showing.by_id(id).unwrap().is_some());
    }
    assert!(hiding.by_id("ses_summary_only").unwrap().is_some());
    assert!(hiding.by_id("ses_missing").unwrap().is_none());
}

// ---- prime-agent ----------------------------------------------------------

const PRIME_SESSION: &str = "0b1c2d3e-aaaa-bbbb-cccc-000000000001";

/// A session file of prime-agent: its `session` line, then the entries, one per line.
fn write_prime_session(workspace: &Workspace, id: &str, cwd: &str, entries: &[Value]) -> PathBuf {
    let directory = workspace.home().join(".prime/agent/sessions");
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join(format!("{id}.jsonl"));
    let opening = json!({"type": "session", "id": id, "timestamp": "2026-10-08T10:00:00.000Z", "cwd": cwd});
    let mut text = opening.to_string() + "\n";
    for entry in entries {
        text += &(entry.to_string() + "\n");
    }
    fs::write(&path, text).unwrap();
    path
}

fn prime_message(role: &str, at: &str, blocks: Value) -> Value {
    json!({"type": "message", "timestamp": at, "message": {"role": role, "content": blocks}})
}

fn prime_custom(kind: &str, at: &str, content: &str) -> Value {
    json!({"type": "custom_message", "timestamp": at, "customType": kind, "content": content})
}

fn prime_said(prime: &Prime, session_id: &str) -> Vec<(String, String)> {
    let session = prime.by_id(session_id).unwrap().expect("the session");
    prime.transcript(&session).unwrap()
}

fn said(role: &str, text: &str) -> (String, String) {
    (role.to_string(), text.to_string())
}

#[test]
fn prime_turns_follow_the_role_of_each_block() {
    let workspace = Workspace::new();
    write_prime_session(
        &workspace,
        PRIME_SESSION,
        "/home/x/work/harbor",
        &[
            prime_message("user", "2026-10-08T10:00:01Z", json!([{"type": "text", "text": "fix nginx"}, {"type": "image", "data": "AAAA", "mimeType": "image/png"}])),
            prime_message(
                "assistant",
                "2026-10-08T10:00:02Z",
                json!([
                    {"type": "thinking", "thinking": "secret thought", "thinkingSignature": "x"},
                    {"type": "text", "text": "looking"},
                    {"type": "toolCall", "id": "c1", "name": "ipython", "arguments": {"code": "print(1)"}},
                    {"type": "toolCall", "id": "c2", "name": "other", "arguments": {"path": "a"}},
                ]),
            ),
            prime_message("toolResult", "2026-10-08T10:00:03Z", json!([{"type": "text", "text": "1"}, {"type": "text", "text": "  "}])),
            prime_custom("agent_message", "2026-10-08T10:00:04Z", "from an agent"),
            prime_custom("async_bash_completion", "2026-10-08T10:00:05Z", "job done"),
            prime_custom("harness_digest", "2026-10-08T10:00:06Z", "a digest"),
            json!({"type": "compaction", "timestamp": "2026-10-08T10:00:07Z", "summary": "so far"}),
            json!({"type": "model_change", "timestamp": "2026-10-08T10:00:08Z", "text": "ignored"}),
        ],
    );
    let path = workspace.home().join(".prime/agent/sessions").join(format!("{PRIME_SESSION}.jsonl"));
    let mut broken = fs::read_to_string(&path).unwrap();
    broken.insert_str(0, "{not json\n");
    fs::write(&path, broken).unwrap();

    assert_eq!(
        prime_said(&Prime::new(workspace.home()), PRIME_SESSION),
        [
            said("user", "fix nginx"),
            said("assistant", "looking"),
            said("command", "print(1)"),
            said("command", "other {\"path\":\"a\"}"),
            said("tool", "1"),
            said("assistant", "from an agent"),
            said("tool", "job done"),
            said("system", "a digest"),
            said("summary", "so far"),
        ]
    );
}

#[test]
fn prime_search_finds_a_command_with_its_time() {
    let workspace = Workspace::new();
    write_prime_session(
        &workspace,
        PRIME_SESSION,
        "/home/x/work/harbor",
        &[
            prime_message("user", "2026-10-08T10:00:01Z", json!([{"type": "text", "text": "run it"}])),
            prime_message("assistant", "2026-10-08T10:00:02Z", json!([{"type": "toolCall", "id": "c1", "name": "ipython", "arguments": {"code": "subprocess.run(['nginx'])"}}])),
        ],
    );
    let prime = Prime::new(workspace.home());
    let found = search(&prime, "nginx", None);
    assert_eq!(found.len(), 1);
    assert_eq!(roles(&found[0]), ["command"]);
    assert_eq!(found[0].matches[0].when, recall::session::parse_iso("2026-10-08T10:00:02Z"));
    assert_eq!((found[0].id.as_str(), found[0].project.as_str()), (PRIME_SESSION, "harbor"));
    assert_eq!(found[0].resume, format!("prime-agent --resume {PRIME_SESSION}"));
}

#[test]
fn prime_session_opens_by_its_exact_id_with_the_times_in_file_order() {
    let workspace = Workspace::new();
    let path = write_prime_session(
        &workspace,
        PRIME_SESSION,
        "/home/x/work/harbor",
        &[
            prime_message("user", "2026-10-08T10:00:01Z", json!([{"type": "text", "text": "one"}])),
            prime_message("assistant", "2026-10-08T10:00:02Z", json!([{"type": "text", "text": "two"}])),
        ],
    );
    let prime = Prime::new(workspace.home());
    let session = prime.by_id(PRIME_SESSION).unwrap().expect("the session");
    assert_eq!(session.path, path.to_string_lossy());
    assert_eq!(session.project, "harbor");
    assert!(session.when.is_some());
    assert!(prime.by_id("0b1c2d3e").unwrap().is_none());
    assert!(prime.by_id("nao-existe").unwrap().is_none());

    let turns = prime.timed_transcript(&session).unwrap();
    let in_order: Vec<(&str, &str)> = turns.iter().map(|turn| (turn.role.as_str(), turn.text.as_str())).collect();
    assert_eq!(in_order, [("user", "one"), ("assistant", "two")]);
    assert_eq!(turns[0].when, recall::session::parse_iso("2026-10-08T10:00:01Z"));
    assert_eq!(turns[1].when, recall::session::parse_iso("2026-10-08T10:00:02Z"));
}

#[test]
fn prime_counts_its_files_and_filters_by_project() {
    let workspace = Workspace::new();
    let prime = Prime::new(workspace.home());
    assert_eq!(prime.count().unwrap(), 0);
    assert!(search(&prime, "x", None).is_empty());

    let hello = |text: &str| prime_message("user", "2026-10-08T10:00:01Z", json!([{"type": "text", "text": text}]));
    write_prime_session(&workspace, PRIME_SESSION, "/home/x/work/harbor", &[hello("hello")]);
    write_prime_session(&workspace, "0b1c2d3e-aaaa-bbbb-cccc-000000000002", "/home/x/work/lantern", &[hello("hello")]);
    assert_eq!(prime.count().unwrap(), 2);
    assert_eq!(search(&prime, "hello", None).len(), 2);
    assert_eq!(search(&prime, "hello", Some("harbor")).len(), 1);
    assert_eq!(search(&prime, "hello", Some("nowhere")).len(), 0);
}
