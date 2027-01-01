use core::iter;

use crate::signals::Severity;

// --- [VALUES] --------------------------------------------------------------------------

const TRACEBACK: &str = "Traceback (most recent call last):";
const PYTHON_FRAME: &str = "File \"";
const PANICKED: &str = " panicked at ";
const ADDED: [&str; 4] = ["Caused by:", "note: ", "stack backtrace:", "Node.js v"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct StackTrace<'text> {
    pub(super) kind: Option<&'text str>,
    pub(super) message: Option<String>,
    pub(super) frame: Option<&'text str>,
}

impl<'text> StackTrace<'text> {
    pub(super) fn read(text: &'text str) -> Option<Self> {
        let lines = text.lines().map(|line| line.trim_start().strip_prefix("| ").unwrap_or(line)).collect::<Vec<_>>();
        Self::of_traceback(&lines).or_else(|| Self::of_panic(&lines)).or_else(|| Self::of_error(&lines))
    }

    fn of_traceback(lines: &[&'text str]) -> Option<Self> {
        let frames = || lines.iter().map(|line| line.trim()).filter(|line| line.starts_with(PYTHON_FRAME));
        let frame = frames().rfind(|frame| is_own(frame)).or_else(|| frames().next_back())?;
        let start = lines.iter().rposition(|line| line.ends_with(TRACEBACK)).map_or(0, |header| header + 1);
        let mut report = lines.iter().skip(start).skip_while(|line| line.is_empty() || is_indented(line)).take_while(|line| !line.is_empty() && !line.trim_start().starts_with('+'));
        let (kind, message) = report.next().map_or((None, ""), |line| line.split_once(": ").map_or((Some(*line), ""), |(kind, message)| (Some(kind), message)));
        Some(Self { kind, message: joined(message, report), frame: Some(frame) })
    }

    fn of_panic(lines: &[&'text str]) -> Option<Self> {
        let (start, place) = lines.iter().enumerate().find_map(|(index, line)| Some((index, line.split_once(PANICKED)?.1.strip_suffix(':')?)))?;
        let mut message = lines.iter().skip(start + 1).take_while(|line| !line.is_empty() && !ADDED.iter().any(|added| line.starts_with(added)));
        let frame = lines.iter().filter(|line| is_frame(line)).map(|line| line.trim()).find(|frame| is_own(frame)).unwrap_or(place);
        Some(Self { kind: Some("panic"), message: joined(message.next().copied().unwrap_or_default(), message), frame: Some(frame) })
    }

    fn of_error(lines: &[&'text str]) -> Option<Self> {
        let (above, traced) = lines.split_at(lines.iter().position(|line| is_frame(line))?);
        let frames = || traced.iter().filter(|line| is_frame(line)).map(|line| line.trim());
        let frame = frames().find(|frame| is_own(frame)).or_else(|| frames().next());
        let above = above.rsplit(|line| is_marker(line)).next().unwrap_or_default();
        let heading = |read: fn(&str) -> Option<(&str, &str)>| above.iter().enumerate().find_map(|(index, line)| read(line).map(|(kind, message)| (index, Some(kind), message)));
        let first_line = || above.iter().enumerate().find(|(_, line)| !line.trim().is_empty()).map(|(index, line)| (index, None, *line));
        let (index, kind, message) = heading(suffixed).or_else(|| heading(prefixed)).or_else(first_line).unwrap_or_default();
        Some(Self { kind, message: joined(message, above.iter().skip(index + 1)), frame })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn goes_on(severity: i32, text: &str, next: &str) -> bool {
    const CHAINED: [&str; 2] = ["During handling of the above exception, another exception occurred:", "The above exception was the direct cause of the following exception:"];
    let start = next.trim_start();
    let is_awaited = || {
        let outer = text.lines().rfind(|line| !line.is_empty() && !is_indented(line));
        let last = text.lines().rfind(|line| !line.trim().is_empty()).unwrap_or_default();
        outer.map_or_else(|| text.trim_start().starts_with(PYTHON_FRAME), |outer| outer.ends_with(TRACEBACK) || CHAINED.contains(&outer))
            || is_marker(last)
            || last.contains(PANICKED) && last.ends_with(':')
    };
    if start.ends_with(TRACEBACK) && !start.starts_with('|') {
        is_awaited() || severity >= Severity::Warn as i32 && !text.contains(TRACEBACK)
    } else {
        is_indented(next) || start.chars().all(|character| "}]),;".contains(character)) || CHAINED.contains(&start) || ADDED.iter().any(|added| start.starts_with(added)) || is_awaited()
    }
}

fn is_indented(line: &str) -> bool { line.starts_with(char::is_whitespace) }
fn is_frame(line: &str) -> bool { is_indented(line) && line.trim_start().starts_with("at ") }
fn is_marker(line: &str) -> bool { line.contains('^') && line.chars().all(|character| character == '^' || character.is_whitespace()) }

fn is_own(frame: &str) -> bool {
    const LIBRARIES: [&str; 11] =
        ["node_modules/", "node:internal/", "(node:", "(<anonymous>)", "site-packages/", "dist-packages/", "/lib/python3", "/rustc/", "/registry/src/", "at System.", "at Microsoft."];
    !LIBRARIES.iter().any(|library| frame.contains(library))
}

fn suffixed(line: &str) -> Option<(&str, &str)> {
    let ends = ["Error", "Exception"].into_iter().flat_map(|name| line.match_indices(name).map(|(at, name)| at + name.len()));
    let names =
        ends.filter_map(|end| line.split_at_checked(end)).filter(|(_, rest)| rest.is_empty() || [":", " [", " ("].iter().any(|next| rest.starts_with(next))).min_by_key(|(before, _)| before.len());
    names.map(|(before, rest)| (before.rsplit(char::is_whitespace).next().unwrap_or(before), rest.split_once(": ").map_or("", |(_, message)| message)))
}

fn prefixed(line: &str) -> Option<(&str, &str)> { line.split_once(": ").filter(|(kind, _)| !kind.contains(char::is_whitespace) && kind.parse::<Severity>().is_err()) }

fn joined<'lines, 'text: 'lines>(first: &'text str, rest: impl Iterator<Item = &'lines &'text str>) -> Option<String> {
    let message = iter::once(first).chain(rest.copied()).collect::<Vec<_>>().join("\n").trim().to_owned();
    (!message.is_empty()).then_some(message)
}
