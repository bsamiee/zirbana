use core::cell::RefCell;
use core::iter;
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use regex_automata::hybrid::LazyStateID;
use regex_automata::hybrid::dfa::{Cache, DFA};
use regex_automata::nfa::thompson;
use regex_automata::util::syntax;
use regex_automata::{Anchored, Input};

use crate::source::refusals::SourceError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default)]
pub(super) struct Rules(Vec<Rule>);

impl Rules {
    pub(super) fn parse(file: &Path, text: &str) -> Result<Self, SourceError> {
        let lines = text.strip_prefix('\u{feff}').unwrap_or(text).lines().filter(|line| !line.starts_with('#')).map(str::trim).filter(|line| !line.is_empty());
        let rules = lines.map(|line| Rule::parse(line).map_err(|source| SourceError::Ignore { path: file.to_owned(), pattern: line.to_owned(), source }));
        rules.collect::<Result<_, _>>().map(Self)
    }

    pub(super) const fn is_empty(&self) -> bool { self.0.is_empty() }

    pub(super) fn keeps(&self, file: &Path) -> bool { self.decide(|rule| rule.matches(file)) }

    pub(super) fn keeps_below(&self, folder: &Path) -> bool {
        let folder = folder.join("");
        self.decide(|rule| rule.matches(&folder) || rule.is_exception && rule.matches_below(&folder))
    }

    fn decide(&self, applies: impl Fn(&Rule) -> bool) -> bool { self.0.iter().rev().find(|rule| applies(rule)).is_none_or(|rule| rule.is_exception) }
}

struct Rule {
    is_exception: bool,
    paths: DFA,
    states: RefCell<Cache>,
}

impl Rule {
    fn parse(line: &str) -> io::Result<Self> {
        let exception = line.strip_prefix('!').map(str::trim);
        let pattern = Path::new(exception.unwrap_or(line));
        (!pattern.as_os_str().is_empty()).ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "`!` needs a pattern"))?;
        let normalized = pattern.normalize_lexically().unwrap_or_else(|_| PathBuf::from(pattern));
        let relative = normalized.strip_prefix("/").unwrap_or(&normalized);
        let expression = relative.to_str().and_then(expression).ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "incomplete escape or malformed character class"))?;
        let (syntax, automaton) = (syntax::Config::new().utf8(false), thompson::Config::new().utf8(false));
        let paths = DFA::builder().syntax(syntax).thompson(automaton).build(&format!("(?s-u)^{expression}(?:/.*)?$")).map_err(io::Error::other)?;
        let states = RefCell::new(paths.create_cache());
        Ok(Self { is_exception: exception.is_some(), paths, states })
    }

    fn matches(&self, path: &Path) -> bool {
        let end = self.state_after(path).and_then(|state| self.paths.next_eoi_state(&mut self.states.borrow_mut(), state).ok());
        end.is_some_and(|state| state.is_match())
    }

    fn matches_below(&self, folder: &Path) -> bool { self.state_after(folder).is_some() }

    fn state_after(&self, path: &Path) -> Option<LazyStateID> {
        let (path, mut states) = (path.as_os_str().as_bytes(), self.states.borrow_mut());
        let start = self.paths.start_state_forward(&mut states, &Input::new(path).anchored(Anchored::Yes)).ok()?;
        path.iter().try_fold(start, |state, byte| self.paths.next_state(&mut states, state, *byte).ok().filter(|state| !state.is_dead()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn expression(pattern: &str) -> Option<String> {
    let characters = pattern.chars().collect::<Vec<_>>();
    match characters.as_slice() {
        ['*', '*', suffix @ ..] if !suffix.starts_with(&['/']) && !suffix.iter().any(|character| matches!(character, '*' | '?' | '[' | ']' | '\\')) =>
            Some(iter::once(".*".to_owned()).chain(suffix.iter().copied().map(literal)).collect()),
        mut rest => iter::from_fn(|| {
            (!rest.is_empty()).then(|| {
                let (part, after) = token(rest)?;
                rest = after;
                Some(part)
            })
        })
        .collect(),
    }
}

fn token(pattern: &[char]) -> Option<(String, &[char])> {
    match pattern {
        ['*', '*'] => Some((".*".to_owned(), &[])),
        ['*', '*', '/', rest @ ..] | ['*', '*', rest @ ..] => Some(("(?:.*/)?".to_owned(), rest)),
        ['*', rest @ ..] => Some(("[^/]*".to_owned(), rest)),
        ['?', rest @ ..] => Some(("(?u:[^/])".to_owned(), rest)),
        ['[', '^', rest @ ..] => class("^", rest),
        ['[', rest @ ..] => class("", rest),
        _ => character(pattern, &[]).map(|(character, rest)| (literal(character), rest)),
    }
}

fn class<'pattern>(negation: &str, mut rest: &'pattern [char]) -> Option<(String, &'pattern [char])> {
    let ranges = iter::from_fn(|| {
        let (start, after) = character(rest, &[']', '-'])?;
        let (end, after) = if let ['-', after @ ..] = after { character(after, &[']', '-'])? } else { (start, after) };
        rest = after;
        Some(format!("{}-{}", literal(start), literal(end)))
    });
    let ranges = ranges.collect::<String>();
    rest.strip_prefix(&[']']).filter(|_| !ranges.is_empty()).map(|after| (format!("(?u:[{negation}{ranges}])"), after))
}

fn character<'pattern>(pattern: &'pattern [char], reserved: &[char]) -> Option<(char, &'pattern [char])> {
    match pattern {
        [] | ['\\'] => None,
        ['\\', character, rest @ ..] => Some((*character, rest)),
        [character, rest @ ..] => (!reserved.contains(character)).then_some((*character, rest)),
    }
}

fn literal(character: char) -> String { regex::escape(&character.to_string()) }
