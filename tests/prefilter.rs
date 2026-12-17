//! The prefilter and the query trimming, as Python's TestCommon checks them.

use recall::prefilter::{like_clause, like_prefilters, trim_edge_wildcards};
use recall::session::parse_iso;

fn literals(query: &str) -> Vec<String> {
    like_prefilters(query)
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

#[test]
fn prefilter_picks_longest_literal_run() {
    assert_eq!(literals("nginx.{0,20}401"), strings(&["nginx"]));
}

#[test]
fn prefilter_is_empty_for_pure_regex() {
    // \d is a class; taking the "d" would reject files with no letter d.
    assert_eq!(literals(r"\d+\s*"), strings(&[]));
}

#[test]
fn prefilter_drops_a_character_an_optional_quantifier_may_skip() {
    // "colou" would reject a file containing only "color", which matches.
    assert_eq!(literals("colou?r"), strings(&["colo"]));
    assert_eq!(literals("ab*c"), strings(&["a"]));
}

#[test]
fn prefilter_keeps_a_character_that_plus_still_requires() {
    assert_eq!(literals("nginx+"), strings(&["nginx"]));
}

#[test]
fn prefilter_ignores_char_classes_groups_and_counts() {
    assert_eq!(literals("(foo|bar)deploy"), strings(&["deploy"]));
    assert_eq!(literals("[abc]lantern"), strings(&["lantern"]));
    assert_eq!(literals("nginx.{0,20}401"), strings(&["nginx"]));
}

#[test]
fn every_branch_of_a_top_level_alternation_is_kept() {
    // Filtering by one branch drops the rows that only the other one matches.
    assert_eq!(literals("statusline|jq"), strings(&["statusline", "jq"]));
    assert_eq!(literals("a|b|c"), strings(&["a", "b", "c"]));
}

#[test]
fn one_blind_branch_disables_the_filter_entirely() {
    // \d+ constrains nothing, so any row could match through that branch.
    assert_eq!(literals(r"deploy|\d+"), strings(&[]));
}

#[test]
fn alternation_inside_a_group_still_yields_the_required_literal() {
    // The group is optional-ish, "deploy" is not: it must be there.
    assert_eq!(literals("(foo|bar)deploy"), strings(&["deploy"]));
}

#[test]
fn a_group_every_match_goes_through_lends_its_alternatives() {
    // No literal outside the groups, but one of the words is always there.
    assert_eq!(
        literals(r"(Hi|Hello) [A-Z][a-z]+,.{0,300}(subscription|cancel|refund)"),
        strings(&["subscription", "cancel", "refund"])
    );
    assert_eq!(literals("(?:refund|cancel)x"), strings(&["refund", "cancel"]));
}

#[test]
fn the_most_selective_requirement_wins_over_a_one_letter_run() {
    // "n" is required too, but it filters nothing.
    assert_eq!(literals(r"(Best|Thanks),?\\n(Kasa|Laka)"), strings(&["Best", "Thanks"]));
}

#[test]
fn a_group_that_may_be_skipped_lends_nothing() {
    assert_eq!(literals("(refund|cancel)?x"), strings(&["x"]));
    assert_eq!(literals("(refund|cancel)*x"), strings(&["x"]));
    assert_eq!(literals("(refund|cancel){0,2}x"), strings(&["x"]));
    assert_eq!(literals("(?=refund)x"), strings(&["x"]));
}

#[test]
fn a_nested_group_stays_masked_inside_an_optional_one() {
    // "c" sits in a group that may be skipped, so only "d" is sure.
    assert_eq!(literals("((a|b)c)?d"), strings(&["d"]));
}

#[test]
fn edge_wildcards_are_trimmed_from_every_alternative() {
    assert_eq!(trim_edge_wildcards(".*deploy.*vps.*"), "deploy.*vps");
    assert_eq!(trim_edge_wildcards(".*?a|b.*"), "a|b");
}

#[test]
fn a_query_that_is_only_a_wildcard_is_kept() {
    assert_eq!(trim_edge_wildcards(".*"), ".*");
    assert_eq!(trim_edge_wildcards("a|.*"), "a|.*");
}

#[test]
fn an_escaped_dot_is_not_a_wildcard() {
    assert_eq!(trim_edge_wildcards(r"\.*x"), r"\.*x");
    assert_eq!(trim_edge_wildcards(r"x\.*"), r"x\.*");
}

#[test]
fn an_escaped_pipe_is_not_a_branch() {
    // One branch, whose longest literal run stops at the escaped pipe.
    assert_eq!(literals(r"deploy\|x"), strings(&["deploy"]));
}

#[test]
fn a_pipe_inside_a_character_class_is_not_a_branch() {
    assert_eq!(literals("[|]lantern"), strings(&["lantern"]));
}

#[test]
fn repeated_branches_are_not_queried_twice() {
    assert_eq!(literals("erro|erro"), strings(&["erro"]));
}

#[test]
fn like_clause_ors_the_branches_and_escapes_them() {
    let (sql, params) = like_clause("m.text", "statusline|jq");
    assert_eq!(sql.matches("LIKE").count(), 2);
    assert!(sql.contains(" OR "));
    assert_eq!(params, strings(&["%statusline%", "%jq%"]));
}

#[test]
fn like_clause_gives_up_past_a_few_patterns() {
    assert_eq!(like_clause("m.text", "one|two|six|ten").1.len(), 4);
    assert_eq!(like_clause("m.text", "one|two|six|ten|nil"), (String::new(), Vec::new()));
}

#[test]
fn like_clause_is_empty_when_nothing_can_be_pushed_down() {
    assert_eq!(like_clause("m.text", r"\d+"), (String::new(), Vec::new()));
}

#[test]
fn like_clause_escapes_wildcards_in_the_literal() {
    let (_sql, params) = like_clause("m.text", "100%");
    assert_eq!(params, strings(&[r"%100\%%"]));
}

#[test]
fn like_clause_spells_each_accented_letter_in_both_cases() {
    // SQLite's LIKE folds only ASCII, so "NÃO" must not reject a row with "não".
    let (sql, params) = like_clause("m.text", "NÃO");
    assert_eq!(params, strings(&["%NãO%", "%NÃO%"]));
    assert_eq!(sql.matches("LIKE").count(), 2);
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    for text in ["não", "NÃO", "Não", "nÃo"] {
        let matched = params.iter().any(|pattern| {
            connection.query_row("SELECT ? LIKE ? ESCAPE '\\'", (text, pattern), |row| row.get::<_, bool>(0)).unwrap()
        });
        assert!(matched, "{text}");
    }
}

#[test]
fn every_mix_of_cases_among_accented_letters_is_spelled() {
    let (_sql, mut params) = like_clause("m.text", "ação");
    params.sort();
    let mut expected = strings(&["%ação%", "%aÇão%", "%açÃo%", "%aÇÃo%"]);
    expected.sort();
    assert_eq!(params, expected);
}

#[test]
fn a_literal_with_many_accented_letters_uses_wildcards_for_them() {
    let (_sql, params) = like_clause("m.text", "éèêë");
    assert_eq!(params, strings(&["%____%"]));
}

#[test]
fn like_clause_keeps_letters_without_case_as_they_are() {
    let (_sql, params) = like_clause("m.text", "deploy 🚀");
    assert_eq!(params, strings(&["%deploy 🚀%"]));
}

#[test]
fn parse_iso_normalises_aware_and_naive_to_comparable() {
    let aware = parse_iso("2026-07-09T07:27:54.039Z").expect("an aware time parses");
    let naive = parse_iso("2026-07-09T07:27:54").expect("a naive time parses");
    // Both are naive local times now, so they compare.
    assert!(aware.min(naive) > chrono::NaiveDateTime::MIN);
}
