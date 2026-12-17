//! Models whose sessions recall hides unless the user asks for them by name
//!. The list is the code's: a name here hides every session
//! where a provider id or a model id contains it, in any case.

use crate::failure::SourceError;

/// The names recall hides by default. A name matches inside a provider id or a model id.
pub const HIDDEN_MODEL_NAMES: [&str; 2] = ["deepseek", "venice"];

/// The names one run hides. Hiding the list is the default: only `--include-hidden-models` shows them.
#[derive(Debug, Clone, PartialEq)]
pub struct HiddenModels {
    names: Vec<String>,
}

impl HiddenModels {
    /// Hides nothing: the run where the user passed `--include-hidden-models`.
    pub fn none() -> HiddenModels {
        HiddenModels { names: Vec::new() }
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

    /// The names joined for a message: `deepseek`, or `a, b`.
    pub fn listed(&self) -> String {
        self.names.join(", ")
    }
}

impl Default for HiddenModels {
    /// Secure by default: a caller that does not choose hides the list.
    fn default() -> HiddenModels {
        HiddenModels { names: HIDDEN_MODEL_NAMES.iter().map(|name| name.to_lowercase()).collect() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_hides_deepseek_and_venice_and_none_hides_nothing() {
        assert_eq!(HiddenModels::default().names(), ["deepseek", "venice"]);
        assert!(!HiddenModels::none().hides_anything());
    }

    #[test]
    fn a_name_hides_inside_an_id_in_any_case() {
        assert!(HiddenModels::default().hides("openrouter/DeepSeek-R1"));
        assert!(!HiddenModels::default().hides("claude-opus"));
        assert!(!HiddenModels::none().hides("deepseek-chat"));
    }
}
