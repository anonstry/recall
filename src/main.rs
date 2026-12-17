use std::io::{self, Write};
use std::process::exit;
use std::sync::Arc;

use recall::cli::{self, Arguments, HELP, Parsed, USAGE};
use recall::hidden_models::HiddenModels;
use recall::prefilter::trim_edge_wildcards;
use recall::sources::{Source, registry};
use recall::{cache, fan_out, report};
use recall::pattern::Pattern;
use recall::text::python_repr;

fn main() {
    let arguments: Vec<String> = std::env::args_os().skip(1).map(|argument| argument.to_string_lossy().into_owned()).collect();
    let arguments = match cli::parse(&arguments) {
        Ok(Parsed::Run(arguments)) => arguments,
        Ok(Parsed::Help) => {
            print!("{USAGE}{HELP}");
            exit(0);
        }
        Err(message) => refuse_the_command_line(&message),
    };
    let cache_directory = cache::default_directory();
    let hidden_models = if arguments.include_hidden_models {
        HiddenModels::none()
    } else {
        match HiddenModels::from_file(&HiddenModels::file_of(&cache::home_directory())) {
            Ok(hidden_models) => hidden_models,
            Err(error) => {
                eprintln!("{error}");
                exit(1);
            }
        }
    };
    let sources = registry(&cache::home_directory(), &cache_directory, hidden_models);
    let code = match run(arguments, &sources, &cache_directory) {
        Ok(()) => 0,
        Err(message) => {
            let _ = io::stdout().flush();
            eprintln!("{message}");
            1
        }
    };
    let _ = io::stdout().flush();
    // A source past its deadline may still be running; it is not waited for.
    exit(code);
}

/// What argparse does with a bad command line: the usage, the error, exit 2.
fn refuse_the_command_line(message: &str) -> ! {
    eprint!("{USAGE}");
    eprintln!("recall: error: {message}");
    exit(2);
}

fn run(arguments: Arguments, sources: &[Arc<dyn Source>], cache_directory: &std::path::Path) -> Result<(), String> {
    let mut out = io::stdout().lock();
    if arguments.rebuild {
        rebuild(&mut out, sources, cache_directory)?;
        if arguments.query.is_none() {
            return Ok(());
        }
    }

    if arguments.show_sources {
        return printed(report::list_sources(&mut out, sources));
    }
    if let Some(session_id) = arguments.session.as_deref().filter(|id| !id.is_empty()) {
        let opened = if let Some(query) = arguments.query.as_deref() {
            // Inside one session: the same regex and trimming as a search.
            let pattern = Pattern::new(&trim_edge_wildcards(query)).map_err(|error| format!("bad regex: {error}"))?;
            let context = arguments.context.unwrap_or(cli::DEFAULT_CONTEXT);
            report::search_inside(&mut out, sources, session_id, &pattern, arguments.roles.as_deref(), context)
        } else if let Some(range) = arguments.turns {
            report::print_turns(&mut out, sources, session_id, range.first, range.last)
        } else {
            report::open_session(&mut out, sources, session_id, arguments.dump)
        };
        let found = match opened {
            Err(error) if error.message.contains("Broken pipe") => return Ok(()),
            other => other.map_err(|error| error.to_string())?,
        };
        if !found {
            return Err(format!("no session with id {} in any source that indexes sessions by id", python_repr(session_id)));
        }
        return Ok(());
    }
    let Some(query) = arguments.query.as_deref() else {
        drop(out);
        refuse_the_command_line("a query is required (or use --session / --sources)");
    };

    let pattern = Pattern::new(&trim_edge_wildcards(query)).map_err(|error| format!("bad regex: {error}"))?;
    let chosen = chosen_sources(arguments.sources.as_deref(), sources)?;
    let (sessions, failures) = fan_out::run(&chosen, Arc::new(pattern), arguments.project.clone(), arguments.roles.clone(), arguments.deadline);
    printed(report::render(&mut out, &mut io::stderr(), sessions, &failures, arguments.limit, report::View {
        oldest_first: arguments.oldest_first,
        count_only: arguments.count_only,
        matches_shown: arguments.matches_shown,
    }))
}

/// A reader that stopped reading (`recall x | head`) is not an error worth a line.
fn printed(result: io::Result<()>) -> Result<(), String> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        other => other.map_err(|error| error.to_string()),
    }
}

/// The sources a search reads only when `--from` names them.
const SEARCHED_ONLY_BY_NAME: [&str; 1] = ["opencode"];

/// The sources `--from` names; when it names none, every source but those searched only by name.
fn chosen_sources(raw: Option<&str>, sources: &[Arc<dyn Source>]) -> Result<Vec<Arc<dyn Source>>, String> {
    let Some(raw) = raw.filter(|raw| !raw.is_empty()) else {
        return Ok(sources.iter().filter(|source| !SEARCHED_ONLY_BY_NAME.contains(&source.name())).cloned().collect());
    };
    let wanted: Vec<String> = raw.split(',').map(|name| name.trim().to_lowercase()).filter(|name| !name.is_empty()).collect();
    let find = |name: &str| sources.iter().find(|source| source.name() == name);
    let unknown: Vec<&str> = wanted.iter().map(String::as_str).filter(|name| find(name).is_none()).collect();
    if !unknown.is_empty() {
        let known: Vec<&str> = sources.iter().map(|source| source.name()).collect();
        return Err(format!("unknown source(s): {}. known: {}", unknown.join(", "), known.join(", ")));
    }
    Ok(wanted.iter().filter_map(|name| find(name).cloned()).collect())
}

/// Drop the caches and build the ones a search could not finish in its deadline.
///
/// Claude's index takes minutes and Cursor's first sync about one, so every
/// cached source builds here, outside the deadline of a search.
fn rebuild(out: &mut dyn Write, sources: &[Arc<dyn Source>], cache_directory: &std::path::Path) -> Result<(), String> {
    cache::clear(cache_directory).map_err(|error| error.to_string())?;
    writeln!(out, "cache cleared").and_then(|()| out.flush()).map_err(|error| error.to_string())?;
    for source in sources {
        source
            .rebuild(&mut |line: &str| {
                let _ = writeln!(out, "{line}").and_then(|()| out.flush());
            })
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}
