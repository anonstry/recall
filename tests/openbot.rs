//! The OpenBot source on a throwaway `openbot.db` with only the tables it reads.

use recall::hidden_models::HiddenModels;
use recall::pattern::Pattern;
use recall::session::Session;
use recall::sources::Source;
use recall::sources::openbot::OpenBot;
use rusqlite::Connection;
use serde_json::{Value, json};
use tempfile::TempDir;

const THREAD: &str = "thread-1";

struct Store {
    root: TempDir,
}

impl Store {
    fn new() -> Store {
        let store = Store { root: tempfile::tempdir().unwrap() };
        let connection = store.connection();
        connection
            .execute_batch(
                "CREATE TABLE projection_threads (thread_id TEXT PRIMARY KEY, agent_id TEXT NOT NULL, title TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
                 CREATE TABLE projection_agents (agent_id TEXT PRIMARY KEY, model TEXT, agent_json TEXT NOT NULL);
                 CREATE TABLE projection_provider_sessions (id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, provider TEXT NOT NULL, model TEXT);
                 CREATE TABLE agent_usage_records (agent_id TEXT NOT NULL, record_id TEXT NOT NULL, session_id TEXT, provider TEXT NOT NULL, model TEXT);
                 CREATE TABLE projection_channels (channel_id TEXT PRIMARY KEY, channel_json TEXT NOT NULL);
                 CREATE TABLE projection_thread_messages (thread_id TEXT NOT NULL, message_id TEXT NOT NULL, author TEXT NOT NULL, item_type TEXT, created_at TEXT NOT NULL, ordinal INTEGER NOT NULL, message_json TEXT NOT NULL);
                 CREATE TABLE projection_channel_messages (channel_id TEXT NOT NULL, message_id TEXT NOT NULL, sequence INTEGER NOT NULL, message_json TEXT NOT NULL);",
            )
            .unwrap();
        connection
            .execute("INSERT INTO projection_agents VALUES ('agent-1', 'claude-opus', ?)", [json!({"name": "Baixador"}).to_string()])
            .unwrap();
        connection
            .execute("INSERT INTO projection_threads VALUES (?, 'agent-1', 'a chat', '2026-11-01T10:00:00.000Z', '2026-11-02T10:00:00.000Z')", [THREAD])
            .unwrap();
        store
    }

    fn connection(&self) -> Connection {
        Connection::open(self.root.path().join("openbot.db")).unwrap()
    }

    fn openbot(&self) -> OpenBot {
        self.openbot_hiding(HiddenModels::named(&["quietmodel", "othermodel"]))
    }

    fn openbot_hiding(&self, hidden_models: HiddenModels) -> OpenBot {
        OpenBot { database: self.root.path().join("openbot.db"), hidden_models }
    }

    /// An agent with the model of its settings, and its thread, `thread-of-<agent>`, with one message.
    fn agent_with_a_thread(&self, agent: &str, model: &str) -> String {
        let thread = format!("thread-of-{agent}");
        let connection = self.connection();
        connection
            .execute("INSERT INTO projection_agents VALUES (?, ?, ?)", (agent, model, json!({"name": agent, "provider": "opencode"}).to_string()))
            .unwrap();
        connection
            .execute("INSERT INTO projection_threads VALUES (?, ?, 'a chat', '2026-11-01T10:00:00.000Z', '2026-11-02T10:00:00.000Z')", (&thread, agent))
            .unwrap();
        self.said_in(&thread, 1, json!({"text": "nginx aqui"}));
        thread
    }

    fn said_in(&self, thread: &str, ordinal: i64, message: Value) {
        self.connection()
            .execute(
                "INSERT INTO projection_thread_messages VALUES (?, ?, 'assistant', NULL, '2026-11-01T10:00:00.000Z', ?, ?)",
                (thread, format!("{thread}-{ordinal}"), ordinal, message.to_string()),
            )
            .unwrap();
    }

    fn said(&self, ordinal: i64, author: &str, item_type: Option<&str>, message: Value) {
        self.connection()
            .execute(
                "INSERT INTO projection_thread_messages VALUES (?, ?, ?, ?, '2026-11-01T10:00:00.000Z', ?, ?)",
                (THREAD, format!("m{ordinal}"), author, item_type, ordinal, message.to_string()),
            )
            .unwrap();
    }

    fn channel(&self, id: &str, channel: Value) {
        self.connection().execute("INSERT INTO projection_channels VALUES (?, ?)", (id, channel.to_string())).unwrap();
    }

    fn in_channel(&self, id: &str, sequence: i64, kind: &str, text: &str, superseded: bool) {
        self.in_channel_by(id, sequence, kind, "x", text, superseded);
    }

    fn in_channel_by(&self, id: &str, sequence: i64, kind: &str, author: &str, text: &str, superseded: bool) {
        let row = json!({
            "author": {"kind": kind, "id": author, "name": "x"},
            "sequence": sequence,
            "superseded": superseded,
            "message": {"text": text, "author": "user", "createdAt": "2026-11-14T12:15:51.197Z"},
        });
        self.connection()
            .execute("INSERT INTO projection_channel_messages VALUES (?, ?, ?, ?)", (id, format!("m{sequence}"), sequence, row.to_string()))
            .unwrap();
    }
}

fn search(source: &OpenBot, term: &str) -> Vec<Session> {
    source.search(&Pattern::new(term).unwrap(), None).unwrap()
}

fn roles_of(sessions: &[Session]) -> Vec<&str> {
    sessions.iter().flat_map(|session| session.matches.iter().map(|found| found.role.as_str())).collect()
}

#[test]
fn a_user_phrase_is_found_with_role_user_and_the_agent_names_the_project() {
    let store = Store::new();
    store.said(1, "user", None, json!({"text": "baixa o livro", "createdAt": "2026-11-01T10:00:00.000Z"}));
    store.said(2, "assistant", Some("final_answer"), json!({"text": "baixei o livro"}));
    let found = search(&store.openbot(), "livro");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].project, "Baixador");
    assert_eq!(found[0].id, THREAD);
    assert_eq!(roles_of(&found), ["user", "assistant"]);
}

#[test]
fn a_routine_prompt_is_a_system_turn() {
    let store = Store::new();
    store.said(1, "user", Some("routine"), json!({"text": "rodada das 18h"}));
    store.said(2, "system", Some("memory-changes"), json!({"text": "rodada anotada"}));
    store.said(3, "mystery", None, json!({"text": "rodada estranha"}));
    assert_eq!(roles_of(&search(&store.openbot(), "rodada")), ["system", "system", "system"]);
}

#[test]
fn a_trace_command_is_a_command_turn_after_its_message() {
    let store = Store::new();
    let trace = json!({"steps": [
        {"kind": "reasoning", "command": "not a tool"},
        {"kind": "tool", "startedAt": "2026-11-01T10:00:05.000Z", "command": "yt-dlp video"},
        {"kind": "tool", "text": "no command here"},
    ]});
    store.said(1, "assistant", Some("commentary"), json!({"text": "vou baixar", "trace": trace}));
    store.said(2, "assistant", Some("commentary"), json!({"text": "", "trace": {"steps": [{"kind": "tool", "command": "ls final"}]}}));
    let source = store.openbot();
    let found = search(&source, "yt-dlp");
    assert_eq!(roles_of(&found), ["command"]);
    assert!(found[0].matches[0].when.is_some());
    let turns = source.transcript(&source.by_id(THREAD).unwrap().unwrap()).unwrap();
    let in_order: Vec<(&str, &str)> = turns.iter().map(|(role, text)| (role.as_str(), text.as_str())).collect();
    assert_eq!(in_order, [("assistant", "vou baixar"), ("command", "yt-dlp video"), ("command", "ls final")]);
}

#[test]
fn a_channel_member_is_the_user_and_a_superseded_message_is_skipped() {
    let store = Store::new();
    store.channel("channel-1", json!({"name": "Blue House", "title": ""}));
    store.in_channel("channel-1", 1, "member", "olá canal", false);
    store.in_channel("channel-1", 2, "agent", "olá de volta", false);
    store.in_channel("channel-1", 3, "agent", "olá velho", true);
    let found = search(&store.openbot(), "olá");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].project, "Blue House");
    assert_eq!(found[0].id, "channel-1");
    assert_eq!(roles_of(&found), ["user", "assistant"]);
}

#[test]
fn session_opens_a_thread_or_a_channel_by_id() {
    let store = Store::new();
    store.said(1, "user", None, json!({"text": "primeiro"}));
    store.channel("channel-1", json!({"title": "Grupo"}));
    store.in_channel("channel-1", 1, "member", "no canal", false);
    let source = store.openbot();
    let thread = source.by_id(THREAD).unwrap().expect("the thread");
    assert_eq!(source.transcript(&thread).unwrap(), [("user".to_string(), "primeiro".to_string())]);
    let channel = source.by_id("channel-1").unwrap().expect("the channel");
    assert_eq!(channel.project, "Grupo");
    assert_eq!(source.transcript(&channel).unwrap(), [("user".to_string(), "no canal".to_string())]);
    assert!(source.by_id("nao-existe").unwrap().is_none());
    assert_eq!(source.count().unwrap(), 2);
}

#[test]
fn a_missing_database_is_no_history() {
    let root = tempfile::tempdir().unwrap();
    let source = OpenBot { database: root.path().join("openbot.db"), hidden_models: HiddenModels::named(&["quietmodel", "othermodel"]) };
    assert_eq!(source.count().unwrap(), 0);
    assert!(search(&source, "x").is_empty());
    assert!(source.by_id("x").unwrap().is_none());
}

// ---- Hidden models ----------------------------------------

/// Conversations that a hidden model touched, each in a different way, and the ones that stay.
/// Gives the ids of the hidden ones, then of the visible ones, both sorted.
fn store_with_hidden_models() -> (Store, Vec<String>, Vec<String>) {
    let store = Store::new();
    store.said(1, "user", None, json!({"text": "nginx e quietmodel, só o nome"}));
    let by_settings = store.agent_with_a_thread("by-settings", "openrouter/QuietModel-R1");
    let by_session = store.agent_with_a_thread("by-session", "claude-opus");
    let by_usage = store.agent_with_a_thread("by-usage", "claude-opus");
    let by_sender = store.agent_with_a_thread("by-sender", "claude-opus");
    let plain = store.agent_with_a_thread("plain", "claude-opus");
    let connection = store.connection();
    connection.execute("INSERT INTO projection_provider_sessions VALUES ('s1', ?, 'opencode', 'quietmodel/quietmodel-chat')", [&by_session]).unwrap();
    connection.execute("INSERT INTO projection_provider_sessions VALUES ('s2', ?, 'claude', 'claude-opus')", [&by_session]).unwrap();
    connection.execute("INSERT INTO projection_provider_sessions VALUES ('s3', ?, 'claude', NULL)", [&plain]).unwrap();
    connection.execute("INSERT INTO agent_usage_records VALUES ('by-usage', 'r1', 'gone', 'othermodel', 'any')", []).unwrap();
    store.said_in(&by_sender, 2, json!({"text": "recado", "senderAgentId": "by-settings"}));
    store.channel("channel-hidden", json!({"name": "Grupo"}));
    store.in_channel_by("channel-hidden", 1, "member", "owner", "nginx no grupo", false);
    store.in_channel_by("channel-hidden", 2, "agent", "by-usage", "resposta", false);
    store.channel("channel-plain", json!({"name": "Outro"}));
    store.in_channel_by("channel-plain", 1, "agent", "plain", "nginx no outro", false);
    let mut hidden = vec![by_settings, by_session, by_usage, by_sender, "channel-hidden".to_string()];
    let mut visible = vec![THREAD.to_string(), plain, "channel-plain".to_string()];
    hidden.sort();
    visible.sort();
    (store, hidden, visible)
}

fn ids_found(source: &OpenBot) -> Vec<String> {
    let mut ids: Vec<String> = search(source, "nginx").into_iter().map(|session| session.id).collect();
    ids.sort();
    ids
}

#[test]
fn a_search_and_the_count_leave_out_the_conversations_of_hidden_models() {
    let (store, hidden, visible) = store_with_hidden_models();
    assert_eq!(ids_found(&store.openbot()), visible);
    assert_eq!(store.openbot().count().unwrap(), visible.len());

    let showing = store.openbot_hiding(HiddenModels::none());
    let mut every = [hidden, visible].concat();
    every.sort();
    assert_eq!(ids_found(&showing), every);
    assert_eq!(showing.count().unwrap(), every.len());
}

#[test]
fn a_conversation_of_a_hidden_model_opens_only_with_the_flag() {
    let (store, hidden, visible) = store_with_hidden_models();
    for id in &hidden {
        let error = store.openbot().by_id(id).unwrap_err();
        assert_eq!(error.kind, "HiddenModel");
        assert!(error.message.contains(id) && error.message.contains("--include-hidden-models"), "{}", error.message);
        assert!(store.openbot_hiding(HiddenModels::none()).by_id(id).unwrap().is_some());
    }
    for id in &visible {
        assert!(store.openbot().by_id(id).unwrap().is_some());
    }
}
