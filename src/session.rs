//! What a search finds: sessions and the turns of each that matched.

use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta};

use crate::text::collapse_whitespace;

/// Characters of context kept on each side of a match.
pub const SNIPPET_PAD: usize = 100;

#[derive(Debug, Clone, PartialEq)]
pub struct Match {
    /// "user" (typed by the user) | "assistant" | "tool" | "summary" | "system"
    pub role: String,
    pub snippet: String,
    /// When it was said, for sources that record it.
    pub when: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Session {
    pub source: String,
    pub id: String,
    pub project: String,
    pub when: Option<NaiveDateTime>,
    pub resume: String,
    pub matches: Vec<Match>,
    /// The source stores only part of the conversation.
    pub partial: bool,
    /// What is missing, when partial and the default wording is wrong.
    pub note: String,
    /// The transcript on disk, when the source keeps one file per session.
    pub path: String,
    /// For a subagent's conversation: its description, type and parent session.
    pub subagent: String,
    /// The id `--session` takes for this hit, when it is not `id`: a Codex
    /// thread of its own, filed under its conversation's id.
    pub open_id: String,
    /// A few words for the list's header line: a subagent's description, what
    /// a partial source leaves out.
    pub tag: String,
}

impl Session {
    /// The id to hand `--session` to open this hit.
    pub fn id_to_open(&self) -> &str {
        if self.open_id.is_empty() { &self.id } else { &self.open_id }
    }
}

/// One turn of a whole conversation, for `--session`: who said it, the text,
/// and when, for the sources that record it.
#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub role: String,
    pub text: String,
    pub when: Option<NaiveDateTime>,
}

/// ISO-8601 (often with a Z) -> naive local time, as Python's `parse_iso` gives it.
///
/// Sessions come from many sources; some carry a timezone and some don't.
/// Mixed aware and naive times do not compare, so everything lands as naive local.
pub fn parse_iso(stamp: &str) -> Option<NaiveDateTime> {
    let (naive, offset_seconds) = from_iso_format(&stamp.replace('Z', "+00:00"))?;
    match offset_seconds {
        None => Some(naive),
        Some(offset) => {
            let utc = naive.checked_sub_signed(TimeDelta::seconds(offset))?;
            Some(utc.and_utc().with_timezone(&Local).naive_local())
        }
    }
}

/// A file's modification time as Python's `datetime.fromtimestamp(st_mtime)` gives it:
/// local, naive, rounded half-even to the microsecond.
pub fn local_time_of_timestamp(timestamp: f64) -> Option<NaiveDateTime> {
    let mut seconds = timestamp.trunc();
    let mut microseconds = (timestamp.fract() * 1e6).round_ties_even();
    if microseconds >= 1e6 {
        microseconds -= 1e6;
        seconds += 1.0;
    } else if microseconds < 0.0 {
        microseconds += 1e6;
        seconds -= 1.0;
    }
    let instant = DateTime::from_timestamp(seconds as i64, 0)?;
    let local = instant.with_timezone(&Local).naive_local();
    local.checked_add_signed(TimeDelta::microseconds(microseconds as i64))
}

/// Python's `datetime.fromisoformat`, for the forms the agents write:
/// `YYYY-MM-DD` or `YYYYMMDD`, then any one separator and `HH[:MM[:SS[.fff]]]`
/// (or without colons), then an optional `+HH[:MM[:SS]]` offset.
/// Returns the naive time and the offset in seconds, if any.
fn from_iso_format(text: &str) -> Option<(NaiveDateTime, Option<i64>)> {
    let bytes = text.as_bytes();
    let (date, rest) = if bytes.len() >= 10 && bytes[4] == b'-' && bytes[7] == b'-' {
        let date = NaiveDate::from_ymd_opt(digits(&text[0..4])?, digits(&text[5..7])?, digits(&text[8..10])?)?;
        (date, &text[10..])
    } else if bytes.len() >= 8 && bytes[..8].iter().all(u8::is_ascii_digit) {
        let date = NaiveDate::from_ymd_opt(digits(&text[0..4])?, digits(&text[4..6])?, digits(&text[6..8])?)?;
        (date, &text[8..])
    } else {
        return None;
    };
    let mut characters = rest.chars();
    if characters.next().is_none() {
        return Some((date.and_time(NaiveTime::MIN), None));
    }
    let time_text = characters.as_str();
    let (time_part, offset_part) = match time_text.find(['+', '-']) {
        Some(at) => (&time_text[..at], Some(&time_text[at..])),
        None => (time_text, None),
    };
    let (hour, minute, second, microsecond) = clock(time_part)?;
    let time = NaiveTime::from_hms_micro_opt(hour, minute, second, microsecond)?;
    let offset = match offset_part {
        None => None,
        Some(part) => {
            let sign = if part.starts_with('-') { -1 } else { 1 };
            let (hours, minutes, seconds, _) = clock(&part[1..])?;
            if hours > 23 || minutes > 59 || seconds > 59 {
                return None;
            }
            Some(sign * (hours as i64 * 3600 + minutes as i64 * 60 + seconds as i64))
        }
    };
    Some((date.and_time(time), offset))
}

/// `HH`, `HH:MM`, `HH:MM:SS`, `HHMM` or `HHMMSS`, each with an optional
/// fraction of a second after `.` or `,`; digits past the sixth are dropped.
fn clock(text: &str) -> Option<(u32, u32, u32, u32)> {
    let (whole, fraction) = match text.find(['.', ',']) {
        Some(at) => (&text[..at], Some(&text[at + 1..])),
        None => (text, None),
    };
    let fields: Vec<&str> = if whole.contains(':') {
        whole.split(':').collect()
    } else {
        if whole.len() % 2 != 0 || !whole.is_ascii() {
            return None;
        }
        (0..whole.len()).step_by(2).map(|at| &whole[at..at + 2]).collect()
    };
    if fields.is_empty() || fields.len() > 3 || fields.iter().any(|field| field.len() != 2) {
        return None;
    }
    let number = |at: usize| fields.get(at).map_or(Some(0), |field| digits(field));
    let microsecond = match fraction {
        None => 0,
        Some(fraction) => {
            if fields.len() != 3 || fraction.is_empty() || !fraction.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let kept = &fraction[..fraction.len().min(6)];
            digits::<u32>(kept)? * 10u32.pow(6 - kept.len() as u32)
        }
    };
    Some((number(0)?, number(1)?, number(2)?, microsecond))
}

fn digits<T: std::str::FromStr>(text: &str) -> Option<T> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// The match with up to `SNIPPET_PAD` characters on each side, marked with
/// "..." where text was cut, its whitespace collapsed. `start` and `end` are
/// byte offsets; the padding counts characters, as Python does.
pub fn snippet_for(text: &str, start: usize, end: usize) -> String {
    snippet_with_padding(text, start, end, SNIPPET_PAD)
}

/// `snippet_for` with `padding` characters on each side.
pub fn snippet_with_padding(text: &str, start: usize, end: usize, padding: usize) -> String {
    let mut from = start;
    let mut steps = 0;
    let mut before = text[..start].char_indices().rev();
    while steps < padding {
        match before.next() {
            Some((at, _)) => from = at,
            None => break,
        }
        steps += 1;
    }
    let cut_before = from > 0;

    let mut to = end;
    let mut after = text[end..].chars();
    for _ in 0..padding {
        match after.next() {
            Some(character) => to += character.len_utf8(),
            None => break,
        }
    }
    let cut_after = to < text.len();

    let mut snippet = String::with_capacity(to - from + 6);
    if cut_before {
        snippet.push_str("...");
    }
    snippet.push_str(&text[from..to]);
    if cut_after {
        snippet.push_str("...");
    }
    collapse_whitespace(&snippet)
}

/// Whether a project path contains the needle, ignoring case; no needle matches all.
pub fn matches_project(project: &str, needle: Option<&str>) -> bool {
    match needle {
        None | Some("") => true,
        Some(needle) => project.to_lowercase().contains(&needle.to_lowercase()),
    }
}

/// The last component of a path, as Python's `Path(path).name` gives it.
pub fn name_of(path: &str) -> String {
    path.split('/')
        .rfind(|part| !part.is_empty() && *part != ".")
        .unwrap_or("")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippet_pads_by_characters_and_marks_cuts() {
        let text = format!("{}needle{}", "á".repeat(150), "é".repeat(150));
        let start = text.find("needle").unwrap();
        let snippet = snippet_for(&text, start, start + 6);
        assert_eq!(snippet, format!("...{}needle{}...", "á".repeat(100), "é".repeat(100)));
        assert_eq!(snippet_for("a needle b", 2, 8), "a needle b");
    }

    #[test]
    fn iso_forms_parse() {
        let naive = parse_iso("2026-07-09T07:27:54").unwrap();
        assert_eq!(naive.to_string(), "2026-07-09 07:27:54");
        assert!(parse_iso("2026-07-09T07:27:54.039Z").is_some());
        assert!(parse_iso("not a date").is_none());
        assert!(parse_iso("None").is_none());
    }

    #[test]
    fn name_is_the_last_component() {
        assert_eq!(name_of("/home/x/work/harbor"), "harbor");
        assert_eq!(name_of("/home/x/"), "x");
        assert_eq!(name_of(""), "");
    }
}
