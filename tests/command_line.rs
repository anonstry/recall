//! The program as an agent runs it: flags in, the lines Python printed out.

mod common;

use std::fs::{self, OpenOptions};
use std::process::{Command, Output};
use std::time::{Duration, Instant, SystemTime};

use common::{Workspace, user_line};
use serde_json::json;

fn recall(workspace: &Workspace, arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_recall"))
        .args(arguments)
        .env("HOME", workspace.home())
        .env("RECALL_CACHE_DIR", workspace.cache())
        .env("TZ", "UTC")
        // The other sources' roots follow HOME too.
        .env_remove("GROK_HOME")
        .env_remove("GROK_BOT_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .output()
        .expect("recall runs")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// 2026-11-13 11:01 UTC.
fn thirteenth_of_november() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_794_567_660)
}

/// A session of the harbor project, last written on the thirteenth of November.
fn one_session(workspace: &Workspace) -> std::path::PathBuf {
    let session = workspace.harbor().join("s1.jsonl");
    let typed = json!({"type": "user", "timestamp": "2026-11-12T06:12:41.103Z", "origin": {"kind": "human"},
        "message": {"content": "the nginx 401"}});
    let answered = json!({"type": "assistant", "timestamp": "2026-11-12T06:13:00.000Z",
        "message": {"content": [{"type": "text", "text": "Looking at nginx now."}]}});
    fs::write(&session, format!("{typed}\n{answered}\n")).unwrap();
    OpenOptions::new().write(true).open(&session).unwrap().set_modified(thirteenth_of_november()).unwrap();
    session
}

#[test]
fn a_search_prints_the_page_python_printed() {
    let workspace = Workspace::new();
    one_session(&workspace);

    let output = recall(&workspace, &["nginx", "--from", "claude"]);

    assert!(output.status.success());
    assert_eq!(
        text(&output.stdout),
        "\n2 matches in 1 sessions · claude 1\n\n\
         2026-11-13 11:01 · claude · harbor · s1 · 2 matches (1 user, 1 assistant)\n\
         \x20 user · 2026-11-12 06:12 · the nginx 401\n\
         \x20 assistant · 2026-11-12 06:13 · Looking at nginx now.\n\n"
    );
    assert_eq!(text(&output.stderr), "");

    let one = recall(&workspace, &["nginx", "--from", "claude", "--matches", "1"]);
    assert!(text(&one.stdout).ends_with("2 matches (1 user, 1 assistant)\n  user · 2026-11-12 06:12 · the nginx 401\n\n"));
}

#[test]
fn a_session_opens_by_its_id_and_dumps_its_turns() {
    let workspace = Workspace::new();
    let session = one_session(&workspace);
    let header = format!(
        "\n═══ 2026-11-13 11:01 · claude ═══\nProject:    harbor\nTranscript: {}\nResume:     claude --resume s1\n",
        session.display()
    );

    let opened = recall(&workspace, &["--session", "s1"]);
    assert_eq!(text(&opened.stdout), header.clone() + "\nRead the transcript above, or re-run with --dump to print it here.\n\n");

    let dumped = recall(&workspace, &["-s", "s1", "--dump"]);
    assert_eq!(text(&dumped.stdout), header + "\nuser · the nginx 401\n\nassistant · Looking at nginx now.\n\n");
}

#[test]
fn an_unknown_session_is_an_error_naming_it() {
    let workspace = Workspace::new();
    one_session(&workspace);
    let output = recall(&workspace, &["--session", "nope"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(text(&output.stderr), "no session with id 'nope' in any source that indexes sessions by id\n");
}

#[test]
fn sources_are_listed_with_their_session_counts() {
    let workspace = Workspace::new();
    one_session(&workspace);
    fs::write(workspace.harbor().join("s2.jsonl"), user_line("x")).unwrap();
    let others = ["cursor", "opencode", "codex", "gemini", "grok", "grokbot", "prime", "openbot"];
    let no_history: String = others.iter().map(|name| format!("  {name:<10} no local history\n")).collect();
    assert_eq!(text(&recall(&workspace, &["--sources"]).stdout), format!("\n  claude     2 sessions\n{no_history}\n"));

    let empty = Workspace::new();
    assert_eq!(text(&recall(&empty, &["--sources"]).stdout), format!("\n  claude     no local history\n{no_history}\n"));
}

#[test]
fn a_bad_command_line_is_refused_as_argparse_refuses_it() {
    let workspace = Workspace::new();
    let usage = recall::cli::USAGE;

    let no_query = recall(&workspace, &[]);
    assert_eq!(no_query.status.code(), Some(2));
    assert_eq!(text(&no_query.stderr), format!("{usage}recall: error: a query is required (or use --session / --sources)\n"));

    let unknown = recall(&workspace, &["x", "--from", "claude,nowhere"]);
    assert_eq!(unknown.status.code(), Some(1));
    assert_eq!(text(&unknown.stderr), "unknown source(s): nowhere. known: claude, cursor, opencode, codex, gemini, grok, grokbot, prime, openbot\n");

    let help = recall(&workspace, &["--help"]);
    assert!(text(&help.stdout).starts_with(usage));
    assert!(text(&help.stdout).contains("  --deadline DEADLINE   seconds before a slow source is given up (default 60)\n"));
}

#[test]
fn a_search_past_the_deadline_is_reported_and_the_program_ends() {
    // A pattern with lookbehind runs on the backtracking engine, where nested
    // alternatives over a long run of "a" take hours.
    let workspace = Workspace::new();
    let line = user_line(&format!("{}!", "a".repeat(60)));
    fs::write(workspace.harbor().join("s1.jsonl"), line.repeat(5)).unwrap();

    let started = Instant::now();
    let output = recall(&workspace, &["(a|aa)+(?<=b)", "--deadline", "1"]);

    assert!(started.elapsed() < Duration::from_secs(10), "it waited for the endless search");
    assert!(output.status.success());
    assert_eq!(text(&output.stdout), "No matches found.\n");
    assert!(text(&output.stderr).starts_with("claude: stopped, no answer after 1s. If its cache was being built"));
}

#[test]
fn rebuild_says_how_far_it_got() {
    let workspace = Workspace::new();
    one_session(&workspace);
    let output = recall(&workspace, &["--rebuild"]);
    let said = text(&output.stdout);
    assert!(said.starts_with("cache cleared\nclaude: reading the session files\n"), "{said}");
    assert!(said.contains("claude: cache and index ready in"), "{said}");
}

#[test]
fn hidden_models_stay_hidden_unless_the_whole_flag_is_given() {
    let workspace = Workspace::new();
    let open_code = recall::sources::opencode::OpenCode::new(workspace.home(), recall::hidden_models::HiddenModels::none());
    fs::create_dir_all(open_code.database.parent().unwrap()).unwrap();
    let connection = rusqlite::Connection::open(&open_code.database).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, title TEXT, directory TEXT, time_created INTEGER);
             CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, data TEXT);
             CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, data TEXT);
             INSERT INTO session VALUES ('ses_quietmodel', 'a', '/home/x/work/a', 1700000000000);
             INSERT INTO session VALUES ('ses_plain', 'b', '/home/x/work/b', 1700000100000);
             INSERT INTO message VALUES ('m1', 'ses_quietmodel', '{\"role\":\"assistant\",\"providerID\":\"quietmodel\",\"modelID\":\"quietmodel-chat\"}');
             INSERT INTO message VALUES ('m2', 'ses_plain', '{\"role\":\"user\"}');
             INSERT INTO part VALUES ('p1', 'm1', 'ses_quietmodel', 1700000001000, '{\"type\":\"text\",\"text\":\"nginx one\"}');
             INSERT INTO part VALUES ('p2', 'm2', 'ses_plain', 1700000101000, '{\"type\":\"text\",\"text\":\"nginx two\"}');",
        )
        .unwrap();
    drop(connection);
    let hidden_models_file = recall::hidden_models::HiddenModels::file_of(workspace.home());
    fs::create_dir_all(hidden_models_file.parent().unwrap()).unwrap();
    fs::write(&hidden_models_file, "# hidden by default\nquietmodel\nothermodel\n").unwrap();

    let without_from = text(&recall(&workspace, &["nginx"]).stdout);
    assert!(!without_from.contains("ses_plain") && !without_from.contains("ses_quietmodel"), "{without_from}");

    let hidden = recall(&workspace, &["nginx", "--from", "opencode"]);
    let shown = text(&hidden.stdout);
    assert!(shown.contains("ses_plain") && !shown.contains("ses_quietmodel"), "{shown}");

    let with_flag = text(&recall(&workspace, &["nginx", "--from", "opencode", "--include-hidden-models"]).stdout);
    assert!(with_flag.contains("ses_plain") && with_flag.contains("ses_quietmodel"), "{with_flag}");

    for arguments in [["--session", "ses_quietmodel"].as_slice(), &["--session", "ses_quietmodel", "--dump"], &["--session", "ses_quietmodel", "--turns", "1"], &["--session", "ses_quietmodel", "nginx"]] {
        let stopped = recall(&workspace, arguments);
        assert_eq!(stopped.status.code(), Some(1), "{arguments:?}");
        assert!(text(&stopped.stderr).starts_with("HiddenModel: session ses_quietmodel belongs to a hidden model (quietmodel, othermodel)"), "{}", text(&stopped.stderr));
    }
    assert!(recall(&workspace, &["--session", "ses_quietmodel", "--include-hidden-models"]).status.success());

    fs::remove_file(&hidden_models_file).unwrap();
    let no_file = text(&recall(&workspace, &["nginx", "--from", "opencode"]).stdout);
    assert!(no_file.contains("ses_plain") && no_file.contains("ses_quietmodel"), "{no_file}");

    fs::create_dir(&hidden_models_file).unwrap();
    let unreadable = recall(&workspace, &["nginx", "--from", "opencode"]);
    assert_eq!(unreadable.status.code(), Some(1));
    assert!(text(&unreadable.stderr).starts_with("HiddenModelsFile: cannot read "), "{}", text(&unreadable.stderr));
    assert!(text(&unreadable.stdout).is_empty());

    let abbreviated = recall(&workspace, &["nginx", "--include-hidden"]);
    assert_eq!(abbreviated.status.code(), Some(2));
    assert!(text(&abbreviated.stderr).contains("unrecognized arguments: --include-hidden"));
}
