//! The query as a regex with the meaning Python's `re` gives it, case-insensitive.
//!
//! The `regex` crate runs it: its `\b`, `\w`, `\d` and `\s` are Unicode, as in
//! Python. A pattern that needs what `regex` does not have (lookaround,
//! backreferences) goes to `fancy-regex`. Known difference: Python folds the
//! Turkish dotted and dotless i to `i`, and these crates do not.

use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;

pub struct Pattern {
    /// The query as typed, after `trim_edge_wildcards`, in Python's syntax:
    /// what the prefilter reads.
    source: String,
    matcher: Matcher,
    /// The pattern without its assertions, when it has some: see `without_assertions`.
    relaxed: Option<regex::Regex>,
}

enum Matcher {
    Plain(regex::Regex),
    Fancy(fancy_regex::Regex),
}

/// Big enough for the Unicode classes of a long pattern; the defaults refuse some.
const SIZE_LIMIT: usize = 1 << 28;

impl Pattern {
    pub fn new(source: &str) -> Result<Pattern, String> {
        let translated = rust_syntax(source);
        let plain = regex::RegexBuilder::new(&translated)
            .case_insensitive(true)
            .size_limit(SIZE_LIMIT)
            .dfa_size_limit(SIZE_LIMIT)
            .build();
        let matcher = match plain {
            Ok(regex) => Matcher::Plain(regex),
            Err(plain_error) => {
                let fancy = fancy_regex::RegexBuilder::new(&translated)
                    .case_insensitive(true)
                    // Python has no limit; the deadline of the source is the limit.
                    .backtrack_limit(usize::MAX)
                    .delegate_size_limit(SIZE_LIMIT)
                    .delegate_dfa_size_limit(SIZE_LIMIT)
                    .build();
                match fancy {
                    Ok(regex) => Matcher::Fancy(regex),
                    Err(_) => return Err(error_summary(&plain_error.to_string())),
                }
            }
        };
        let relaxed = without_assertions(&translated).and_then(|relaxed| {
            regex::RegexBuilder::new(&relaxed).case_insensitive(true).size_limit(SIZE_LIMIT).dfa_size_limit(SIZE_LIMIT).build().ok()
        });
        Ok(Pattern { source: source.to_string(), matcher, relaxed })
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    /// The byte range of the leftmost match, as Python's `pattern.search` finds it.
    pub fn find(&self, text: &str) -> Option<Range<usize>> {
        // A text the relaxed pattern does not match cannot match the real one,
        // and the relaxed one runs on the fast engine.
        // The real match starts where a relaxed one starts, so never before
        // the first relaxed one: the slow engine skips the text up to there.
        let from = match &self.relaxed {
            Some(relaxed) => relaxed.find(text)?.start(),
            None => 0,
        };
        self.find_exactly_from(text, from)
    }

    /// The leftmost match starting at `from` or later; what comes before `from`
    /// is still there for a `\b` or a lookbehind to look at.
    fn find_exactly_from(&self, text: &str, from: usize) -> Option<Range<usize>> {
        match &self.matcher {
            Matcher::Plain(regex) => regex.find_at(text, from).map(|found| found.range()),
            Matcher::Fancy(regex) => regex.find_from_pos(text, from).ok().flatten().map(|found| found.range()),
        }
    }

    #[cfg(test)]
    fn find_exactly(&self, text: &str) -> Option<Range<usize>> {
        self.find_exactly_from(text, 0)
    }

    pub fn uses_backtracking(&self) -> bool {
        matches!(self.matcher, Matcher::Fancy(_))
    }
}

/// A flag group that turns on verbose mode, where `#` starts a comment that may hold anything.
static VERBOSE_FLAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\(\?[aiLmsu]*x[aiLmsux\-]*[:)]").unwrap());

/// The pattern with each `\b`, `\B` and lookaround replaced by an empty group,
/// or None when it has none of them (or is in verbose mode, which this does not read).
///
/// An assertion only refuses matches, so every text the pattern matches, this
/// one matches too. It is a cheap first question for each text: a Unicode `\b`
/// in a long alternation takes `regex` off its fast engine (a real query of 13
/// alternatives took 15 s over Claude's cache, and 2.5 s without its one `\b`),
/// and a lookaround runs in the backtracking engine. The empty group, and not
/// nothing, so that a quantifier after the assertion does not fall on what
/// comes before it.
fn without_assertions(rust: &str) -> Option<String> {
    if VERBOSE_FLAG.is_match(rust) {
        return None;
    }
    let characters: Vec<char> = rust.chars().collect();
    let mut relaxed = String::with_capacity(rust.len());
    let mut removed = false;
    let mut in_class = false;
    let mut i = 0;
    while i < characters.len() {
        let character = characters[i];
        if character == '\\' && i + 1 < characters.len() {
            let next = characters[i + 1];
            if !in_class && (next == 'b' || next == 'B') {
                relaxed.push_str("(?:)");
                removed = true;
            } else {
                relaxed.push(character);
                relaxed.push(next);
            }
            i += 2;
            continue;
        }
        if in_class {
            in_class = character != ']';
        } else if character == '[' {
            in_class = true;
        } else if character == '(' && starts_a_lookaround(&characters[i..]) {
            i = end_of_group(&characters, i)?;
            relaxed.push_str("(?:)");
            removed = true;
            continue;
        }
        relaxed.push(character);
        i += 1;
    }
    removed.then_some(relaxed)
}

fn starts_a_lookaround(characters: &[char]) -> bool {
    let opening: String = characters.iter().take(4).collect();
    ["(?=", "(?!", "(?<=", "(?<!"].iter().any(|lookaround| opening.starts_with(lookaround))
}

/// The index after the `)` that closes the group opening at `start`; None when it never closes.
fn end_of_group(characters: &[char], start: usize) -> Option<usize> {
    let (mut depth, mut in_class, mut i) = (0usize, false, start);
    while i < characters.len() {
        match characters[i] {
            '\\' => i += 1,
            ']' if in_class => in_class = false,
            _ if in_class => {}
            '[' => in_class = true,
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// The last line of the crate's message, which says what is wrong.
fn error_summary(message: &str) -> String {
    message.lines().last().unwrap_or(message).trim().to_string()
}

/// A flag group that turns on multi-line mode, where `$` already means what Rust's does.
static MULTI_LINE_FLAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\(\?[aiLsux]*m[aiLmsux\-]*[:)]").unwrap());

/// Python's syntax in Rust's, where the two differ in meaning:
/// - `$` outside multi-line mode matches at the end and also before a final
///   newline in Python, only at the end in Rust. `\n?\z` matches at the same
///   places and starts every match at the same place, and keeps the pattern in
///   the linear engine; it differs only for a pattern that needs that newline
///   again after the `$`, such as `foo$\n`;
/// - `\Z` is Python's end of text, Rust's `\z`;
/// - inside a class, `[`, `&&` and `~~` are members in Python and operators in Rust.
fn rust_syntax(python: &str) -> String {
    let multi_line = MULTI_LINE_FLAG.is_match(python);
    let characters: Vec<char> = python.chars().collect();
    let mut rust = String::with_capacity(python.len() + 16);
    let mut i = 0;
    let mut in_class = false;
    while i < characters.len() {
        let character = characters[i];
        if character == '\\' && i + 1 < characters.len() {
            let next = characters[i + 1];
            if next == 'Z' && !in_class {
                rust.push_str("\\z");
            } else {
                rust.push(character);
                rust.push(next);
            }
            i += 2;
            continue;
        }
        if in_class {
            match character {
                ']' => {
                    in_class = false;
                    rust.push(character);
                }
                // Python has no nested classes nor set operators: these are members.
                '[' | '&' | '~' => {
                    rust.push('\\');
                    rust.push(character);
                }
                _ => rust.push(character),
            }
            i += 1;
            continue;
        }
        match character {
            '[' => {
                in_class = true;
                rust.push(character);
                // A `]` or `^]` right after the bracket is a member, not the end.
                if characters.get(i + 1) == Some(&'^') {
                    rust.push('^');
                    i += 1;
                }
                if characters.get(i + 1) == Some(&']') {
                    rust.push_str("\\]");
                    i += 1;
                }
            }
            '$' if !multi_line => rust.push_str(r"(?:\n?\z)"),
            _ => rust.push(character),
        }
        i += 1;
    }
    rust
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found<'t>(pattern: &str, text: &'t str) -> Option<&'t str> {
        Pattern::new(pattern).unwrap().find(text).map(|range| &text[range])
    }

    #[test]
    fn matching_ignores_case_beyond_ascii() {
        assert_eq!(found("não", "isso NÃO vale"), Some("NÃO"));
        assert_eq!(found(r"\w+ção", "a AÇÃO"), Some("AÇÃO"));
    }

    #[test]
    fn dollar_also_matches_before_a_final_newline() {
        // The match takes the newline too; it starts where Python's starts.
        assert_eq!(found("foo$", "a foo\n"), Some("foo\n"));
        assert!(!Pattern::new("foo$").unwrap().uses_backtracking());
        assert_eq!(found("foo$", "a foo\nbar"), None);
        assert_eq!(found("(?m)foo$", "a foo\nbar"), Some("foo"));
        assert_eq!(found("[$]x", "a $x"), Some("$x"));
        assert_eq!(found("[[]x", "a [x"), Some("[x"));
    }

    #[test]
    fn lookaround_goes_to_the_backtracking_engine() {
        let pattern = Pattern::new("(?<=foo)bar").unwrap();
        assert!(pattern.uses_backtracking());
        assert_eq!(pattern.find("FOOBAR").map(|r| r.start), Some(3));
    }

    #[test]
    fn assertions_are_asked_only_of_texts_that_could_match() {
        assert_eq!(without_assertions(r"curtas?\b|prolix").as_deref(), Some("curtas?(?:)|prolix"));
        assert_eq!(without_assertions(r"(?<=foo)bar(?!x(y)[)])").as_deref(), Some("(?:)bar(?:)"));
        assert_eq!(without_assertions(r"a(?=x){2}").as_deref(), Some("a(?:){2}"));
        // Nothing to relax: a class's `\b` is a backspace, `\\b` is a backslash and a b.
        assert_eq!(without_assertions(r"plain|[\b]x|\\b"), None);
        assert_eq!(without_assertions(r"(?x) a \b # (?= never closed"), None);
        assert_eq!(without_assertions(r"a(?=never closed"), None);
    }

    #[test]
    fn the_relaxed_question_never_changes_an_answer() {
        let patterns = [
            r"alt[oa]s?\b|lent|n[aã]o abre|em \d+ passos", r"\bui\b", r"\Bção\b", r"(?<=foo)bar", r"foo(?!bar)",
            r"(a)\1\b", r"x\b{2}y", r"^\bfim$", r"[\b]|\bé\b",
        ];
        let texts = [
            "", "muito altas, não abre", "ALTAÇÃO", "a ui b", "aquí ui", "ação e reação", "foobar", "foo bar", "foobaz",
            "aa aab", "xy", "fim\n", "o fim", "é", "café é bom", "em 3 passos", "lento",
        ];
        for pattern in patterns {
            let Ok(compiled) = Pattern::new(pattern) else { continue };
            for text in texts {
                assert_eq!(compiled.find(text), compiled.find_exactly(text), "{pattern:?} on {text:?}");
            }
        }
    }

    #[test]
    fn a_broken_pattern_is_an_error() {
        assert!(Pattern::new("(unclosed").is_err());
    }
}
