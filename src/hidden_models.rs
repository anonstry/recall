//! Models whose sessions recall hides unless the user asks for them by name.
//! The names live in a file of the user's, never in this code: one name per
//! line, `#` for a comment. A name hides every session where a provider id or a
//! model id contains it, in any case.

use std::path::{Path, PathBuf};

use crate::failure::SourceError;

/// The names one run hides. Only `--include-hidden-models` shows them.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HiddenModels {
    names: Vec<String>,
}

impl HiddenModels {
    /// Hides nothing: the run with `--include-hidden-models`, or a user with no file.
    pub fn none() -> HiddenModels {
        HiddenModels::default()
    }

    /// Hides these names.
    pub fn named(names: &[&str]) -> HiddenModels {
        HiddenModels { names: names.iter().map(|name| name.to_lowercase()).collect() }
    }

    /// `$XDG_CONFIG_HOME/recall/hidden-models`, or `~/.config/recall/hidden-models`.
    pub fn file_of(home: &Path) -> PathBuf {
        let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config"));
        config.join("recall").join("hidden-models")
    }

    /// The names of the file. No file hides nothing; a file that cannot be read is an error,
    /// so that a broken file never shows what it was meant to hide.
    pub fn from_file(path: &Path) -> Result<HiddenModels, SourceError> {
        match std::fs::read_to_string(path) {
            Ok(text) => Ok(HiddenModels::listed_in(&text)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(HiddenModels::none()),
            Err(error) => Err(SourceError::new("HiddenModelsFile", format!("cannot read {}: {error}", path.display()))),
        }
    }

    /// One name per line; blank lines and `#` comments are skipped.
    pub fn listed_in(text: &str) -> HiddenModels {
        let names: Vec<&str> = text.lines().map(|line| line.split('#').next().unwrap_or("").trim()).filter(|name| !name.is_empty()).collect();
        HiddenModels::named(&names)
    }

    /// The names to hide, lowercase, for a query to compare against.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    pub fn hides_anything(&self) -> bool {
        !self.names.is_empty()
    }

    /// Whether a provider id or a model id, as a source recorded it, is of a hidden model.
    pub fn hides(&self, recorded: &str) -> bool {
        let recorded = recorded.to_lowercase();
        self.names.iter().any(|name| recorded.contains(name))
    }

    /// What `--session` answers for a hidden session, in every source.
    pub fn refusal(&self, session_id: &str) -> SourceError {
        SourceError::new(
            "HiddenModel",
            format!(
                "session {session_id} belongs to a hidden model ({}); recall opens it only with --include-hidden-models, and an agent passes that flag only when the user asks for those models by name",
                self.listed()
            ),
        )
    }

    /// The names joined for a message: `a`, or `a, b`.
    pub fn listed(&self) -> String {
        self.names.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_gives_one_name_per_line_without_comments() {
        let hidden = HiddenModels::listed_in("# models I hide\nModel-A\n\n  model-b  # its provider too\n");
        assert_eq!(hidden.names(), ["model-a", "model-b"]);
        assert!(!HiddenModels::listed_in("# nothing\n\n").hides_anything());
    }

    #[test]
    fn no_file_hides_nothing_and_an_unreadable_one_is_an_error() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("hidden-models");
        assert!(!HiddenModels::from_file(&path).unwrap().hides_anything());
        std::fs::create_dir(&path).unwrap();
        assert_eq!(HiddenModels::from_file(&path).unwrap_err().kind, "HiddenModelsFile");
    }

    #[test]
    fn a_name_hides_inside_an_id_in_any_case() {
        let hidden = HiddenModels::named(&["model-a"]);
        assert!(hidden.hides("router/MODEL-A-large"));
        assert!(!hidden.hides("model-b"));
        assert!(!HiddenModels::none().hides("model-a"));
    }
}
