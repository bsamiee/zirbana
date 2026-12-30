use core::fmt::{self, Display, Formatter};
use core::iter;
use std::collections::BTreeMap;

use itertools::Itertools;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [WORDS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
enum Part {
    Text(String),
    Unknown(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Word(Vec<Part>);

impl Word {
    pub(super) fn text(text: String) -> Self { Self(Some(text).filter(|text| !text.is_empty()).map(Part::Text).into_iter().collect()) }

    pub(super) fn unknown(expression: String) -> Self { Self(vec![Part::Unknown(expression)]) }

    pub(crate) fn known(&self) -> Option<&str> {
        match self.0.as_slice() {
            [] => Some(""),
            [Part::Text(text)] => Some(text),
            _ => None,
        }
    }

    pub(crate) fn pattern(&self) -> String {
        let parts = self.0.iter().map(|part| match part {
            Part::Text(text) => text.as_str(),
            Part::Unknown(_) => "*",
        });
        parts.collect()
    }
}

impl Display for Word {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result { self.0.iter().format("").fmt(out) }
}

impl FromIterator<Self> for Word {
    fn from_iter<Words: IntoIterator<Item = Self>>(words: Words) -> Self {
        let parts = words.into_iter().flat_map(|Self(parts)| parts).coalesce(|left, right| match (left, right) {
            (Part::Text(left), Part::Text(right)) => Ok(Part::Text([left, right].concat())),
            pair => Err(pair),
        });
        Self(parts.collect())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    Brace,
    Line,
    Quote,
    Space,
}

impl End {
    const fn is(self, mark: char) -> bool {
        match self {
            Self::Brace => mark == '}',
            Self::Line => false,
            Self::Quote => mark == '"',
            Self::Space => mark.is_whitespace(),
        }
    }
}

// --- [SCOPES]

#[derive(Debug, Clone)]
pub(super) struct Scope {
    escape: char,
    arguments: BTreeMap<String, Word>,
    environment: BTreeMap<String, Option<Word>>,
    is_set_elsewhere: fn(&str) -> bool,
}

impl Scope {
    pub(super) const fn new(escape: char, is_set_elsewhere: fn(&str) -> bool) -> Self { Self { escape, arguments: BTreeMap::new(), environment: BTreeMap::new(), is_set_elsewhere } }

    pub(super) fn inherited(&self) -> Self {
        let is_covered = |name: &str| self.environment.contains_key(name) || (self.is_set_elsewhere)(name);
        let arguments = self.arguments.iter().filter(|(name, _)| !is_covered(name.as_str())).map(|(name, value)| (name.clone(), value.clone())).collect();
        Self { escape: self.escape, arguments, environment: self.environment.clone(), is_set_elsewhere: self.is_set_elsewhere }
    }

    pub(super) fn value(&self, name: &str) -> Option<Word> {
        match self.arguments.get(name).map(Some).or_else(|| self.environment.get(name).map(Option::as_ref)) {
            Some(value) => value.cloned(),
            None => (self.is_set_elsewhere)(name).then(|| Word::unknown(format!("${name}"))),
        }
    }

    // --- [INSTRUCTIONS]

    pub(super) fn declare(self, text: &str, assigned: &impl Fn(&str, Option<Word>) -> Option<Word>) -> Self {
        let Some((name, default, rest)) = self.assignment(text) else { return self };
        let value = assigned(name, default).map(|value| (name.to_owned(), value));
        Self { arguments: self.arguments.into_iter().chain(value).collect(), ..self }.declare(rest, assigned)
    }

    pub(super) fn export(self, text: &str) -> Self {
        let mut rest = text;
        let assigned = match (text.trim_start().strip_prefix("--unset "), self.assignment(text)) {
            (Some(names), _) => names.split_whitespace().map(|name| (name.to_owned(), None)).collect::<Vec<_>>(),
            (None, Some((name, None, value))) => vec![(name.to_owned(), Some(self.expand(value.trim_start())))],
            (None, _) => iter::from_fn(|| {
                let (name, value, left) = self.assignment(rest)?;
                rest = left;
                Some((name.to_owned(), value))
            })
            .collect(),
        };
        let arguments = self.arguments.into_iter().filter(|(name, _)| !assigned.iter().any(|(exported, _)| exported == name)).collect();
        Self { arguments, environment: self.environment.into_iter().chain(assigned).collect(), ..self }
    }

    fn assignment<'text>(&self, text: &'text str) -> Option<(&'text str, Option<Word>, &'text str)> {
        let text = text.trim_start();
        let (name, rest) = text.split_at(text.find(|mark: char| mark == '=' || mark.is_whitespace()).unwrap_or(text.len()));
        let (value, rest) = match rest.strip_prefix('=') {
            Some(value) => {
                let (value, rest) = self.word(value, End::Space);
                (Some(value), rest)
            }
            None => (None, rest),
        };
        (!name.is_empty()).then_some((name, value, rest))
    }

    // --- [EXPANSION]

    pub(super) fn expand(&self, text: &str) -> Word { self.word(text, End::Line).0 }

    fn word<'text>(&self, text: &'text str, end: End) -> (Word, &'text str) {
        let mut rest = text;
        let parts = iter::from_fn(|| {
            let (part, left) = self.part(rest, end)?;
            rest = left;
            Some(part)
        });
        let word = parts.collect();
        (word, rest)
    }

    fn part<'text>(&self, text: &'text str, end: End) -> Option<(Word, &'text str)> {
        let mut marks = text.chars();
        let mark = marks.next().filter(|&mark| !end.is(mark))?;
        let rest = marks.as_str();
        Some(match mark {
            '$' => self.variable(rest),
            '"' => {
                let (word, rest) = self.word(rest, End::Quote);
                (word, rest.strip_prefix('"').unwrap_or(rest))
            }
            '\'' if end != End::Quote => {
                let (quoted, rest) = rest.split_once('\'').unwrap_or((rest, ""));
                (Word::text(quoted.to_owned()), rest)
            }
            mark if mark == self.escape => match marks.next().filter(|next| end != End::Quote || ['"', '$', self.escape].contains(next)) {
                Some(escaped) => (Word::text(escaped.to_string()), marks.as_str()),
                None => (Word::text(mark.to_string()), rest),
            },
            mark => (Word::text(mark.to_string()), rest),
        })
    }

    fn variable<'text>(&self, text: &'text str) -> (Word, &'text str) {
        let Some(braced) = text.strip_prefix('{') else {
            return match named(text) {
                ("", rest) => (Word::text("$".to_owned()), rest),
                (name, rest) => (self.value(name).unwrap_or_default(), rest),
            };
        };
        let (name, modifier) = named(braced);
        let (replaces_empty, modifier) = modifier.strip_prefix(':').map_or((false, modifier), |modifier| (true, modifier));
        let mut marks = modifier.chars();
        let operator = marks.next();
        let (operand, rest) = match operator {
            Some('}') | None => (Word::default(), marks.as_str()),
            Some(_) => {
                let (operand, rest) = self.word(marks.as_str(), End::Brace);
                (operand, rest.strip_prefix('}').unwrap_or(rest))
            }
        };
        let value = self.value(name);
        let is_absent = match value.as_ref().map(|Word(parts)| parts.as_slice()) {
            None => Some(true),
            Some([]) => Some(replaces_empty),
            Some(parts) => parts.iter().any(|part| matches!(part, Part::Text(_))).then_some(false),
        };
        let expanded = match (operator, is_absent) {
            (Some('}' | '?'), _) | (Some('-'), Some(false)) => value.unwrap_or_default(),
            (Some('-'), Some(true)) | (Some('+'), Some(false)) => operand,
            (Some('+'), Some(true)) => Word::default(),
            _ => Word::unknown(format!("${}", text.strip_suffix(rest).unwrap_or(text))),
        };
        (expanded, rest)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn is_platform(name: &str) -> bool {
    let is_part = |part: &str| matches!(part, "PLATFORM" | "OS" | "OSVERSION" | "ARCH" | "VARIANT");
    name == "TARGETSTAGE" || ["BUILD", "TARGET"].iter().filter_map(|side| name.strip_prefix(side)).any(is_part)
}

fn named(text: &str) -> (&str, &str) {
    let length = match text.chars().next() {
        Some('0'..='9') => text.find(|mark: char| !mark.is_ascii_digit()),
        Some('!' | '#' | '$' | '*' | '-' | '?' | '@') => Some(1),
        _ => text.find(|mark: char| mark != '_' && !mark.is_alphanumeric()),
    };
    text.split_at(length.unwrap_or(text.len()))
}
