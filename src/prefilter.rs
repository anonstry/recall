//! The literal text a query must contain, pushed into SQLite before the regex runs.
//!
//! A query never regex-scans the whole cache. The literals each alternative
//! *must* contain go to SQLite as a LIKE, or as a MATCH on the trigram index,
//! and the regex then decides each row that passes. The rule is that the
//! filter may only reject a row no match could come from.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;
use regex_syntax::hir::{ClassUnicode, ClassUnicodeRange};

use crate::text::{character_count, strip};

/// Stands in for "something we cannot assume is literal".
const BLANK: char = '\0';

static NOT_LITERAL: LazyLock<[Regex; 3]> = LazyLock::new(|| {
    [
        Regex::new(r"\\.").unwrap(),        // \d, \s, \b: the letter is a class, not a character
        Regex::new(r"\[[^\]]*\]").unwrap(), // [abc] matches one of them, none guaranteed
        Regex::new(r"\{[^}]*\}").unwrap(),  // {0,20}: the count, not text
    ]
});

/// a? and a* may match zero a's; a{0,2} likewise.
const OPTIONAL_SUFFIX: &str = "?*{";
static RUN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\x00.^$*+?{}()|\[\]]+").unwrap());
/// {0,3}, {,3}, {0}: zero times is allowed.
static SKIPPABLE_COUNT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:\{(0*)(,\d*)?\}|\{,)").unwrap());
const LOOKAROUND: [&str; 4] = ["?=", "?!", "?<=", "?<!"];
/// (?:…), (?P<name>…), (?i:…)
static GROUP_PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\?(?::|P?<\w+>|[aiLmsux\-]+:)").unwrap());

/// Index of the `]` that closes the character class opened at `start`.
fn class_end(text: &[char], start: usize) -> usize {
    let mut end = start + 1;
    if end < text.len() && text[end] == '^' {
        end += 1;
    }
    if end < text.len() && text[end] == ']' {
        end += 1;
    }
    while end < text.len() && text[end] != ']' {
        end += if text[end] == '\\' { 2 } else { 1 };
    }
    end
}

/// (open, close) of each outermost group, skipping escaped and classed parentheses.
fn top_level_groups(text: &[char]) -> Vec<(usize, usize)> {
    let (mut spans, mut depth, mut opened, mut i) = (Vec::new(), 0usize, 0usize, 0usize);
    while i < text.len() {
        match text[i] {
            '\\' => {
                i += 2;
                continue;
            }
            '[' => {
                i = class_end(text, i) + 1;
                continue;
            }
            '(' => {
                if depth == 0 {
                    opened = i;
                }
                depth += 1;
            }
            ')' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    spans.push((opened, i));
                }
            }
            _ => {}
        }
        i += 1;
    }
    spans
}

/// Longest substring this branch *must* contain, to skip work before regex.
///
/// Only literal runs count. A run ending right before `?`, `*` or `{` loses its
/// last character, which the quantifier may make optional: `colou?r` yields
/// "colo", never "colou"; the latter would reject a file containing "color".
/// Groups are blanked whole, nested ones included; `branch_literals` reads them.
///
/// Returns "" when nothing is guaranteed, meaning the caller must scan it all.
fn longest_literal(branch: &str) -> String {
    let characters: Vec<char> = branch.chars().collect();
    let mut masked = characters.clone();
    for (opened, closed) in top_level_groups(&characters).into_iter().rev() {
        masked.splice(opened..=closed, [BLANK]);
    }
    let mut masked: String = masked.into_iter().collect();
    for meta in NOT_LITERAL.iter() {
        masked = meta.replace_all(&masked, "\0").into_owned();
    }

    let mut best = String::new();
    for run in RUN.find_iter(&masked) {
        let mut text = run.as_str().to_string();
        let following = masked[run.end()..].chars().next();
        if following.is_some_and(|character| OPTIONAL_SUFFIX.contains(character)) {
            text.pop();
        }
        if character_count(&text) > character_count(&best) {
            best = text;
        }
    }
    strip(&best).to_string()
}

/// The inside of each outermost group that every match of the branch goes through.
///
/// A group followed by `?`, `*` or a count that allows zero can be skipped, and
/// a lookaround consumes nothing, so neither guarantees any text.
fn required_groups(branch: &str) -> Vec<String> {
    let characters: Vec<char> = branch.chars().collect();
    let mut groups = Vec::new();
    for (opened, closed) in top_level_groups(&characters) {
        let inside: String = characters[opened + 1..closed].iter().collect();
        let after: String = characters[closed + 1..].iter().collect();
        if after.starts_with(['?', '*']) || SKIPPABLE_COUNT.is_match(&after) {
            continue;
        }
        if LOOKAROUND.iter().any(|lookaround| inside.starts_with(lookaround)) {
            continue;
        }
        if inside.starts_with('?') {
            match GROUP_PREFIX.find(&inside) {
                Some(prefix) => groups.push(inside[prefix.end()..].to_string()),
                None => continue, // an inline flag such as (?i), a comment, a conditional
            }
        } else {
            groups.push(inside);
        }
    }
    groups
}

/// The most selective set of literals that one branch needs one of.
///
/// A branch needs its longest literal run, and also one alternative of each
/// group it cannot skip: `(Hi|Hello) .*(refund|cancel)` needs "refund" or
/// "cancel". The pick is the set whose shortest literal is longest, because a
/// one-letter literal such as "n" lets almost every row through.
fn branch_literals(branch: &str) -> Vec<String> {
    let mut candidates: Vec<Vec<String>> = Vec::new();
    let run = longest_literal(branch);
    if !run.is_empty() {
        candidates.push(vec![run]);
    }
    for inside in required_groups(branch) {
        let needed = required_literals(&inside);
        if !needed.is_empty() {
            candidates.push(needed);
        }
    }
    let selectivity = |literals: &Vec<String>| {
        let shortest = literals.iter().map(|literal| character_count(literal)).min().unwrap_or(0);
        (shortest, -(literals.len() as i64))
    };
    // The first of the best, as Python's max() picks.
    let mut best: Option<Vec<String>> = None;
    for candidate in candidates {
        if best.as_ref().is_none_or(|kept| selectivity(&candidate) > selectivity(kept)) {
            best = Some(candidate);
        }
    }
    best.unwrap_or_default()
}

/// Split on the `|` that separate alternatives, ignoring the ones that don't.
///
/// A `|` only branches at the top level: escaped (`\|`), inside a group, or
/// inside a character class it is just a character.
fn branches(query: &str) -> Vec<String> {
    let characters: Vec<char> = query.chars().collect();
    let (mut branches, mut current, mut depth, mut i) = (Vec::new(), String::new(), 0i64, 0usize);
    while i < characters.len() {
        let character = characters[i];
        if character == '\\' && i + 1 < characters.len() {
            current.push(character);
            current.push(characters[i + 1]);
            i += 2;
            continue;
        }
        if character == '[' {
            // A class runs to its unescaped closing bracket.
            let end = class_end(&characters, i);
            current.extend(&characters[i..(end + 1).min(characters.len())]);
            i = end + 1;
            continue;
        }
        match character {
            '(' => depth += 1,
            ')' => depth -= 1,
            '|' if depth == 0 => {
                branches.push(std::mem::take(&mut current));
                i += 1;
                continue;
            }
            _ => {}
        }
        current.push(character);
        i += 1;
    }
    branches.push(current);
    branches
}

/// Literals of which every match contains at least one, or [] when none is sure.
///
/// `a|b` guarantees neither `a` nor `b` alone, so filtering by one of them drops
/// the rows only the other one matches. It guarantees that *some* branch is
/// present, which a chain of ORs expresses exactly.
///
/// A single blind branch poisons the whole: if `\d+` can match anything, no
/// filter may reject a row on behalf of the other branches. Hence [].
fn required_literals(regex: &str) -> Vec<String> {
    let mut literals: Vec<String> = Vec::new();
    for branch in branches(regex) {
        let needed = branch_literals(&branch);
        if needed.is_empty() {
            return Vec::new();
        }
        let fresh: Vec<String> = needed.into_iter().filter(|literal| !literals.contains(literal)).collect();
        literals.extend(fresh);
    }
    literals
}

/// The query without the `.*` that open or close any of its alternatives.
///
/// `.*` at either end changes nothing about whether a row matches, but at the
/// start it makes the regex re-read each long line from every position.
/// A branch that is nothing but `.*` matches everything; the query is then kept
/// as it is, since trimming would turn it into an empty branch.
pub fn trim_edge_wildcards(query: &str) -> String {
    let trimmed: Vec<String> = branches(query).iter().map(|branch| trim_branch(branch)).collect();
    if trimmed.iter().all(|branch| !branch.is_empty()) { trimmed.join("|") } else { query.to_string() }
}

/// Python's `re.sub(r"^(?:\.\*\??)+|(?<!\\)(?:\.\*\??)+$", "", branch)`, by hand,
/// since the lookbehind is not in the `regex` crate.
fn trim_branch(branch: &str) -> String {
    let characters: Vec<char> = branch.chars().collect();
    let mut kept = String::new();
    let mut position = 0;
    if let Some(end) = wildcard_run_from_start(&characters) {
        position = end;
    }
    while position < characters.len() {
        let after_backslash = position > 0 && characters[position - 1] == '\\';
        if !after_backslash && let Some(end) = wildcard_run_to_end(&characters, position) {
            // What follows `end` is at most the newline before which `$` matches.
            kept.extend(&characters[end..]);
            return kept;
        }
        kept.push(characters[position]);
        position += 1;
    }
    kept
}

/// `^(?:\.\*\??)+`: the end of the wildcards that open the branch, if any.
fn wildcard_run_from_start(characters: &[char]) -> Option<usize> {
    let mut position = 0;
    while characters.get(position) == Some(&'.') && characters.get(position + 1) == Some(&'*') {
        position += 2;
        if characters.get(position) == Some(&'?') {
            position += 1;
        }
    }
    (position > 0).then_some(position)
}

/// `(?:\.\*\??)+$` from `start`: where the run of wildcards ends, if it reaches
/// the end of the branch (or the newline before it, as Python's `$` allows).
/// Tried greedily with backtracking, as the regex engine does.
fn wildcard_run_to_end(characters: &[char], start: usize) -> Option<usize> {
    let at_end = |position: usize| {
        position == characters.len() || (position + 1 == characters.len() && characters[position] == '\n')
    };
    if !(characters.get(start) == Some(&'.') && characters.get(start + 1) == Some(&'*')) {
        return None;
    }
    let after_star = start + 2;
    let mut options = Vec::new();
    if characters.get(after_star) == Some(&'?') {
        options.push(after_star + 1);
    }
    options.push(after_star);
    for option in options {
        if let Some(end) = wildcard_run_to_end(characters, option) {
            return Some(end);
        }
        if at_end(option) {
            return Some(option);
        }
    }
    None
}

/// The literals for the SQL LIKE filter, or [] when the filter cannot help.
pub fn like_prefilters(query: &str) -> Vec<String> {
    required_literals(query)
}

/// Beyond this many LIKE patterns, the filter costs more than it saves.
const MOST_LIKES_WORTH_ASKING: usize = 4;

/// SQL `AND (col LIKE ? OR col LIKE ? ...)` and its params, or ("", []).
pub fn like_clause(column: &str, query: &str) -> (String, Vec<String>) {
    let mut patterns: Vec<String> = Vec::new();
    for literal in like_prefilters(query) {
        for pattern in like_patterns(&literal) {
            if !patterns.contains(&pattern) {
                patterns.push(pattern);
            }
        }
    }
    // SQLite reads the text once for each LIKE; past a few of them, reading
    // every row and letting the regex decide is faster. Measured on Codex's
    // 61 MB: 12 LIKEs took 0.84 s, reading every row 0.07 s.
    if patterns.is_empty() || patterns.len() > MOST_LIKES_WORTH_ASKING {
        return (String::new(), Vec::new());
    }
    let ors = vec![format!("{column} LIKE ? ESCAPE '\\'"); patterns.len()].join(" OR ");
    (format!(" AND ({ors})"), patterns.iter().map(|pattern| format!("%{pattern}%")).collect())
}

/// A trigram index holds pieces of three characters; it finds nothing shorter.
pub const TRIGRAM: usize = 3;

/// FTS5 trigram MATCH that lets through every row holding one of the literals.
///
/// None when the index cannot answer for all of them: a literal under three
/// characters, or a letter whose cases the index does not fold together as the
/// regex does. The caller then filters with LIKE, as before the index.
pub fn match_expression(literals: &[String]) -> Option<String> {
    if literals.is_empty() || literals.iter().any(|literal| character_count(literal) < TRIGRAM) {
        return None;
    }
    if !trigram_folds_like_the_regex(literals) {
        return None;
    }
    let quoted: Vec<String> = literals.iter().map(|literal| format!("\"{}\"", literal.replace('"', "\"\""))).collect();
    Some(quoted.join(" OR "))
}

/// The single characters the case-insensitive regex takes for this letter:
/// the case folding of the `regex` crate itself, so the answer is the regex's.
fn case_spellings(letter: char) -> Vec<char> {
    let mut class = ClassUnicode::new([ClassUnicodeRange::new(letter, letter)]);
    class.case_fold_simple();
    class.iter().flat_map(|range| range.start()..=range.end()).collect()
}

/// Whether the trigram index folds every letter outside ASCII as the regex does.
///
/// Its case table is older than the regex's: on SQLite 3.53 it keeps hundreds
/// of pairs apart that the regex joins, such as the Georgian capitals, and
/// asking the index for one of those letters would drop rows. SQLite is asked
/// itself, in a throwaway table, so the answer fits the linked version.
fn trigram_folds_like_the_regex(literals: &[String]) -> bool {
    let letters: BTreeSet<char> =
        literals.iter().flat_map(|literal| literal.chars()).filter(|character| !character.is_ascii()).collect();
    if letters.is_empty() {
        return true;
    }
    let probe = || -> rusqlite::Result<bool> {
        let probe = rusqlite::Connection::open_in_memory()?;
        probe.execute_batch("CREATE VIRTUAL TABLE probe USING fts5(text, letter UNINDEXED, tokenize='trigram')")?;
        for letter in &letters {
            let spellings = case_spellings(*letter);
            let letter = letter.to_string();
            for spelling in &spellings {
                probe.execute("INSERT INTO probe VALUES (?, ?)", (format!("-{spelling}-"), &letter))?;
            }
            let found: i64 = probe.query_row(
                "SELECT count(*) FROM probe WHERE probe MATCH ? AND letter = ?",
                (format!("\"-{letter}-\""), &letter),
                |row| row.get(0),
            )?;
            if found != spellings.len() as i64 {
                return Ok(false);
            }
        }
        Ok(true)
    };
    probe().unwrap_or(false)
}

/// Past this many accented letters in one literal, each spelling is not worth a
/// LIKE of its own, and the letters become wildcards instead.
const MAX_SPELLED_LETTERS: usize = 3;

/// LIKE patterns that, between them, match the literal in any case, as the regex does.
///
/// SQLite's LIKE ignores case only for ASCII: `%NÃO%` misses "não". So each
/// letter outside ASCII that has a case is spelled both ways, one pattern per
/// combination: "ação" gives four. A literal with more such letters than
/// `MAX_SPELLED_LETTERS` uses `_`, one character of any kind, for them
/// instead; it lets more rows through, and the regex that runs on each row
/// afterwards checks them.
pub fn like_patterns(literal: &str) -> Vec<String> {
    let characters: Vec<char> = literal.chars().collect();
    let escaped: Vec<String> = characters
        .iter()
        .map(|character| if "\\%_".contains(*character) { format!("\\{character}") } else { character.to_string() })
        .collect();
    let has_case = |character: &char| {
        !character.is_ascii() && character.to_lowercase().collect::<String>() != character.to_uppercase().collect::<String>()
    };
    let cased: Vec<usize> = (0..characters.len()).filter(|&i| has_case(&characters[i])).collect();
    if cased.len() > MAX_SPELLED_LETTERS {
        return vec![
            escaped.iter().enumerate().map(|(i, part)| if cased.contains(&i) { "_" } else { part.as_str() }).collect(),
        ];
    }

    let mut patterns = vec![String::new()];
    for (i, part) in escaped.iter().enumerate() {
        let mut spellings: Vec<String> = vec![part.clone()];
        if cased.contains(&i) {
            let (lower, upper) = (part.to_lowercase(), part.to_uppercase());
            spellings = vec![lower.clone()];
            if upper != lower {
                spellings.push(upper);
            }
        }
        patterns = patterns
            .iter()
            .flat_map(|pattern| spellings.iter().map(move |spelling| format!("{pattern}{spelling}")))
            .collect();
    }
    patterns
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spellings_follow_the_regex() {
        let mut spellings = case_spellings('ã');
        spellings.sort();
        assert_eq!(spellings, vec!['Ã', 'ã']);
        assert!(case_spellings('ſ').contains(&'s'));
    }

    #[test]
    fn a_trailing_wildcard_after_a_newline_is_trimmed_before_it() {
        assert_eq!(trim_edge_wildcards("a.*\n"), "a\n");
        assert_eq!(trim_edge_wildcards("a.*?.*"), "a");
    }
}
