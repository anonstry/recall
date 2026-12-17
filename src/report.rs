//! What recall prints. Agents read it, so each line says what it is in words.
//!
//! The list gives one header line per session and its best matches;
//! inside one session, the matching turns with the turns around them, or chosen
//! turns whole.

use std::io::{self, Write};
use std::sync::Arc;

use chrono::NaiveDateTime;

use crate::failure::SourceError;
use crate::fan_out::Failure;
use crate::pattern::Pattern;
use crate::session::{Match, Session, Turn, snippet_with_padding};
use crate::sources::Source;
use crate::text::{collapse_whitespace, first_characters, format_general};

/// How the sessions are shown: `--oldest`, `--count` and `--matches`.
#[derive(Debug, Clone, Copy)]
pub struct View {
    pub oldest_first: bool,
    pub count_only: bool,
    pub matches_shown: usize,
}

impl Default for View {
    fn default() -> View {
        View { oldest_first: false, count_only: false, matches_shown: 1 }
    }
}
pub const SNIPPET_WIDTH: usize = 200;

fn minute_of(when: &NaiveDateTime) -> String {
    when.format("%Y-%m-%d %H:%M").to_string()
}

/// Python's `items[:limit]`, where a negative limit counts from the end.
fn first_of<T>(items: &[T], limit: i64) -> &[T] {
    let length = items.len() as i64;
    let end = if limit >= 0 { limit.min(length) } else { (length + limit).max(0) };
    &items[..end as usize]
}

pub fn render(out: &mut dyn Write, errors: &mut dyn Write, mut sessions: Vec<Session>, failures: &[(String, Failure)], limit: i64, view: View) -> io::Result<()> {
    if sessions.is_empty() {
        writeln!(out, "No matches found.")?;
        out.flush()?;
        return print_failures(errors, failures);
    }

    // Undated sessions sort last rather than crash, in either order. A stable
    // sort keeps equal dates in the order the sources gave them.
    if view.oldest_first {
        sessions.sort_by_key(|session| (session.when.is_none(), session.when));
    } else {
        sessions.sort_by_key(|session| std::cmp::Reverse(session.when));
    }

    let total: usize = sessions.iter().map(|session| session.matches.len()).sum();
    let mut per_source: Vec<(String, usize)> = Vec::new();
    for session in &sessions {
        match per_source.iter_mut().find(|(name, _)| *name == session.source) {
            Some((_, count)) => *count += 1,
            None => per_source.push((session.source.clone(), 1)),
        }
    }
    per_source.sort();
    let tally: Vec<String> = per_source.iter().map(|(name, count)| format!("{name} {count}")).collect();
    writeln!(out, "\n{total} matches in {} sessions · {}\n", sessions.len(), tally.join(" · "))?;

    if view.count_only {
        print_months(out, &sessions)?;
        out.flush()?;
        return print_failures(errors, failures);
    }

    for session in first_of(&sessions, limit) {
        writeln!(out, "{}", header_of(session))?;
        for found in shown_matches(&session.matches, view.matches_shown) {
            let said_at = found.when.as_ref().map_or_else(String::new, |when| format!("{} · ", minute_of(when)));
            writeln!(out, "  {} · {said_at}{}", found.role, first_characters(&found.snippet, SNIPPET_WIDTH))?;
        }
        writeln!(out)?;
    }

    let remaining = sessions.len() as i64 - limit;
    if remaining > 0 {
        writeln!(out, "... and {remaining} more sessions (use --limit to see more)")?;
    }
    out.flush()?;
    print_failures(errors, failures)
}

/// Who comes first among the matches a session shows: what the user and the
/// agent said, then what the agent ran, then the rest (tool output, summaries,
/// notices), which would otherwise fill the lines.
fn priority_of(role: &str) -> u8 {
    match role {
        "user" => 0,
        "assistant" => 1,
        "command" => 2,
        _ => 3,
    }
}

/// The `count` matches a session shows: the first by role priority, then by
/// place in the conversation, printed in the conversation's order.
pub fn shown_matches(matches: &[Match], count: usize) -> Vec<&Match> {
    let mut chosen: Vec<usize> = (0..matches.len()).collect();
    chosen.sort_by_key(|&at| (priority_of(&matches[at].role), at));
    chosen.truncate(count);
    chosen.sort_unstable();
    chosen.into_iter().map(|at| &matches[at]).collect()
}

/// The roles a header counts first, in this order; the others follow by name.
const ROLES_COUNTED_FIRST: [&str; 4] = ["user", "assistant", "command", "tool"];

/// "3 user, 1 command": the matches of each role that occurs.
fn counts_by_role(matches: &[Match]) -> String {
    let mut counted: Vec<(String, usize)> = Vec::new();
    for found in matches {
        match counted.iter_mut().find(|(role, _)| *role == found.role) {
            Some((_, count)) => *count += 1,
            None => counted.push((found.role.clone(), 1)),
        }
    }
    let rank = |role: &str| ROLES_COUNTED_FIRST.iter().position(|first| *first == role).unwrap_or(ROLES_COUNTED_FIRST.len());
    counted.sort_by(|(one, _), (other, _)| (rank(one), one).cmp(&(rank(other), other)));
    counted.iter().map(|(role, count)| format!("{count} {role}")).collect::<Vec<_>>().join(", ")
}

/// One session in one line: when, where, the id `--session` takes, and its
/// matches by role; a subagent or a partial source says so at the end.
pub fn header_of(session: &Session) -> String {
    let when = session.when.as_ref().map_or_else(|| "unknown date".to_string(), minute_of);
    let project = if session.project.is_empty() { "-" } else { &session.project };
    let counts = counts_by_role(&session.matches);
    let counts = if counts.is_empty() { String::new() } else { format!(" ({counts})") };
    let mut header =
        format!("{when} · {} · {project} · {} · {} matches{counts}", session.source, session.id_to_open(), session.matches.len());
    if !session.tag.is_empty() {
        header += &format!(" · {}", session.tag);
    } else if session.partial {
        header += " · partial";
    }
    header
}

/// Sessions per month and source, in the order the sessions are listed.
fn print_months(out: &mut dyn Write, sessions: &[Session]) -> io::Result<()> {
    let mut months: Vec<(String, Vec<(String, usize)>)> = Vec::new();
    for session in sessions {
        let month = session.when.as_ref().map_or_else(|| "unknown date".to_string(), |when| when.format("%Y-%m").to_string());
        if months.last().is_none_or(|(last, _)| *last != month) {
            months.push((month, Vec::new()));
        }
        let per_source = &mut months.last_mut().expect("just pushed").1;
        match per_source.iter_mut().find(|(name, _)| *name == session.source) {
            Some((_, count)) => *count += 1,
            None => per_source.push((session.source.clone(), 1)),
        }
    }
    writeln!(out, "Sessions per month:")?;
    for (month, mut per_source) in months {
        per_source.sort();
        let tally: Vec<String> = per_source.iter().map(|(name, count)| format!("{name} {count}")).collect();
        writeln!(out, "  {month:<12} {}", tally.join(" · "))?;
    }
    Ok(())
}

pub fn print_failures(errors: &mut dyn Write, failures: &[(String, Failure)]) -> io::Result<()> {
    for (name, failure) in failures {
        match failure {
            Failure::TimedOut(deadline) => writeln!(
                errors,
                "{name}: stopped, no answer after {}s. If its cache was being built (the first search after \
                 an update or a --rebuild), search again: it goes on from where it stopped. Otherwise the query is \
                 slow, which only a lookaround or a backreference can be: narrow it with --from or --project.",
                format_general(*deadline)
            )?,
            Failure::Broke(error) => writeln!(errors, "{name}: unavailable ({error})")?,
        }
    }
    errors.flush()
}

/// Resolve a session id to the transcript that holds it. Returns whether one was found.
///
/// Searching for the id would be the wrong tool: it scans message text, where
/// the id never appears. Only the sources that keep one addressable file per
/// session can answer this; the others are passed over.
pub fn open_session(out: &mut dyn Write, sources: &[Arc<dyn Source>], session_id: &str, dump: bool) -> Result<bool, SourceError> {
    for source in sources {
        let Some(session) = source.by_id(session_id)? else { continue };

        let when = session.when.as_ref().map_or_else(|| "unknown date".to_string(), minute_of);
        writeln!(out, "\n═══ {when} · {} ═══", session.source)?;
        if !session.project.is_empty() {
            writeln!(out, "Project:    {}", session.project)?;
        }
        if !session.path.is_empty() {
            writeln!(out, "Transcript: {}", session.path)?;
        }
        if !session.resume.is_empty() {
            writeln!(out, "Resume:     {}", session.resume)?;
        }
        if !session.subagent.is_empty() {
            writeln!(out, "Subagent:   {}", session.subagent)?;
        }

        if !dump {
            // A source that keeps its sessions in a database has no file to read.
            let how = if session.path.is_empty() {
                "Search inside it with a query, or print it with --turns or --dump."
            } else {
                "Read the transcript above, or re-run with --dump to print it here."
            };
            writeln!(out, "\n{how}\n")?;
            return Ok(true);
        }

        writeln!(out)?;
        for (role, text) in source.transcript(&session)? {
            writeln!(out, "{role} · {text}\n")?;
        }
        return Ok(true);
    }
    Ok(false)
}

pub fn list_sources(out: &mut dyn Write, sources: &[Arc<dyn Source>]) -> io::Result<()> {
    writeln!(out)?;
    for source in sources {
        match source.count() {
            Err(error) => writeln!(out, "  {:<10} unavailable ({})", source.name(), error.kind)?,
            Ok(0) => writeln!(out, "  {:<10} no local history", source.name())?,
            Ok(count) => writeln!(out, "  {:<10} {count} sessions", source.name())?,
        }
    }
    writeln!(out)
}

/// A session opened by id, with the source that reads its turns.
type Opened = (Arc<dyn Source>, Session);

/// The source that opens this session id, and the session.
fn find_session(sources: &[Arc<dyn Source>], session_id: &str) -> Result<Option<Opened>, SourceError> {
    for source in sources {
        if let Some(session) = source.by_id(session_id)? {
            return Ok(Some((Arc::clone(source), session)));
        }
    }
    Ok(None)
}

/// The characters a matching turn shows on each side of its match, inside a session.
pub const TURN_PADDING: usize = 300;
/// The characters a context turn shows, from its start.
pub const CONTEXT_WIDTH: usize = 300;

/// The header of a session opened by id: when, where, the id, what was found,
/// and the resume command on a line of its own.
fn write_session_header(out: &mut dyn Write, session: &Session, session_id: &str, found: &str) -> io::Result<()> {
    let when = session.when.as_ref().map_or_else(|| "unknown date".to_string(), minute_of);
    let project = if session.project.is_empty() { "-" } else { &session.project };
    let tag = if session.tag.is_empty() { String::new() } else { format!(" · {}", session.tag) };
    writeln!(out, "\n{when} · {} · {project} · {session_id} · {found}{tag}", session.source)?;
    if !session.resume.is_empty() {
        writeln!(out, "Resume: {}", session.resume)?;
    }
    writeln!(out)
}

fn time_of(turn: &Turn) -> String {
    turn.when.as_ref().map_or_else(String::new, |when| format!("{} · ", minute_of(when)))
}

/// Search inside one session: each matching turn, numbered from 1 as `--turns`
/// and `--dump` count them, with `context` turns before and after it. Groups
/// that touch merge; a gap between them is one line. Returns whether the
/// session was found.
pub fn search_inside(
    out: &mut dyn Write,
    sources: &[Arc<dyn Source>],
    session_id: &str,
    pattern: &Pattern,
    roles: Option<&[String]>,
    context: usize,
) -> Result<bool, SourceError> {
    let Some((source, session)) = find_session(sources, session_id)? else { return Ok(false) };
    let turns = source.timed_transcript(&session)?;
    let matching: Vec<(usize, std::ops::Range<usize>)> = turns
        .iter()
        .enumerate()
        .filter(|(_, turn)| roles.is_none_or(|roles| roles.contains(&turn.role)))
        .filter_map(|(at, turn)| pattern.find(&turn.text).map(|range| (at, range)))
        .collect();
    write_session_header(out, &session, session_id, &format!("{} of {} turns match", matching.len(), turns.len()))?;
    if matching.is_empty() {
        writeln!(out, "No matches found in this session.")?;
        return Ok(true);
    }

    let mut shown_up_to: Option<usize> = None; // the last turn printed
    for (position, (at, range)) in matching.iter().enumerate() {
        let from = at.saturating_sub(context);
        let start = match shown_up_to {
            Some(last) if from <= last + 1 => last + 1,
            Some(last) => {
                writeln!(out, "  ... ({} turns)", from - last - 1)?;
                from
            }
            None => {
                if from > 0 {
                    writeln!(out, "  ... ({from} turns)")?;
                }
                from
            }
        };
        let next_match = matching.get(position + 1).map(|(next, _)| *next);
        for (context_at, turn) in turns.iter().enumerate().take(*at).skip(start) {
            write_context(out, context_at, turn)?;
        }
        if shown_up_to.is_none_or(|last| *at > last) {
            let turn = &turns[*at];
            let text = snippet_with_padding(&turn.text, range.start, range.end, TURN_PADDING);
            writeln!(out, "> {} · {} · {}{text}", at + 1, turn.role, time_of(turn))?;
        }
        // The turns after it, up to the next match, which prints them itself.
        let until = (*at + context).min(turns.len() - 1);
        let until = next_match.map_or(until, |next| until.min(next.saturating_sub(1)));
        for (context_at, turn) in turns.iter().enumerate().take(until + 1).skip(*at + 1) {
            write_context(out, context_at, turn)?;
        }
        shown_up_to = Some(until.max(*at));
    }
    if let Some(last) = shown_up_to
        && last + 1 < turns.len()
    {
        writeln!(out, "  ... ({} turns)", turns.len() - last - 1)?;
    }
    writeln!(out)?;
    Ok(true)
}

/// A turn shown around a match: its start, marked as context.
fn write_context(out: &mut dyn Write, at: usize, turn: &Turn) -> io::Result<()> {
    let text = collapse_whitespace(&turn.text);
    let cut = first_characters(&text, CONTEXT_WIDTH);
    let more = if cut.len() < text.len() { "..." } else { "" };
    writeln!(out, "  {} · {} · {}context · {cut}{more}", at + 1, turn.role, time_of(turn))
}

/// Print turns `first` to `last` of a session whole, numbered from 1. Returns
/// whether the session was found; Err when it has fewer turns than `first`.
pub fn print_turns(out: &mut dyn Write, sources: &[Arc<dyn Source>], session_id: &str, first: usize, last: usize) -> Result<bool, SourceError> {
    let Some((source, session)) = find_session(sources, session_id)? else { return Ok(false) };
    let turns = source.timed_transcript(&session)?;
    if first > turns.len() {
        return Err(SourceError::new("IndexError", format!("the session has {} turns; there is no turn {first}", turns.len())));
    }
    let last = last.min(turns.len());
    write_session_header(out, &session, session_id, &format!("turns {first}-{last} of {}", turns.len()))?;
    for (at, turn) in turns.iter().enumerate().take(last).skip(first - 1) {
        writeln!(out, "{} · {} · {}{}\n", at + 1, turn.role, time_of(turn), turn.text)?;
    }
    Ok(true)
}
