use core::{fmt, ptr};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use percent_encoding::percent_decode_str;
use serde_json::Value;
use sha2::{Digest, Sha256};
use url::Url;
use zirbana::decoding::read;

use crate::openapi::{Omission, Reason};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [FILES]

#[derive(Debug, Clone)]
pub struct Documents {
    entry: PathBuf,
    files: BTreeMap<PathBuf, Option<Value>>,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DocumentError {
    #[error("`{}` does not exist", file.display())]
    Absent { file: PathBuf },
    #[error("`{}` lies outside the folder of the app", file.display())]
    Outside { file: PathBuf },
    #[error("`{}` is no JSON", file.display())]
    Json { file: PathBuf, source: serde_path_to_error::Error<serde_json::Error> },
    #[error("`{}` is no YAML", file.display())]
    Yaml { file: PathBuf, source: Box<serde_saphyr::Error> },
    #[error("`{}` is no OpenAPI document of version 3{}", file.display(), version.as_ref().map_or_default(|version| format!(". It states `{version}`")))]
    Version { file: PathBuf, version: Option<String> },
}

impl Documents {
    pub fn read<E: From<DocumentError>>(entry: &Path, mut supply: impl FnMut(&Path) -> Result<Option<Vec<u8>>, E>) -> Result<Self, E> {
        let entry = entry.normalize_lexically().map_err(|_| DocumentError::Outside { file: entry.to_owned() })?;
        let (mut files, mut pending) = (BTreeMap::new(), BTreeSet::from([entry.clone()]));
        while let Some(file) = pending.pop_first() {
            let document = supply(&file)?.map(|bytes| parse(&file, &bytes)).transpose()?;
            let named = document.iter().flat_map(references).filter_map(|reference| Some(locate(&file, reference).ok()?.0));
            pending.extend(named.filter(|other| *other != file && !files.contains_key(other)));
            files.insert(file, document);
        }
        let documents = Self { entry, files };
        let root = documents.files.get(&documents.entry).and_then(Option::as_ref).ok_or_else(|| DocumentError::Absent { file: documents.entry.clone() })?;
        match root.get("openapi").and_then(Value::as_str) {
            Some(version) if version.starts_with("3.") => Ok(documents),
            version => Err(DocumentError::Version { version: version.or_else(|| root.get("swagger")?.as_str()).map(str::to_owned), file: documents.entry }.into()),
        }
    }

    #[must_use]
    pub fn digest(&self) -> String {
        const UNUSED: [&str; 3] = ["externalDocs", "info", "tags"];
        let digest = self.files.iter().filter_map(|(file, document)| Some((file, document.as_ref()?))).fold(Sha256::new(), |digest, (file, document)| {
            let content = match document {
                Value::Object(fields) if *file == self.entry => fields.iter().filter(|(field, _)| !UNUSED.contains(&field.as_str())).map(|(field, value)| (field.as_str(), value)).collect(),
                document => vec![("", document)],
            };
            content.into_iter().fold(digest.chain_update(file.as_os_str().as_encoded_bytes()), |digest, (field, value)| digest.chain_update(field).chain_update(value.to_string()))
        });
        hex::encode(digest.finalize())
    }

    pub(super) fn root(&self) -> Node<'_> {
        static ABSENT: Value = Value::Null;
        let value = self.files.get(&self.entry).and_then(Option::as_ref).unwrap_or(&ABSENT);
        Node { file: &self.entry, tokens: Vec::new(), value }
    }

    pub(super) fn schemas(&self) -> impl Iterator<Item = (&str, Node<'_>)> {
        let schemas = self.root().child("components").and_then(|components| components.child("schemas"));
        schemas.into_iter().flat_map(|schemas| schemas.fields().collect::<Vec<_>>())
    }

    pub(super) fn extends<'doc>(&'doc self, schema: &Node<'doc>, base: &Node<'doc>) -> bool {
        let extended = |node: &Node<'doc>| node.items("allOf").unwrap_or_default().into_iter().map(move |part| self.target(&part).ok().flatten().unwrap_or(part));
        let (mut passed, mut pending) = (Vec::<Node<'doc>>::new(), extended(schema).collect::<Vec<_>>());
        while let Some(part) = pending.pop() {
            if !passed.iter().any(|earlier| earlier.is(&part)) {
                pending.extend(extended(&part));
                passed.push(part);
            }
        }
        passed.iter().any(|part| part.is(base))
    }

    pub(super) fn target<'doc>(&'doc self, node: &Node<'doc>) -> Result<Option<Node<'doc>>, Omission> { node.text("$ref")?.map(|reference| self.resolve(node, reference)).transpose() }

    pub(super) fn follow<'doc>(&'doc self, node: Node<'doc>) -> Result<Node<'doc>, Omission> {
        let mut passed = vec![node];
        while let Some(next) = passed.last().map_or(Ok(None), |last| self.target(last))? {
            let is_passed = passed.iter().any(|earlier| earlier.is(&next));
            (!is_passed).ok_or_else(|| next.omit(Reason::Circular))?;
            passed.push(next);
        }
        Ok(passed.swap_remove(passed.len() - 1))
    }

    pub(super) fn resolve<'doc>(&'doc self, from: &Node<'doc>, reference: &str) -> Result<Node<'doc>, Omission> {
        let own = self.root().value.get("$self").and_then(Value::as_str).and_then(|address| reference.strip_prefix(address)).filter(|rest| rest.is_empty() || rest.starts_with('#'));
        let located = match own {
            Some(rest) => locate(&self.entry, rest),
            None => locate(from.file, reference),
        };
        let (file, pointer) = located.map_err(|reason| from.omit(reason))?;
        let absent = || from.omit(Reason::Reference(reference.to_owned()));
        let (file, document) = self.files.get_key_value(&file).ok_or_else(absent)?;
        let root = Node { file, tokens: Vec::new(), value: document.as_ref().ok_or_else(absent)? };
        match pointer.split_once('/') {
            None if pointer.is_empty() => Ok(root),
            Some(("", tokens)) => tokens.split('/').try_fold(root, |node, token| node.child(&token.replace("~1", "/").replace("~0", "~"))).ok_or_else(absent),
            Some(_) | None => Err(absent()),
        }
    }
}

// --- [PLACES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Place {
    pub file: PathBuf,
    pub pointer: String,
}

impl fmt::Display for Place {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "{}#{}", self.file.display(), self.pointer) }
}

#[derive(Debug, Clone, Copy)]
enum Token<'doc> {
    Key(&'doc str),
    Index(usize),
}

#[derive(Debug, Clone)]
pub(super) struct Node<'doc> {
    file: &'doc Path,
    tokens: Vec<Token<'doc>>,
    pub(super) value: &'doc Value,
}

impl<'doc> Node<'doc> {
    pub(super) fn is(&self, other: &Self) -> bool { ptr::eq(self.value, other.value) }

    pub(super) fn omit(&self, reason: Reason) -> Omission { Omission { at: self.place(), operation: None, reason } }

    pub(super) fn any(&self) -> Self {
        static ANY: Value = Value::Bool(true);
        Self { value: &ANY, ..self.clone() }
    }

    pub(super) fn place(&self) -> Place {
        let pointer = self.tokens.iter().map(|token| match token {
            Token::Key(key) => format!("/{}", key.replace('~', "~0").replace('/', "~1")),
            Token::Index(index) => format!("/{index}"),
        });
        Place { file: self.file.to_owned(), pointer: pointer.collect() }
    }

    pub(super) fn name(&self) -> &'doc str {
        let key = self.tokens.iter().rev().find_map(|token| if let Token::Key(key) = token { Some(*key) } else { None });
        key.or_else(|| self.file.file_stem()?.to_str()).unwrap_or_default()
    }

    // --- [CHILDREN]

    pub(super) fn child(&self, key: &str) -> Option<Self> {
        match self.value {
            Value::Object(fields) => fields.get_key_value(key).map(|(key, value)| self.below(Token::Key(key), value)),
            Value::Array(items) => key.parse().ok().and_then(|index| Some(self.below(Token::Index(index), items.get(index)?))),
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => None,
        }
    }

    pub(super) fn fields(&self) -> impl Iterator<Item = (&'doc str, Self)> + use<'doc> {
        let node = self.clone();
        self.value.as_object().into_iter().flatten().map(move |(key, value)| (key.as_str(), node.below(Token::Key(key), value)))
    }

    pub(super) fn members(&self, key: &str) -> Result<Vec<(&'doc str, Self)>, Omission> {
        self.read(key, "an object", |node| node.value.is_object().then(|| node.fields().collect())).map(Option::unwrap_or_default)
    }

    pub(super) fn items(&self, key: &str) -> Result<Vec<Self>, Omission> {
        let items = |node: &Self| Some(node.value.as_array()?.iter().enumerate().map(|(index, item)| node.below(Token::Index(index), item)).collect());
        self.read(key, "a list", items).map(Option::unwrap_or_default)
    }

    pub(super) fn schema(&self, key: &str) -> Self { self.child(key).unwrap_or_else(|| self.any()) }

    pub(super) fn stated(&self, key: &'static str) -> Result<&'doc str, Omission> { self.text(key)?.ok_or_else(|| self.omit(Reason::Incomplete(key))) }

    pub(super) fn text(&self, key: &str) -> Result<Option<&'doc str>, Omission> { self.read(key, "text", |node| node.value.as_str()) }

    pub(super) fn flag(&self, key: &str) -> Result<Option<bool>, Omission> { self.read(key, "`true` or `false`", |node| node.value.as_bool()) }

    fn read<T>(&self, key: &str, expected: &'static str, read: impl FnOnce(&Self) -> Option<T>) -> Result<Option<T>, Omission> {
        self.child(key).map(|node| read(&node).ok_or_else(|| node.omit(Reason::Malformed(expected)))).transpose()
    }

    fn below(&self, token: Token<'doc>, value: &'doc Value) -> Self {
        let Self { file, tokens, .. } = self;
        Self { file, tokens: [tokens.as_slice(), &[token]].concat(), value }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn parse(file: &Path, bytes: &[u8]) -> Result<Value, DocumentError> {
    match file.extension() {
        Some(extension) if extension == "json" => read(bytes).map_err(|source| DocumentError::Json { file: file.to_owned(), source }),
        Some(_) | None => serde_saphyr::from_slice_with_options(bytes, serde_saphyr::options! { budget: None }).map_err(|source| DocumentError::Yaml { file: file.to_owned(), source: source.into() }),
    }
}

fn references(document: &Value) -> Vec<&str> {
    match document {
        Value::Object(fields) => fields
            .iter()
            .flat_map(|(key, value)| match (key.as_str(), value) {
                ("$ref", Value::String(reference)) => vec![reference.as_str()],
                ("mapping", Value::Object(schemas)) => schemas.values().filter_map(Value::as_str).filter(|schema| schema.contains(['#', '/'])).collect(),
                (_, value) => references(value),
            })
            .collect(),
        Value::Array(items) => items.iter().flat_map(references).collect(),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => Vec::new(),
    }
}

fn locate(from: &Path, reference: &str) -> Result<(PathBuf, String), Reason> {
    let decoded = |part: &str| percent_decode_str(part).decode_utf8().map(Cow::into_owned).map_err(|_| Reason::Reference(reference.to_owned()));
    let (file, pointer) = reference.split_once('#').unwrap_or((reference, ""));
    let file = match file {
        "" => from.to_owned(),
        file if file.starts_with("//") || Url::parse(file).is_ok() => return Err(Reason::Remote(reference.to_owned())),
        file => from.with_file_name(decoded(file)?).normalize_lexically().map_err(|_| Reason::Reference(reference.to_owned()))?,
    };
    Ok((file, decoded(pointer)?))
}
