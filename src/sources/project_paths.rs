//! The absolute project paths this machine has worked in.
//!
//! Gemini CLI names its per-project temp dir sha256(<absolute project root>), a
//! one-way hash. We cannot invert it, but the other agents *do* record their
//! cwd, so we hash the paths they know about and look the Gemini dirs up in that map.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use serde_json::Value;
use sha2::{Digest, Sha256};

use super::connect_read_only;
use super::files::{entries_named_below, named_like};

/// Where the other agents record the folders they worked in.
#[derive(Debug, Clone)]
pub struct ProjectRoots {
    pub claude_projects: PathBuf,
    pub codex_sessions: PathBuf,
    pub opencode_database: PathBuf,
}

impl ProjectRoots {
    pub fn new(home: &Path) -> ProjectRoots {
        ProjectRoots {
            claude_projects: home.join(".claude").join("projects"),
            codex_sessions: home.join(".codex").join("sessions"),
            opencode_database: home.join(".local").join("share").join("opencode").join("opencode.db"),
        }
    }

    /// Claude encodes the path by swapping every "/" for "-", which is lossy
    /// when a directory itself contains a dash. Keep only what resolves on disk.
    fn paths_claude_knows(&self) -> BTreeSet<String> {
        let Ok(listing) = std::fs::read_dir(&self.claude_projects) else { return BTreeSet::new() };
        listing
            .filter_map(Result::ok)
            .filter(|entry| entry.path().is_dir())
            .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
            .map(|name| format!("/{}", name.trim_start_matches('-').replace('-', "/")))
            .filter(|candidate| Path::new(candidate).is_dir())
            .collect()
    }

    /// The cwd of each plain rollout's session_meta, the first record.
    fn paths_codex_knows(&self) -> BTreeSet<String> {
        let mut paths = BTreeSet::new();
        for rollout in entries_named_below(&self.codex_sessions, &|name| named_like(name, "rollout-", ".jsonl")) {
            // Python reads it strictly: a file that is not UTF-8 stops there.
            let Ok(bytes) = std::fs::read(&rollout) else { continue };
            let Ok(text) = String::from_utf8(crate::json::universal_newlines(&bytes)) else { continue };
            for line in text.split_inclusive('\n') {
                let Ok(entry) = serde_json::from_str::<Value>(line) else { break };
                if entry.get("type").and_then(Value::as_str) == Some("session_meta") {
                    let cwd = entry.get("payload").and_then(|payload| payload.get("cwd")).and_then(Value::as_str);
                    if let Some(cwd) = cwd.filter(|cwd| !cwd.is_empty()) {
                        paths.insert(cwd.to_string());
                    }
                    break;
                }
            }
        }
        paths
    }

    fn paths_opencode_knows(&self) -> BTreeSet<String> {
        if !self.opencode_database.exists() {
            return BTreeSet::new();
        }
        let read = || -> rusqlite::Result<BTreeSet<String>> {
            let connection = connect_read_only(&self.opencode_database)?;
            let mut statement = connection.prepare("SELECT DISTINCT directory FROM session WHERE directory IS NOT NULL")?;
            let directories = statement.query_map([], |row| row.get::<_, Option<String>>(0))?.collect::<Result<Vec<_>, _>>()?;
            Ok(directories.into_iter().flatten().filter(|directory| !directory.is_empty()).collect())
        };
        read().unwrap_or_default()
    }

    /// sha256(abs path) -> abs path, for every project path we can observe.
    pub fn hash_to_path(&self) -> HashMap<String, String> {
        let mut paths = self.paths_claude_knows();
        paths.extend(self.paths_codex_knows());
        paths.extend(self.paths_opencode_knows());
        paths.into_iter().map(|path| (hex_sha256(&path), path)).collect()
    }
}

pub fn hex_sha256(text: &str) -> String {
    Sha256::digest(text.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}
