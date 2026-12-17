//! A throwaway home for the Claude source: its projects folder and its cache.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};

use recall::pattern::Pattern;
use recall::session::Session;
use recall::sources::Source;
use recall::sources::claude::Claude;
use serde_json::json;
use tempfile::TempDir;

pub struct Workspace {
    pub root: TempDir,
}

impl Workspace {
    pub fn new() -> Workspace {
        Workspace { root: tempfile::tempdir().expect("a temp dir") }
    }

    pub fn home(&self) -> &Path {
        self.root.path()
    }

    pub fn projects(&self) -> PathBuf {
        self.home().join(".claude").join("projects")
    }

    pub fn cache(&self) -> PathBuf {
        self.home().join("cache")
    }

    /// The project folder of /home/x/work/harbor, created.
    pub fn harbor(&self) -> PathBuf {
        let directory = self.projects().join("-home-x-work-harbor");
        fs::create_dir_all(&directory).unwrap();
        directory
    }

    pub fn claude(&self) -> Claude {
        Claude::new(self.projects(), self.cache())
    }
}

/// One user turn as Claude Code writes it, with its newline.
pub fn user_line(text: &str) -> String {
    json!({"type": "user", "message": {"content": [{"type": "text", "text": text}]}}).to_string() + "\n"
}

/// The turns as a session file; the last line without its newline, as Python's test wrote it.
pub fn write_turns(path: &Path, texts: &[&str]) {
    let lines: Vec<String> = texts.iter().map(|text| user_line(text).trim_end().to_string()).collect();
    fs::write(path, lines.join("\n")).unwrap();
}

/// The turns as a session file, every line ending in a newline.
pub fn write_lines(path: &Path, texts: &[&str]) {
    fs::write(path, texts.iter().map(|text| user_line(text)).collect::<String>()).unwrap();
}

pub fn search(claude: &Claude, term: &str, project: Option<&str>) -> Vec<Session> {
    let pattern = Pattern::new(term).expect("a valid pattern");
    claude.search(&pattern, project).expect("the search answers")
}

pub fn fixture(name: &str) -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join(name)).unwrap()
}

/// Read-only from now on, as a sandbox sees the cache; writable again when dropped.
pub struct Locked(PathBuf);

impl Locked {
    pub fn cache_of(workspace: &Workspace) -> Locked {
        use std::os::unix::fs::PermissionsExt;
        let directory = workspace.cache();
        for entry in fs::read_dir(&directory).unwrap() {
            fs::set_permissions(entry.unwrap().path(), fs::Permissions::from_mode(0o400)).unwrap();
        }
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o500)).unwrap();
        Locked(directory)
    }
}

impl Drop for Locked {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
        if let Ok(entries) = fs::read_dir(&self.0) {
            for entry in entries.flatten() {
                let _ = fs::set_permissions(entry.path(), fs::Permissions::from_mode(0o600));
            }
        }
    }
}
