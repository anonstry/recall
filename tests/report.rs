//! The fan-out over sources and what it prints, as Python's TestFanOut and TestRender check them.

use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{NaiveDate, NaiveDateTime};
use recall::failure::SourceError;
use recall::fan_out::{Failure, run};
use recall::pattern::Pattern;
use recall::report::{View, render};
use recall::session::{Match, Session};
use recall::sources::Source;

struct FakeSource {
    name: &'static str,
    sessions: Vec<Session>,
    error: Option<SourceError>,
    takes: Duration,
}

impl Source for FakeSource {
    fn name(&self) -> &'static str {
        self.name
    }

    fn search(&self, _pattern: &Pattern, _project: Option<&str>) -> Result<Vec<Session>, SourceError> {
        std::thread::sleep(self.takes);
        match &self.error {
            Some(error) => Err(error.clone()),
            None => Ok(self.sessions.clone()),
        }
    }

    fn count(&self) -> Result<usize, SourceError> {
        Ok(0)
    }
}

fn source(name: &'static str, sessions: Vec<Session>) -> Arc<dyn Source> {
    Arc::new(FakeSource { name, sessions, error: None, takes: Duration::ZERO })
}

fn session(source: &str, id: &str, when: Option<NaiveDateTime>) -> Session {
    Session { source: source.into(), id: id.into(), when, ..Session::default() }
}

fn day(year: i32, month: u32, day: u32) -> Option<NaiveDateTime> {
    NaiveDate::from_ymd_opt(year, month, day).map(|date| date.and_hms_opt(0, 0, 0).unwrap())
}

fn any_pattern() -> Arc<Pattern> {
    Arc::new(Pattern::new("x").unwrap())
}

fn printed(sessions: Vec<Session>, failures: &[(String, Failure)], limit: i64) -> (String, String) {
    printed_as(sessions, failures, limit, View::default())
}

fn printed_as(sessions: Vec<Session>, failures: &[(String, Failure)], limit: i64, view: View) -> (String, String) {
    let (mut out, mut errors) = (Vec::new(), Vec::new());
    render(&mut out, &mut errors, sessions, failures, limit, view).unwrap();
    (String::from_utf8(out).unwrap(), String::from_utf8(errors).unwrap())
}

fn with_a_match(mut session: Session) -> Session {
    session.matches.push(Match { role: "user".into(), snippet: "x".into(), when: None });
    session
}

#[test]
fn oldest_lists_the_oldest_first_and_undated_last() {
    let sessions = vec![
        with_a_match(session("claude", "new", day(2026, 11, 1))),
        with_a_match(session("cursor", "undated", None)),
        with_a_match(session("codex", "old", day(2026, 7, 1))),
    ];
    let (out, _) = printed_as(sessions, &[], 20, View { oldest_first: true, ..View::default() });
    let order: Vec<usize> = ["2026-07-01", "2026-11-01", "unknown date"].iter().map(|when| out.find(when).unwrap()).collect();
    assert!(order[0] < order[1] && order[1] < order[2], "{out}");
}

#[test]
fn count_prints_the_tally_and_the_months_only() {
    let sessions = vec![
        with_a_match(session("claude", "a", day(2026, 11, 2))),
        with_a_match(session("cursor", "b", day(2026, 11, 1))),
        with_a_match(session("claude", "c", day(2026, 11, 3))),
        with_a_match(session("claude", "d", day(2026, 7, 1))),
    ];
    let (out, _) = printed_as(sessions, &[], 20, View { count_only: true, ..View::default() });
    assert_eq!(out, "\n4 matches in 4 sessions · claude 3 · cursor 1\n\nSessions per month:\n  2026-11      claude 2 · cursor 1\n  2026-07      claude 1\n");
}

#[test]
fn one_broken_source_does_not_sink_the_others() {
    let good = source("good", vec![session("good", "1", None)]);
    let broken: Arc<dyn Source> = Arc::new(FakeSource {
        name: "broken",
        sessions: vec![],
        error: Some(SourceError::new("OperationalError", "db is locked")),
        takes: Duration::ZERO,
    });

    let (sessions, failures) = run(&[good, broken], any_pattern(), None, None, 60.0);

    assert_eq!(sessions.iter().map(|s| s.source.as_str()).collect::<Vec<_>>(), ["good"]);
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].0, "broken");
}

#[test]
fn a_source_past_the_deadline_is_reported_and_the_others_still_answer() {
    let good = source("good", vec![session("good", "1", None)]);
    let slow: Arc<dyn Source> =
        Arc::new(FakeSource { name: "slow", sessions: vec![], error: None, takes: Duration::from_secs(30) });

    let started = Instant::now();
    let (sessions, failures) = run(&[good, slow], any_pattern(), None, None, 0.5);

    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(sessions.iter().map(|s| s.source.as_str()).collect::<Vec<_>>(), ["good"]);
    assert_eq!(failures, vec![("slow".to_string(), Failure::TimedOut(0.5))]);
    let (_out, errors) = printed(vec![], &failures, 20);
    assert_eq!(
        errors,
        "slow: stopped, no answer after 0.5s. If its cache was being built (the first search after \
         an update or a --rebuild), search again: it goes on from where it stopped. Otherwise the query is \
         slow, which only a lookaround or a backreference can be: narrow it with --from or --project.\n"
    );
}

#[test]
fn sessions_merge_into_one_timeline_newest_first() {
    let old = source("a", vec![session("a", "old", day(2026, 1, 1))]);
    let new = source("b", vec![session("b", "new", day(2026, 6, 1))]);

    let (sessions, _) = run(&[old, new], any_pattern(), None, None, 60.0);
    let (out, _) = printed(sessions, &[], 20);

    assert!(out.find(" · new · ").unwrap() < out.find(" · old · ").unwrap());
}

#[test]
fn undated_session_sorts_last_instead_of_crashing() {
    let undated = session("cursor", "u", None);
    let dated = session("claude", "d", day(2026, 1, 1));

    let (out, _) = printed(vec![undated, dated], &[], 20);

    assert!(out.find(" · d · ").unwrap() < out.find(" · u · ").unwrap());
    assert!(out.contains("unknown date · cursor · - · u · 0 matches\n"));
}

#[test]
fn a_hit_shows_when_it_was_said_beside_the_snippet() {
    let said = Match {
        role: "user".into(),
        snippet: "nao era duas drawer".into(),
        when: NaiveDate::from_ymd_opt(2026, 11, 12).unwrap().and_hms_opt(3, 12, 41),
    };
    let mut found = session("claude", "s1", NaiveDate::from_ymd_opt(2026, 11, 13).unwrap().and_hms_opt(11, 1, 0));
    found.matches = vec![said];

    let (out, _) = printed(vec![found], &[], 20);

    assert!(out.contains("user · 2026-11-12 03:12 · nao era duas drawer"));
}

#[test]
fn each_hit_names_who_wrote_it_in_a_word_and_nothing_is_an_emoji() {
    // Agents read this output, and an emoji means whatever the reader guesses.
    let roles = ["user", "assistant", "tool", "summary", "system"];
    let sessions: Vec<Session> = roles
        .iter()
        .enumerate()
        .map(|(n, role)| {
            let mut one = session("claude", role, day(2026, 11, 1 + n as u32));
            one.matches = vec![Match { role: role.to_string(), snippet: format!("a {role} turn"), when: None }];
            one
        })
        .collect();
    let failures =
        vec![("cursor".to_string(), Failure::Broke(SourceError::new("RuntimeError", "database is locked")))];

    let (out, errors) = printed(sessions, &failures, roles.len() as i64);

    for role in roles {
        assert!(out.contains(&format!("  {role} · a {role} turn")), "{role}");
    }
    let emoji = regex::Regex::new("[\u{1F300}-\u{1FAFF}\u{2600}-\u{27BF}]").unwrap();
    assert!(!emoji.is_match(&out) && !emoji.is_match(&errors));
    assert_eq!(errors, "cursor: unavailable (RuntimeError: database is locked)\n");
}

#[test]
fn the_page_lists_one_line_per_session_and_its_best_match() {
    let mut first = session("claude", "s1", NaiveDate::from_ymd_opt(2026, 11, 13).unwrap().and_hms_opt(11, 1, 0));
    first.project = "harbor".into();
    first.resume = "claude --resume s1".into();
    let mut matches: Vec<Match> = (0..3)
        .map(|n| Match { role: "tool".into(), snippet: format!("hit {n} {}", "x".repeat(300)), when: None })
        .collect();
    matches.push(Match { role: "user".into(), snippet: format!("said {}", "y".repeat(300)), when: None });
    matches.push(Match { role: "command".into(), snippet: "make deploy".into(), when: None });
    first.matches = matches;
    let second = session("claude", "s2", day(2026, 1, 1));

    let (out, _) = printed(vec![second, first], &[], 1);

    let long = "y".repeat(195);
    let expected = format!(
        "\n5 matches in 2 sessions · claude 2\n\n\
         2026-11-13 11:01 · claude · harbor · s1 · 5 matches (1 user, 1 command, 3 tool)\n\
         \x20 user · said {long}\n\n\
         ... and 1 more sessions (use --limit to see more)\n"
    );
    assert_eq!(out, expected);
}

#[test]
fn no_session_says_so() {
    let (out, _) = printed(vec![], &[], 20);
    assert_eq!(out, "No matches found.\n");
}
