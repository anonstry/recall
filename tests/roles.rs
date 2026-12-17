//! The conversation first among the three lines a session shows, and `--role`.

mod common;

use std::fs;
use std::process::Command;

use chrono::NaiveDate;
use common::Workspace;
use recall::cli::{Parsed, parse};
use recall::pattern::Pattern;
use recall::report::{View, render, shown_matches};
use recall::session::{Match, Session};
use recall::sources::{Source, keep_roles};
use serde_json::json;

fn said(role: &str, text: &str) -> Match {
    Match { role: role.into(), snippet: text.into(), when: None }
}

fn session(id: &str, day: u32, matches: Vec<Match>) -> Session {
    Session {
        source: "claude".into(),
        id: id.into(),
        resume: format!("claude --resume {id}"),
        when: NaiveDate::from_ymd_opt(2026, 11, day).unwrap().and_hms_opt(10, 0, 0),
        matches,
        ..Session::default()
    }
}

fn page(sessions: Vec<Session>, view: View) -> String {
    let (mut out, mut errors) = (Vec::new(), Vec::new());
    render(&mut out, &mut errors, sessions, &[], 20, view).unwrap();
    String::from_utf8(out).unwrap()
}

#[test]
fn a_user_line_after_tool_lines_is_shown() {
    let matches = vec![said("tool", "t0"), said("tool", "t1"), said("tool", "t2"), said("tool", "t3"), said("user", "u4")];
    let shown: Vec<&str> = shown_matches(&matches, 3).iter().map(|found| found.snippet.as_str()).collect();
    assert_eq!(shown, ["t0", "t1", "u4"]);
}

#[test]
fn the_three_chosen_print_in_conversation_order() {
    let matches = vec![
        said("tool", "t0"),
        said("assistant", "a1"),
        said("command", "c2"),
        said("system", "s3"),
        said("user", "u4"),
        said("assistant", "a5"),
    ];
    let shown: Vec<&str> = shown_matches(&matches, 3).iter().map(|found| found.snippet.as_str()).collect();
    assert_eq!(shown, ["a1", "u4", "a5"]);

    let commands_before_rest = vec![said("summary", "s0"), said("command", "c1"), said("tool", "t2"), said("command", "c3")];
    let shown: Vec<&str> = shown_matches(&commands_before_rest, 3).iter().map(|found| found.snippet.as_str()).collect();
    assert_eq!(shown, ["s0", "c1", "c3"]);
}

#[test]
fn the_header_counts_every_match_and_matches_chooses_how_many_show() {
    let matches = vec![said("tool", "t0"), said("tool", "t1"), said("user", "u2"), said("tool", "t3"), said("tool", "t4")];
    let printed = page(vec![session("s1", 13, matches.clone())], View::default());
    assert!(printed.ends_with("· s1 · 5 matches (1 user, 4 tool)\n  user · u2\n\n"), "{printed}");
    let three = page(vec![session("s1", 13, matches)], View { matches_shown: 3, ..View::default() });
    assert!(three.ends_with("· s1 · 5 matches (1 user, 4 tool)\n  tool · t0\n  tool · t1\n  user · u2\n\n"), "{three}");
}

#[test]
fn keeping_roles_drops_other_matches_and_sessions_left_empty() {
    let mut sessions = vec![
        session("s1", 13, vec![said("tool", "t0"), said("user", "u1")]),
        session("s2", 12, vec![said("tool", "t0")]),
    ];
    keep_roles(&mut sessions, &["user".to_string()]);
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].matches, vec![said("user", "u1")]);
    let printed = page(sessions, View::default());
    assert!(printed.starts_with("\n1 matches in 1 sessions · claude 1\n"), "{printed}");
}

fn roles_of(line: &[&str]) -> Result<Option<Vec<String>>, String> {
    match parse(&line.iter().map(|word| word.to_string()).collect::<Vec<_>>())? {
        Parsed::Run(arguments) => Ok(arguments.roles),
        Parsed::Help => Err("help".into()),
    }
}

#[test]
fn role_takes_known_roles_and_names_them_when_one_is_unknown() {
    assert_eq!(roles_of(&["x", "--role", "user,assistant"]).unwrap(), Some(vec!["user".into(), "assistant".into()]));
    assert_eq!(roles_of(&["x", "--role=Command"]).unwrap(), Some(vec!["command".into()]));
    assert_eq!(roles_of(&["x"]).unwrap(), None);
    assert_eq!(
        roles_of(&["x", "--role", "user,owner"]).unwrap_err(),
        "argument --role: unknown role(s): owner. known: user, assistant, command, tool, system, summary"
    );
}

/// A Claude session where the word is in a tool result, a command and a line the user typed.
fn one_session(workspace: &Workspace) {
    let lines = [
        json!({"type": "user", "timestamp": "2026-11-12T06:00:00.000Z", "message": {"content": [{"type": "tool_result", "tool_use_id": "t", "content": "deploy log"}]}}),
        json!({"type": "assistant", "timestamp": "2026-11-12T06:01:00.000Z", "message": {"content": [{"type": "tool_use", "name": "Bash", "input": {"command": "make deploy"}}]}}),
        json!({"type": "user", "timestamp": "2026-11-12T06:02:00.000Z", "origin": {"kind": "human"}, "message": {"content": "o deploy quebrou"}}),
    ];
    fs::write(workspace.harbor().join("s1.jsonl"), lines.iter().map(|line| line.to_string() + "\n").collect::<String>()).unwrap();
    fs::write(workspace.harbor().join("s2.jsonl"), lines[0].to_string() + "\n").unwrap();
}

#[test]
fn the_claude_source_filters_roles_in_its_query() {
    let workspace = Workspace::new();
    one_session(&workspace);
    let claude = workspace.claude();
    let pattern = Pattern::new("deploy").unwrap();
    let roles = |sessions: Vec<Session>| -> Vec<(String, Vec<String>)> {
        let mut found: Vec<_> = sessions.into_iter().map(|s| (s.id, s.matches.into_iter().map(|m| m.role).collect())).collect();
        found.sort();
        found
    };
    assert_eq!(
        roles(claude.search_by_role(&pattern, None, Some(&["command".into(), "user".into()])).unwrap()),
        [("s1".to_string(), vec!["command".to_string(), "user".to_string()])]
    );
    assert_eq!(roles(claude.search_by_role(&pattern, None, None).unwrap()).len(), 2);
}

fn recall(workspace: &Workspace, arguments: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_recall"))
        .args(arguments)
        .env("HOME", workspace.home())
        .env("RECALL_CACHE_DIR", workspace.cache())
        .env("TZ", "UTC")
        .env_remove("GROK_HOME")
        .env_remove("GROK_BOT_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .output()
        .unwrap();
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn role_works_with_count_and_oldest() {
    let workspace = Workspace::new();
    one_session(&workspace);

    let counted = recall(&workspace, &["deploy", "--role", "tool", "--count"]);
    assert!(counted.starts_with("\n2 matches in 2 sessions · claude 2\n"), "{counted}");
    let counted = recall(&workspace, &["deploy", "--role", "user", "--count"]);
    assert!(counted.starts_with("\n1 matches in 1 sessions · claude 1\n"), "{counted}");

    let oldest = recall(&workspace, &["deploy", "--role", "command", "--oldest"]);
    assert!(oldest.contains("  command · 2026-11-12 06:01 · make deploy\n"), "{oldest}");
    assert!(!oldest.contains("deploy log") && !oldest.contains("o deploy quebrou"));
}
