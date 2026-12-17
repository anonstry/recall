//! The command line, read as Python's argparse read it: the same flags, the
//! same abbreviations, the same help and the same error lines.

use crate::fan_out::DEADLINE_SECONDS;
use crate::text::strip;

pub const USAGE: &str = "usage: recall [-h] [--from SOURCES] [--project PROJECT] [--limit LIMIT]
              [--session ID] [--dump] [--sources] [--rebuild]
              [--deadline DEADLINE] [--oldest] [--count] [--role ROLES]
              [--matches N] [--context N] [--turns A-B]
              [--include-hidden-models]
              [query]
";

pub const HELP: &str = "
Search every coding agent's conversation history.

positional arguments:
  query                 search query (regex, case-insensitive)

options:
  -h, --help            show this help message and exit
  --from, -f SOURCES    restrict to sources, e.g. claude,codex (default: all but
                        opencode, which is searched only by name)
  --project, -p PROJECT
                        filter by project path substring
  --limit, -l LIMIT     max sessions to show (default 25)
  --session, -s ID      open one session by its id instead of searching; with
                        a query, search inside it
  --dump                with --session, print the whole conversation
  --sources             list sources and exit
  --rebuild             drop the local text caches and build them again,
                        Claude's index included (5 to 8 min)
  --deadline DEADLINE   seconds before a slow source is given up (default 60)
  --oldest              list the oldest sessions first
  --count               print only how many sessions match, per month and source
  --role ROLES          keep only matches of these roles, e.g. user,assistant
  --matches N           matches shown under each listed session (default 3)
  --context N           with --session and a query, the turns shown before and
                        after each matching turn (default 1)
  --turns A-B           with --session, print these turns whole (or one: A)
  --include-hidden-models
                        also list the sessions of the models named in
                        ~/.config/recall/hidden-models; pass it only when
                        the user asks for them by name
";

#[derive(Debug, Clone, PartialEq)]
pub struct Arguments {
    pub query: Option<String>,
    /// `--from`: the sources to ask, comma-separated.
    pub sources: Option<String>,
    pub project: Option<String>,
    pub limit: i64,
    pub session: Option<String>,
    pub dump: bool,
    /// `--sources`: list them and exit.
    pub show_sources: bool,
    pub rebuild: bool,
    pub deadline: f64,
    /// `--oldest`: the oldest sessions first, for a question about origins.
    pub oldest_first: bool,
    /// `--count`: the tally alone, the census before reading.
    pub count_only: bool,
    /// `--role`: only the matches of these roles; None keeps all.
    pub roles: Option<Vec<String>>,
    /// `--matches`: how many matches each listed session shows.
    pub matches_shown: usize,
    /// `--context`: turns around each match, inside one session; None when not given.
    pub context: Option<usize>,
    /// `--turns`: the turns of one session to print whole, numbered from 1.
    pub turns: Option<TurnRange>,
    /// `--include-hidden-models`: show the sessions of hidden models. Written whole only.
    pub include_hidden_models: bool,
}

/// Turns `first` to `last` of a session, both included, numbered from 1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TurnRange {
    pub first: usize,
    pub last: usize,
}

/// `A-B` or `A`, both from 1, A not past B.
fn turn_range_of(text: &str) -> Option<TurnRange> {
    let number = |part: &str| strip(part).parse::<usize>().ok().filter(|number| *number >= 1);
    let (first, last) = match text.split_once('-') {
        Some((first, last)) => (number(first)?, number(last)?),
        None => (number(text)?, number(text)?),
    };
    (first <= last).then_some(TurnRange { first, last })
}

/// The turns `--context` shows when not given.
pub const DEFAULT_CONTEXT: usize = 1;

/// The sessions a list shows when `--limit` is not given.
pub const DEFAULT_LIMIT: i64 = 25;

/// The matches under each listed session when `--matches` is not given.
pub const DEFAULT_MATCHES: usize = 3;

impl Default for Arguments {
    fn default() -> Arguments {
        Arguments {
            query: None,
            sources: None,
            project: None,
            limit: DEFAULT_LIMIT,
            session: None,
            dump: false,
            show_sources: false,
            rebuild: false,
            deadline: DEADLINE_SECONDS,
            oldest_first: false,
            count_only: false,
            roles: None,
            matches_shown: DEFAULT_MATCHES,
            context: None,
            turns: None,
            include_hidden_models: false,
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Parsed {
    Run(Arguments),
    Help,
}

#[derive(Clone, Copy, PartialEq)]
enum Flag {
    From,
    Project,
    Limit,
    Session,
    Dump,
    Sources,
    Rebuild,
    Deadline,
    Oldest,
    Count,
    Role,
    Matches,
    Context,
    Turns,
    IncludeHiddenModels,
    Help,
}

/// (long name, short name, option): the order argparse lists them in.
const OPTIONS: [(&str, Option<&str>, Flag); 16] = [
    ("--help", Some("-h"), Flag::Help),
    ("--from", Some("-f"), Flag::From),
    ("--project", Some("-p"), Flag::Project),
    ("--limit", Some("-l"), Flag::Limit),
    ("--session", Some("-s"), Flag::Session),
    ("--dump", None, Flag::Dump),
    ("--sources", None, Flag::Sources),
    ("--rebuild", None, Flag::Rebuild),
    ("--deadline", None, Flag::Deadline),
    ("--oldest", None, Flag::Oldest),
    ("--count", None, Flag::Count),
    ("--role", None, Flag::Role),
    ("--matches", None, Flag::Matches),
    ("--context", None, Flag::Context),
    ("--turns", None, Flag::Turns),
    ("--include-hidden-models", None, Flag::IncludeHiddenModels),
];

impl Flag {
    fn takes_value(self) -> bool {
        matches!(self, Flag::From | Flag::Project | Flag::Limit | Flag::Session | Flag::Deadline | Flag::Role | Flag::Matches | Flag::Context | Flag::Turns)
    }

    /// How argparse names it in an error: every spelling, joined by "/".
    fn label(self) -> String {
        let (long, short, _) = OPTIONS.iter().find(|(_, _, option)| *option == self).expect("every option is listed");
        match short {
            Some(short) => format!("{long}/{short}"),
            None => long.to_string(),
        }
    }
}

/// `-5` or `-.5`: argparse reads these as values, since no option looks like a number.
fn looks_like_negative_number(argument: &str) -> bool {
    let Some(rest) = argument.strip_prefix('-') else { return false };
    let all_digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    all_digits(rest) || rest.split_once('.').is_some_and(|(whole, fraction)| whole.bytes().all(|b| b.is_ascii_digit()) && all_digits(fraction))
}

/// Whether argparse takes the argument for an option rather than a value.
fn looks_like_an_option(argument: &str) -> bool {
    argument.starts_with('-') && argument != "-" && !looks_like_negative_number(argument) && !argument.contains(' ')
        || argument.starts_with('-') && argument.contains('=') && argument.split_once('=').is_some_and(|(name, _)| find_option(name).is_ok())
}

/// The option a flag names, its long form abbreviated or not.
fn find_option(name: &str) -> Result<Option<Flag>, String> {
    if let Some((_, _, option)) = OPTIONS.iter().find(|(long, short, _)| *long == name || *short == Some(name)) {
        return Ok(Some(*option));
    }
    if !name.starts_with("--") {
        return Ok(None);
    }
    // This flag is never reached by a prefix, so an agent cannot show hidden models by accident.
    let candidates: Vec<&(&str, Option<&str>, Flag)> =
        OPTIONS.iter().filter(|(long, _, option)| *option != Flag::IncludeHiddenModels && long.starts_with(name)).collect();
    match candidates.as_slice() {
        [] => Ok(None),
        [(_, _, option)] => Ok(Some(*option)),
        many => {
            let names: Vec<&str> = many.iter().map(|(long, _, _)| *long).collect();
            Err(format!("ambiguous option: {name} could match {}", names.join(", ")))
        }
    }
}

/// Python's `int()` of a command-line value.
pub fn python_int_text(text: &str) -> Option<i64> {
    let text = strip(text);
    let (sign, digits) = match text.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, text.strip_prefix('+').unwrap_or(text)),
    };
    if digits.is_empty() || digits.starts_with('_') || digits.ends_with('_') || digits.contains("__") {
        return None;
    }
    let digits = digits.replace('_', "");
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<i64>().ok().map(|number| sign * number)
}

/// Python's `float()` of a command-line value.
fn python_float(text: &str) -> Option<f64> {
    let text = strip(text);
    let lowered = text.to_ascii_lowercase();
    let bare = lowered.trim_start_matches(['+', '-']);
    if matches!(bare, "inf" | "infinity" | "nan") {
        return lowered.parse().ok();
    }
    if text.contains("__") || text.starts_with('_') || text.ends_with('_') {
        return None;
    }
    let cleaned = text.replace('_', "");
    if cleaned.is_empty() || !cleaned.bytes().all(|b| b.is_ascii_digit() || b"+-.eE".contains(&b)) {
        return None;
    }
    cleaned.parse().ok()
}

/// The roles `--role` lists, or None when it lists none; Err names the unknown ones.
fn roles_of(value: &str) -> Result<Option<Vec<String>>, String> {
    let roles: Vec<String> = value.split(',').map(|role| role.trim().to_lowercase()).filter(|role| !role.is_empty()).collect();
    let known = crate::sources::ROLES;
    let unknown: Vec<&str> = roles.iter().map(String::as_str).filter(|role| !known.contains(role)).collect();
    if !unknown.is_empty() {
        return Err(format!("unknown role(s): {}. known: {}", unknown.join(", "), known.join(", ")));
    }
    Ok((!roles.is_empty()).then_some(roles))
}

/// The arguments after the program name, or the line argparse would print after `recall: error: `.
pub fn parse(arguments: &[String]) -> Result<Parsed, String> {
    let mut parsed = Arguments::default();
    let mut unrecognized: Vec<String> = Vec::new();
    let mut only_values = false;
    let mut i = 0;
    while i < arguments.len() {
        let argument = &arguments[i];
        i += 1;
        if !only_values && argument == "--" {
            only_values = true;
            continue;
        }
        if only_values || !looks_like_an_option(argument) {
            if parsed.query.is_none() {
                parsed.query = Some(argument.clone());
            } else {
                unrecognized.push(argument.clone());
            }
            continue;
        }

        let (name, attached) = if argument.starts_with("--") {
            match argument.split_once('=') {
                Some((name, value)) => (name.to_string(), Some(value.to_string())),
                None => (argument.clone(), None),
            }
        } else if argument.len() > 2 && find_option(&argument[..2])?.is_some() {
            let value = argument[2..].strip_prefix('=').unwrap_or(&argument[2..]);
            (argument[..2].to_string(), Some(value.to_string()))
        } else {
            (argument.clone(), None)
        };
        let Some(option) = find_option(&name)? else {
            unrecognized.push(argument.clone());
            continue;
        };

        if !option.takes_value() {
            if let Some(attached) = attached {
                return Err(format!("argument {}: ignored explicit argument {}", option.label(), crate::text::python_repr(&attached)));
            }
            match option {
                Flag::Help => return Ok(Parsed::Help),
                Flag::Dump => parsed.dump = true,
                Flag::Sources => parsed.show_sources = true,
                Flag::Rebuild => parsed.rebuild = true,
                Flag::Oldest => parsed.oldest_first = true,
                Flag::Count => parsed.count_only = true,
                Flag::IncludeHiddenModels => parsed.include_hidden_models = true,
                _ => unreachable!("only flags take no value"),
            }
            continue;
        }

        let value = match attached {
            Some(value) => value,
            None => match arguments.get(i) {
                Some(next) if only_values || !looks_like_an_option(next) && next != "--" => {
                    i += 1;
                    next.clone()
                }
                _ => return Err(format!("argument {}: expected one argument", option.label())),
            },
        };
        match option {
            Flag::From => parsed.sources = Some(value),
            Flag::Project => parsed.project = Some(value),
            Flag::Session => parsed.session = Some(value),
            Flag::Role => parsed.roles = roles_of(&value).map_err(|unknown| format!("argument --role: {unknown}"))?,
            Flag::Limit => {
                parsed.limit = python_int_text(&value)
                    .ok_or_else(|| format!("argument {}: invalid int value: {}", option.label(), crate::text::python_repr(&value)))?
            }
            Flag::Matches => {
                let shown = python_int_text(&value)
                    .ok_or_else(|| format!("argument --matches: invalid int value: {}", crate::text::python_repr(&value)))?;
                if shown < 1 {
                    return Err("argument --matches: must be 1 or more".into());
                }
                parsed.matches_shown = shown as usize;
            }
            Flag::Context => {
                let around = python_int_text(&value)
                    .ok_or_else(|| format!("argument --context: invalid int value: {}", crate::text::python_repr(&value)))?;
                if around < 0 {
                    return Err("argument --context: must be 0 or more".into());
                }
                parsed.context = Some(around as usize);
            }
            Flag::Turns => {
                parsed.turns = Some(turn_range_of(&value).ok_or_else(|| {
                    format!("argument --turns: invalid range: {} (use A-B or A, counting from 1)", crate::text::python_repr(&value))
                })?);
            }
            Flag::Deadline => {
                parsed.deadline = python_float(&value)
                    .ok_or_else(|| format!("argument {}: invalid float value: {}", option.label(), crate::text::python_repr(&value)))?
            }
            _ => unreachable!("only these take a value"),
        }
    }
    if !unrecognized.is_empty() {
        return Err(format!("unrecognized arguments: {}", unrecognized.join(" ")));
    }
    let in_a_session = parsed.session.as_deref().is_some_and(|id| !id.is_empty());
    if parsed.turns.is_some() && !in_a_session {
        return Err("argument --turns: not allowed without --session".into());
    }
    if parsed.context.is_some() && !in_a_session {
        return Err("argument --context: not allowed without --session".into());
    }
    if parsed.turns.is_some() && parsed.query.is_some() {
        return Err("argument --turns: not allowed with a query; search the session, or print its turns".into());
    }
    if parsed.context.is_some() && parsed.query.is_none() {
        return Err("argument --context: needs a query to show the turns around".into());
    }
    if parsed.dump && in_a_session && (parsed.query.is_some() || parsed.turns.is_some()) {
        return Err("argument --dump: not allowed with a query or --turns".into());
    }
    Ok(Parsed::Run(parsed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(line: &[&str]) -> Result<Arguments, String> {
        match parse(&line.iter().map(|word| word.to_string()).collect::<Vec<_>>())? {
            Parsed::Run(arguments) => Ok(arguments),
            Parsed::Help => Err("help".into()),
        }
    }

    #[test]
    fn flags_in_any_order_and_spelling() {
        let parsed = run(&["deploy", "--from", "claude", "-l", "5", "--proj=harbor"]).unwrap();
        assert_eq!(parsed.query.as_deref(), Some("deploy"));
        assert_eq!(parsed.sources.as_deref(), Some("claude"));
        assert_eq!(parsed.limit, 5);
        assert_eq!(parsed.project.as_deref(), Some("harbor"));
        assert_eq!(run(&["-fclaude", "x"]).unwrap().sources.as_deref(), Some("claude"));
        assert_eq!(run(&["-l", "-3", "x"]).unwrap().limit, -3);
        assert_eq!(run(&["--", "-x"]).unwrap().query.as_deref(), Some("-x"));
    }

    #[test]
    fn hidden_models_show_only_with_the_whole_flag() {
        assert!(!run(&["q"]).unwrap().include_hidden_models);
        assert!(run(&["q", "--include-hidden-models"]).unwrap().include_hidden_models);
        assert_eq!(run(&["--include", "q"]).unwrap_err(), "unrecognized arguments: --include");
        assert_eq!(run(&["--include-hidden-model", "q"]).unwrap_err(), "unrecognized arguments: --include-hidden-model");
    }

    #[test]
    fn errors_read_as_argparse_writes_them() {
        assert_eq!(run(&["--limit", "x", "q"]).unwrap_err(), "argument --limit/-l: invalid int value: 'x'");
        assert_eq!(run(&["--s", "q"]).unwrap_err(), "ambiguous option: --s could match --session, --sources");
        assert_eq!(run(&["--from"]).unwrap_err(), "argument --from/-f: expected one argument");
        assert_eq!(run(&["a", "b"]).unwrap_err(), "unrecognized arguments: b");
        assert_eq!(run(&["--nope", "a"]).unwrap_err(), "unrecognized arguments: --nope");
        assert_eq!(run(&["--include-hidden", "q"]).unwrap_err(), "unrecognized arguments: --include-hidden");
        assert_eq!(run(&["--deadline", "soon"]).unwrap_err(), "argument --deadline: invalid float value: 'soon'");
    }
}
