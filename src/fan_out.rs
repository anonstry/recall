//! Ask every source at once. One broken or endless source must not sink the others.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::failure::SourceError;
use crate::pattern::Pattern;
use crate::session::Session;
use crate::sources::Source;

/// A normal search takes seconds. A regex that backtracks, such as (\w+\s?)+x
/// on a tool output with a 1 MB line, takes hours; past this the source is
/// given up.
pub const DEADLINE_SECONDS: f64 = 60.0;

#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    /// No answer after this many seconds.
    TimedOut(f64),
    Broke(SourceError),
}

/// Every source in a thread of its own; the answers that came before the
/// deadline, and why the others did not come.
///
/// A source past the deadline is left running: its thread holds no lock the
/// caller needs, and the process exits after printing without waiting for it.
pub fn run(
    sources: &[Arc<dyn Source>],
    pattern: Arc<Pattern>,
    project: Option<String>,
    roles: Option<Vec<String>>,
    deadline_seconds: f64,
) -> (Vec<Session>, Vec<(String, Failure)>) {
    let (answers, answered) = mpsc::channel();
    for source in sources {
        let (source, pattern, project, roles, answers) =
            (Arc::clone(source), Arc::clone(&pattern), project.clone(), roles.clone(), answers.clone());
        std::thread::spawn(move || {
            let answer = catch_unwind(AssertUnwindSafe(|| source.search_by_role(&pattern, project.as_deref(), roles.as_deref())))
                .unwrap_or_else(|panic| Err(SourceError::new("RuntimeError", panic_message(&panic))));
            let _ = answers.send((source.name(), answer));
        });
    }
    drop(answers);

    let give_up_at = Instant::now() + seconds(deadline_seconds);
    let mut waiting: Vec<&'static str> = sources.iter().map(|source| source.name()).collect();
    let (mut sessions, mut failures) = (Vec::new(), Vec::new());
    while !waiting.is_empty() {
        let left = give_up_at.saturating_duration_since(Instant::now());
        let Ok((name, answer)) = answered.recv_timeout(left) else { break };
        waiting.retain(|waited| *waited != name);
        match answer {
            Ok(found) => sessions.extend(found),
            Err(error) => failures.push((name.to_string(), Failure::Broke(error))),
        }
    }
    for name in waiting {
        failures.push((name.to_string(), Failure::TimedOut(deadline_seconds)));
    }
    (sessions, failures)
}

/// Python waits `max(0, deadline)`; a deadline too big to add to a clock never comes.
fn seconds(deadline: f64) -> Duration {
    if deadline.is_nan() || deadline <= 0.0 {
        Duration::ZERO
    } else {
        Duration::try_from_secs_f64(deadline).unwrap_or(Duration::from_secs(u32::MAX as u64)).min(Duration::from_secs(u32::MAX as u64))
    }
}

fn panic_message(panic: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(text) = panic.downcast_ref::<&str>() {
        text.to_string()
    } else if let Some(text) = panic.downcast_ref::<String>() {
        text.clone()
    } else {
        "the search panicked".to_string()
    }
}
