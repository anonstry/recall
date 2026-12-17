//! The tool calls of Claude and Codex, kept as turns with the role `command`.

mod common;

use std::fs;
use std::process::Command;

use common::{Workspace, search};
use recall::cache;
use recall::pattern::Pattern;
use recall::session::Session;
use recall::sources::Source;
use recall::sources::claude::command_of;
use recall::sources::codex::{Codex, command_of as codex_command_of};
use serde_json::{Value, json};

fn call(name: &str, input: Value) -> Value {
    json!({"type": "tool_use", "id": "toolu_1", "name": name, "input": input})
}

fn assistant(blocks: Value) -> String {
    json!({"type": "assistant", "timestamp": "2026-11-17T10:00:00.000Z", "message": {"role": "assistant", "content": blocks}}).to_string() + "\n"
}

fn tool_result(text: &str) -> String {
    json!({"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": text}]}})
        .to_string()
        + "\n"
}

fn typed(text: &str) -> String {
    json!({"type": "user", "origin": {"kind": "human"}, "message": {"role": "user", "content": text}}).to_string() + "\n"
}

#[test]
fn each_tool_gives_its_command_line_and_the_others_give_none() {
    let shapes = [
        (call("Bash", json!({"command": "docker run --rm alpine", "description": "run it"})), Some("docker run --rm alpine")),
        (call("Read", json!({"file_path": "/x/a.rs", "offset": 3})), Some("Read /x/a.rs")),
        (call("Edit", json!({"file_path": "/x/a.rs", "old_string": "old", "new_string": "new"})), Some("Edit /x/a.rs")),
        (call("Write", json!({"file_path": "/x/b.rs", "content": "fn secret() {}"})), Some("Write /x/b.rs")),
        (call("NotebookEdit", json!({"notebook_path": "/x/n.ipynb", "new_source": "x = 1"})), Some("NotebookEdit /x/n.ipynb")),
        (call("Grep", json!({"pattern": "fn main", "path": "/x", "-n": true})), Some("Grep fn main in /x")),
        (call("Grep", json!({"pattern": "fn main"})), Some("Grep fn main")),
        (call("Glob", json!({"pattern": "**/*.rs", "path": "/x"})), Some("Glob **/*.rs in /x")),
        (call("WebFetch", json!({"url": "https://example.com/a", "prompt": "summarise"})), Some("WebFetch https://example.com/a")),
        (call("WebSearch", json!({"query": "rust fts5 trigram"})), Some("WebSearch rust fts5 trigram")),
        (call("mcp__playwright__browser_navigate", json!({"url": "https://example.com"})), None),
        (call("Agent", json!({"prompt": "go find it"})), None),
        (call("TaskStop", json!({"task_id": "t1"})), None),
        (call("Bash", json!({})), None),
    ];
    for (block, expected) in shapes {
        assert_eq!(command_of(&block).as_deref(), expected, "{block}");
    }
}

/// (seq, role, text) of every cached turn of a file, after a search syncs it.
fn cached(workspace: &Workspace, file: &std::path::Path) -> Vec<(i64, String, String)> {
    search(&workspace.claude(), "x", None);
    let connection = cache::open(&workspace.cache(), "claude").unwrap();
    let mut statement = connection.prepare("SELECT seq, role, text FROM msg WHERE path = ? ORDER BY seq").unwrap();
    statement
        .query_map([file.to_string_lossy()], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn session_with_a_command(workspace: &Workspace) -> std::path::PathBuf {
    let session = workspace.harbor().join("s1.jsonl");
    fs::write(
        &session,
        typed("roda o census")
            + &assistant(json!([{"type": "text", "text": "Rodando."}, call("Bash", json!({"command": "python3 census2.py --all"}))]))
            + &tool_result("2486 calls")
            + &assistant(json!([call("Write", json!({"file_path": "/x/notes.md", "content": "the hidden contents"}))]))
            + &tool_result("written"),
    )
    .unwrap();
    session
}

#[test]
fn a_command_sits_after_the_text_that_called_it_and_before_its_result() {
    let workspace = Workspace::new();
    let session = session_with_a_command(&workspace);
    let turns: Vec<(i64, String, String)> = cached(&workspace, &session);
    let expected = [
        (0, "user", "roda o census"),
        (1, "assistant", "Rodando."),
        (2, "command", "python3 census2.py --all"),
        (3, "tool", "2486 calls"),
        (4, "command", "Write /x/notes.md"),
        (5, "tool", "written"),
    ];
    let expected: Vec<(i64, String, String)> = expected.iter().map(|(seq, role, text)| (*seq, role.to_string(), text.to_string())).collect();
    assert_eq!(turns, expected);
}

#[test]
fn a_search_for_a_command_finds_it_as_a_command() {
    let workspace = Workspace::new();
    session_with_a_command(&workspace);
    let sessions = search(&workspace.claude(), r"census2\.py", None);
    let found: Vec<(&str, &str)> = sessions[0].matches.iter().map(|m| (m.role.as_str(), m.snippet.as_str())).collect();
    assert_eq!(found, [("command", "python3 census2.py --all")]);
}

#[test]
fn a_written_files_contents_are_not_indexed() {
    let workspace = Workspace::new();
    session_with_a_command(&workspace);
    assert!(search(&workspace.claude(), "hidden contents", None).is_empty());
    assert_eq!(search(&workspace.claude(), "notes\\.md", None)[0].matches[0].role, "command");
}

#[test]
fn a_subagents_commands_stay_commands() {
    let workspace = Workspace::new();
    let directory = workspace.harbor().join("11111111-aaaa").join("subagents");
    fs::create_dir_all(&directory).unwrap();
    let agent = directory.join("agent-abc.jsonl");
    fs::write(&agent, typed("brief: check docker") + &assistant(json!([call("Bash", json!({"command": "docker ps"}))]))).unwrap();
    let roles: Vec<String> = cached(&workspace, &agent).into_iter().map(|(_, role, _)| role).collect();
    assert_eq!(roles, ["assistant", "command"]);
}

#[test]
fn the_dump_marks_the_commands() {
    let workspace = Workspace::new();
    session_with_a_command(&workspace);
    let output = Command::new(env!("CARGO_BIN_EXE_recall"))
        .args(["--session", "s1", "--dump"])
        .env("HOME", workspace.home())
        .env("RECALL_CACHE_DIR", workspace.cache())
        .output()
        .unwrap();
    let printed = String::from_utf8(output.stdout).unwrap();
    assert!(printed.contains("\ncommand · python3 census2.py --all\n"), "{printed}");
    assert!(printed.contains("\ncommand · Write /x/notes.md\n"));
    assert!(!printed.contains("hidden contents"));
}

// ---- Codex ----------------------------------------------------------------

fn function_call(name: &str, arguments: Value) -> Value {
    json!({"type": "function_call", "name": name, "arguments": arguments.to_string(), "call_id": "c1"})
}

fn custom_call(name: &str, input: &str) -> Value {
    json!({"type": "custom_tool_call", "name": name, "input": input, "call_id": "c1"})
}

#[test]
fn codex_shell_calls_give_their_commands() {
    let exec_command = function_call("exec_command", json!({"cmd": "gh pr merge 141 --squash", "workdir": "/x"}));
    assert_eq!(codex_command_of(&exec_command).as_deref(), Some("gh pr merge 141 --squash"));

    let one = custom_call("exec", "const r = await tools.exec_command({cmd:\"rg -n 'lantern' /x\",max_output_tokens:2000});\ntext(r.output);\n");
    assert_eq!(codex_command_of(&one).as_deref(), Some("rg -n 'lantern' /x"));

    let two = custom_call("exec", "await tools.exec_command({cmd: 'git status'});\nawait tools.exec_command({ cmd: `ls -la\\n/tmp` });");
    assert_eq!(codex_command_of(&two).as_deref(), Some("git status\nls -la\n/tmp"));

    let code = "const cmds = [\"git log\", \"git status\"];\nfor (const c of cmds) await tools.exec_command({cmd: c});";
    assert_eq!(codex_command_of(&custom_call("exec", code)).as_deref(), Some(code));

    for other in [function_call("wait", json!({"cell_id": "1"})), function_call("view_image", json!({"path": "/x.png"}))] {
        assert_eq!(codex_command_of(&other), None);
    }
}

#[test]
fn a_codex_patch_gives_its_paths_and_never_its_contents() {
    let patch = "*** Begin Patch\n*** Update File: /x/config.toml\n@@\n+secret = 1\n*** Add File: /x/new.md\n+hidden line\n*** End Patch";
    assert_eq!(codex_command_of(&custom_call("apply_patch", patch)).as_deref(), Some("apply_patch /x/config.toml /x/new.md"));

    let code = "const p = \"*** Begin Patch\\n*** Update File: /x/a.rs\\n+hidden line\\n*** End Patch\";\nawait tools.apply_patch(p);\nawait tools.exec_command({cmd: \"cargo test\"});";
    let command = codex_command_of(&custom_call("exec", code)).unwrap();
    assert!(command.contains("apply_patch /x/a.rs") && command.contains("cargo test"), "{command}");
    assert!(!command.contains("hidden line"));
}

#[test]
fn a_codex_search_finds_the_command_in_its_place() {
    let workspace = Workspace::new();
    let day = workspace.home().join(".codex/sessions/2026/11/17");
    fs::create_dir_all(&day).unwrap();
    let lines = [
        json!({"type": "session_meta", "payload": {"session_id": "abc", "cwd": "/home/x/work/harbor"}}),
        json!({"type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "faz o merge"}]}}),
        json!({"type": "response_item", "payload": function_call("exec_command", json!({"cmd": "gh pr merge 141"}))}),
        json!({"type": "response_item", "payload": {"type": "function_call_output", "call_id": "c1", "output": "merged"}}),
        json!({"type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Feito."}]}}),
    ];
    fs::write(day.join("rollout-2026-11-17T10-00-00-abc.jsonl"), lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n")).unwrap();
    let codex = Codex::new(workspace.home(), workspace.cache());

    let found: Vec<Session> = codex.search(&Pattern::new("gh pr merge").unwrap(), None).unwrap();
    assert_eq!(found[0].matches[0].role, "command");
    let turns = codex.transcript(&codex.by_id("abc").unwrap().unwrap()).unwrap();
    let roles: Vec<&str> = turns.iter().map(|(role, _)| role.as_str()).collect();
    assert_eq!(roles, ["user", "command", "assistant"]);
}
