//! The compact list, and the search inside one session.

mod common;

use std::fs;
use std::process::{Command, Output};

use common::Workspace;
use recall::cli::{DEFAULT_LIMIT, DEFAULT_MATCHES, Parsed, parse};
use recall::report::header_of;
use recall::session::{Match, Session};
use serde_json::{Value, json};

fn recall(workspace: &Workspace, arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_recall"))
        .args(arguments)
        .env("HOME", workspace.home())
        .env("RECALL_CACHE_DIR", workspace.cache())
        .env("TZ", "UTC")
        .env_remove("GROK_HOME")
        .env_remove("GROK_BOT_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .output()
        .unwrap()
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).unwrap()
}

fn line(kind: &str, minute: u32, content: Value) -> String {
    let mut entry = json!({"type": kind, "timestamp": format!("2026-11-12T06:{minute:02}:00.000Z"), "message": {"content": content}});
    if kind == "user" && content.is_string() {
        entry["origin"] = json!({"kind": "human"});
    }
    entry.to_string() + "\n"
}

/// Ten turns: the word `deploy` in turns 2, 3 and 9 (numbered from 1).
fn ten_turns(workspace: &Workspace) {
    let turns = [
        line("user", 0, json!("vamos ver o servidor")),
        line("assistant", 1, json!([{"type": "text", "text": "Vou olhar o deploy de ontem."}])),
        line("assistant", 2, json!([{"type": "tool_use", "name": "Bash", "input": {"command": "make deploy"}}])),
        line("user", 3, json!([{"type": "tool_result", "tool_use_id": "t", "content": format!("building {}", "z".repeat(400))}])),
        line("assistant", 4, json!([{"type": "text", "text": "Compilou."}])),
        line("user", 5, json!("ok")),
        line("assistant", 6, json!([{"type": "text", "text": "Mais alguma coisa?"}])),
        line("user", 7, json!("sim")),
        line("user", 8, json!("o deploy quebrou de novo")),
        line("assistant", 9, json!([{"type": "text", "text": "Vejo agora."}])),
    ];
    let session = workspace.harbor().join("s1.jsonl");
    fs::write(&session, turns.concat()).unwrap();
    // Last written when its last turn was said: 2026-11-12 06:09 UTC.
    let written = chrono::NaiveDate::from_ymd_opt(2026, 11, 12).unwrap().and_hms_opt(6, 9, 0).unwrap().and_utc().timestamp();
    let modified = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(written as u64);
    fs::OpenOptions::new().write(true).open(&session).unwrap().set_modified(modified).unwrap();
}

#[test]
fn a_session_header_names_everything_on_one_line() {
    let said = |role: &str| Match { role: role.into(), snippet: "x".into(), when: None };
    let session = Session {
        source: "codex".into(),
        id: "conversation".into(),
        open_id: "thread".into(),
        project: "harbor".into(),
        matches: vec![said("tool"), said("system"), said("user"), said("command"), said("user"), said("assistant"), said("summary")],
        ..Session::default()
    };
    assert_eq!(
        header_of(&session),
        "unknown date · codex · - · thread · 7 matches (2 user, 1 assistant, 1 command, 1 tool, 1 summary, 1 system)"
            .replace("· - ·", "· harbor ·")
    );
    let partial = Session { source: "gemini".into(), id: "s".into(), partial: true, matches: vec![said("user")], ..Session::default() };
    assert_eq!(header_of(&partial), "unknown date · gemini · - · s · 1 matches (1 user) · partial");
    let tagged = Session { tag: "user prompts only".into(), ..partial };
    assert!(header_of(&tagged).ends_with(" · user prompts only"));
}

fn arguments(line: &[&str]) -> Result<recall::cli::Arguments, String> {
    match parse(&line.iter().map(|word| word.to_string()).collect::<Vec<_>>())? {
        Parsed::Run(arguments) => Ok(arguments),
        Parsed::Help => Err("help".into()),
    }
}

#[test]
fn the_list_shows_twenty_five_sessions_and_three_matches_each_by_default() {
    let parsed = arguments(&["deploy"]).unwrap();
    assert_eq!((parsed.limit, DEFAULT_LIMIT, parsed.matches_shown, DEFAULT_MATCHES), (25, 25, 3, 3));
    assert_eq!(arguments(&["deploy", "--matches", "1"]).unwrap().matches_shown, 1);
}

#[test]
fn bad_session_flags_are_refused_as_argparse_refuses_them() {
    let refused = [
        (vec!["deploy", "--matches", "0"], "argument --matches: must be 1 or more"),
        (vec!["--turns", "3-5"], "argument --turns: not allowed without --session"),
        (vec!["deploy", "--context", "2"], "argument --context: not allowed without --session"),
        (vec!["-s", "s1", "--turns", "5-3"], "argument --turns: invalid range: '5-3' (use A-B or A, counting from 1)"),
        (vec!["-s", "s1", "--turns", "0"], "argument --turns: invalid range: '0' (use A-B or A, counting from 1)"),
        (vec!["-s", "s1", "--turns", "x-y"], "argument --turns: invalid range: 'x-y' (use A-B or A, counting from 1)"),
        (vec!["-s", "s1", "--context", "-1", "x"], "argument --context: must be 0 or more"),
        (vec!["-s", "s1", "--turns", "2", "deploy"], "argument --turns: not allowed with a query; search the session, or print its turns"),
    ];
    for (line, message) in refused {
        assert_eq!(arguments(&line).unwrap_err(), message, "{line:?}");
    }
    let workspace = Workspace::new();
    let output = recall(&workspace, &["deploy", "--matches", "0"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).ends_with("recall: error: argument --matches: must be 1 or more\n"));
}

#[test]
fn inside_a_session_each_match_comes_with_the_turns_around_it() {
    let workspace = Workspace::new();
    ten_turns(&workspace);

    let output = recall(&workspace, &["--session", "s1", "deploy"]);

    let expected = "\n2026-11-12 06:09 · claude · harbor · s1 · 3 of 10 turns match\nResume: claude --resume s1\n\n\
        \x20 1 · user · 2026-11-12 06:00 · context · vamos ver o servidor\n\
        > 2 · assistant · 2026-11-12 06:01 · Vou olhar o deploy de ontem.\n\
        > 3 · command · 2026-11-12 06:02 · make deploy\n";
    let printed = stdout(&output);
    assert!(printed.starts_with(expected), "{printed}");
    // A context turn is cut to about 300 characters and says it is context.
    let fourth = printed.lines().find(|line| line.starts_with("  4 · tool")).unwrap();
    assert!(fourth.contains(" · context · building ") && fourth.ends_with("...") && fourth.chars().count() < 360, "{fourth}");
    // A gap between groups is one line; the last group runs to its context.
    assert!(printed.contains("\n  ... (3 turns)\n  8 · user · 2026-11-12 06:07 · context · sim\n> 9 · user · 2026-11-12 06:08 · o deploy quebrou de novo\n  10 · assistant · 2026-11-12 06:09 · context · Vejo agora.\n\n"), "{printed}");
}

#[test]
fn context_and_role_choose_what_shows() {
    let workspace = Workspace::new();
    ten_turns(&workspace);

    let bare = stdout(&recall(&workspace, &["--session", "s1", "deploy", "--context", "0"]));
    assert!(bare.contains("  ... (1 turns)\n> 2 · assistant") && bare.contains("> 3 · command · ") && bare.contains("  ... (5 turns)\n> 9 · user"), "{bare}");
    assert!(!bare.contains(" · context · "));

    let owner = stdout(&recall(&workspace, &["--session", "s1", "deploy", "--role", "user", "--context", "0"]));
    assert!(owner.contains("· 1 of 10 turns match\n") && owner.contains("> 9 · user · "), "{owner}");

    let none = stdout(&recall(&workspace, &["--session", "s1", "nada disso"]));
    assert!(none.contains("· 0 of 10 turns match\n") && none.ends_with("No matches found in this session.\n"), "{none}");
}

#[test]
fn turns_print_whole_and_number_like_the_search_and_the_dump() {
    let workspace = Workspace::new();
    ten_turns(&workspace);

    let some = stdout(&recall(&workspace, &["--session", "s1", "--turns", "3-4"]));
    assert!(some.starts_with("\n2026-11-12 06:09 · claude · harbor · s1 · turns 3-4 of 10\nResume: claude --resume s1\n\n3 · command · 2026-11-12 06:02 · make deploy\n\n4 · tool · 2026-11-12 06:03 · building "), "{some}");
    assert!(some.contains(&"z".repeat(400)), "a turn prints whole");

    let one = stdout(&recall(&workspace, &["--session", "s1", "--turns", "9"]));
    assert!(one.ends_with("9 · user · 2026-11-12 06:08 · o deploy quebrou de novo\n\n"), "{one}");

    // The dump keeps its lines; its ninth turn is turn 9.
    let dump = stdout(&recall(&workspace, &["--session", "s1", "--dump"]));
    let ninth = dump.split("\n\n").filter(|block| !block.trim().is_empty()).nth(9).unwrap();
    assert_eq!(ninth, "user · o deploy quebrou de novo");

    let past = recall(&workspace, &["--session", "s1", "--turns", "11-12"]);
    assert_eq!(past.status.code(), Some(1));
    assert!(stderr(&past).contains("the session has 10 turns; there is no turn 11"), "{}", stderr(&past));
    let clipped = stdout(&recall(&workspace, &["--session", "s1", "--turns", "10-99"]));
    assert!(clipped.contains("· turns 10-10 of 10\n"), "{clipped}");
}

#[test]
fn a_codex_session_is_searched_inside_with_the_times_it_records() {
    let workspace = Workspace::new();
    let day = workspace.home().join(".codex/sessions/2026/11/17");
    fs::create_dir_all(&day).unwrap();
    let records = [
        json!({"type": "session_meta", "timestamp": "2026-11-17T10:00:00.000Z", "payload": {"session_id": "abc", "cwd": "/home/x/work/harbor"}}),
        json!({"type": "response_item", "timestamp": "2026-11-17T10:01:00.000Z", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "faz o merge"}]}}),
        json!({"type": "response_item", "timestamp": "2026-11-17T10:02:00.000Z", "payload": {"type": "function_call", "name": "exec_command", "arguments": json!({"cmd": "gh pr merge 141"}).to_string()}}),
    ];
    fs::write(day.join("rollout-2026-11-17T10-00-00-abc.jsonl"), records.iter().map(Value::to_string).collect::<Vec<_>>().join("\n")).unwrap();

    let printed = stdout(&recall(&workspace, &["--session", "abc", "gh pr merge"]));
    assert!(printed.contains("· codex · harbor · abc · 1 of 2 turns match\nResume: codex resume abc\n"), "{printed}");
    assert!(printed.contains("  1 · user · 2026-11-17 10:01 · context · faz o merge\n> 2 · command · 2026-11-17 10:02 · gh pr merge 141\n"), "{printed}");

    let listed = stdout(&recall(&workspace, &["gh pr merge", "--from", "codex"]));
    assert!(listed.contains(" · codex · harbor · abc · 1 matches (1 command)\n  command · gh pr merge 141\n"), "{listed}");
}
