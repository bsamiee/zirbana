use core::{fmt, iter, ptr, slice};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use percent_encoding::percent_decode_str;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use url::Url;
use zirbana::decoding::read;
use zirbana_filesystem::existing;

use crate::errors::{ProjectError, inaccessible, refused};
use crate::openapi::Omission;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [FILES]

#[derive(Debug)]
pub(crate) struct Documents {
    entry: PathBuf,
    files: BTreeMap<PathBuf, Value>,
}

impl Documents {
    pub(crate) fn read(folder: &Path, entry: &Path) -> Result<Self, ProjectError> {
        const UNUSED: [&str; 3] = ["externalDocs", "info", "tags"];
        let path = &folder.join(entry);
        let entry = entry.normalize_lexically().map_err(|_| refused(path, "lies outside the folder of the app"))?;
        let (mut files, mut pending) = (BTreeMap::new(), BTreeSet::from([entry.clone()]));
        while let Some(file) = pending.pop_first() {
            let Some(document) = parse(&folder.join(&file))? else { continue };
            let named = references(&document).into_iter().filter_map(|reference| Some(locate(&file, reference).ok()?.0));
            pending.extend(named.filter(|other| *other != file && !files.contains_key(other)));
            files.insert(file, document);
        }
        let root = files.get_mut(&entry).ok_or_else(|| refused(path, "does not exist"))?;
        let stated = ["openapi", "swagger"].iter().find_map(|field| root.get(field)?.as_str());
        let is_current = stated.is_some_and(|version| version.starts_with("3."));
        is_current.ok_or_else(|| refused(path, format_args!("is no OpenAPI document of version 3{}", stated.map_or_default(|version| format!(". It states `{version}`")))))?;
        root.as_object_mut().into_iter().for_each(|fields| fields.retain(|field, _| !UNUSED.contains(&field.as_str())));
        Ok(Self { entry, files })
    }

    pub(crate) fn digest(&self) -> String {
        let documents = self.files.iter().map(|(file, document)| format!("{}{document}", file.display()));
        hex::encode(documents.fold(Sha256::new(), Digest::chain_update).finalize())
    }

    pub(super) fn root(&self) -> Node<'_> { Node { documents: self, file: &self.entry, pointer: String::new(), name: "", value: self.files.get(&self.entry).unwrap_or(&Value::Null) } }

    pub(super) fn components(&self, kind: &str) -> Vec<Node<'_>> { self.root().child("components").and_then(|components| components.child(kind)).map_or_default(|components| components.children()) }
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

#[derive(Debug, Clone)]
pub(super) struct Node<'doc> {
    pub(super) documents: &'doc Documents,
    pub(super) file: &'doc Path,
    pointer: String,
    pub(super) name: &'doc str,
    pub(super) value: &'doc Value,
}

impl<'doc> Node<'doc> {
    pub(super) fn is(&self, other: &Self) -> bool { ptr::eq(self.value, other.value) }

    pub(super) fn any(&self) -> Self { Self { value: &Value::Bool(true), ..self.clone() } }

    pub(super) fn place(&self) -> Place { Place { file: self.file.to_owned(), pointer: self.pointer.clone() } }

    pub(super) fn omit(&self, reason: impl fmt::Display) -> Omission { Omission { at: self.place(), operation: None, reason: reason.to_string() } }

    fn circular(&self) -> Omission { self.omit("refers to itself without an object or array in between, so it describes no value") }

    pub(super) fn read<T: Deserialize<'doc>>(&self) -> Result<T, Omission> { T::deserialize(self.value).map_err(|error| self.omit(format_args!("is malformed: {error}"))) }

    // --- [CHILDREN]

    pub(super) fn child(&self, key: &str) -> Option<Self> {
        match self.value {
            Value::Object(fields) => fields.get_key_value(key).map(|(key, value)| self.below(key, key, value)),
            Value::Array(items) => Some(self.below(key, self.name, items.get(key.parse::<usize>().ok()?)?)),
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => None,
        }
    }

    pub(super) fn children(&self) -> Vec<Self> {
        match self.value {
            Value::Object(fields) => fields.iter().map(|(key, value)| self.below(key, key, value)).collect(),
            Value::Array(items) => iter::zip(0_usize.., items).map(|(index, item)| self.below(&index.to_string(), self.name, item)).collect(),
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => Vec::new(),
        }
    }

    fn below(&self, token: &str, name: &'doc str, value: &'doc Value) -> Self { Self { pointer: format!("{}/{}", self.pointer, token.replace('~', "~0").replace('/', "~1")), name, value, ..*self } }

    pub(super) fn get<T: Deserialize<'doc>>(&self, key: &str) -> Result<Option<T>, Omission> { self.child(key).map(|node| node.read()).transpose() }

    pub(super) fn require<T: Deserialize<'doc>>(&self, key: &'static str) -> Result<T, Omission> { self.get(key)?.ok_or_else(|| self.omit(format_args!("lacks `{key}`"))) }

    pub(super) fn line(&self, key: &str) -> Result<Option<String>, Omission> { Ok(self.get::<&str>(key)?.and_then(line)) }

    pub(super) fn schema(&self, key: &str) -> Self { self.child(key).unwrap_or_else(|| self.any()) }

    pub(super) fn members(&self, key: &str) -> Result<Vec<Self>, Omission> { self.parts(key, Value::is_object, "expected an object") }

    pub(super) fn items(&self, key: &str) -> Result<Vec<Self>, Omission> { self.parts(key, Value::is_array, "expected a list") }

    fn parts(&self, key: &str, is_whole: fn(&Value) -> bool, expected: &str) -> Result<Vec<Self>, Omission> {
        let Some(node) = self.child(key) else { return Ok(Vec::new()) };
        is_whole(node.value).then(|| node.children()).ok_or_else(|| node.omit(format_args!("is malformed: {expected}")))
    }

    // --- [REFERENCES]

    pub(super) fn target(&self) -> Result<Option<Self>, Omission> { self.get("$ref")?.map(|reference| self.resolve(reference)).transpose() }

    pub(super) fn follow(self) -> Result<Self, Omission> {
        let (mut node, mut passed) = (self, HashSet::new());
        while let Some(next) = node.target()? {
            passed.insert(ptr::from_ref(node.value)).ok_or_else(|| node.circular())?;
            node = next;
        }
        Ok(node)
    }

    pub(super) fn resolve(&self, reference: &str) -> Result<Self, Omission> {
        let Self { documents, .. } = *self;
        let own = documents.root().get::<&str>("$self").ok().flatten().and_then(|address| reference.strip_prefix(address)).filter(|rest| rest.is_empty() || rest.starts_with('#'));
        let (file, local) = own.map_or((self.file, reference), |rest| (documents.entry.as_path(), rest));
        let (file, pointer) = locate(file, local).map_err(|reason| self.omit(reason))?;
        let root = documents.files.get_key_value(&file).filter(|_| pointer.is_empty() || pointer.starts_with('/')).map(|(file, value)| {
            let name = file.file_stem().and_then(OsStr::to_str).unwrap_or_default();
            Self { documents, file, pointer: String::new(), name, value }
        });
        let node = root.and_then(|root| pointer.split('/').skip(1).try_fold(root, |node, token| node.child(&token.replace("~1", "/").replace("~0", "~"))));
        node.ok_or_else(|| self.omit(absent(reference)))
    }

    pub(super) fn composed(&self, above: &[Self]) -> Result<Vec<Self>, Omission> {
        (!above.iter().any(|node| node.is(self))).ok_or_else(|| self.circular())?;
        let above = [above, slice::from_ref(self)].concat();
        let members = ["allOf", "anyOf", "oneOf"].map(|keyword| self.items(keyword)).into_iter().flatten_ok();
        let parts = self.target()?.into_iter().map(Ok).chain(members).map(|part| part?.composed(&above)).flatten_ok();
        iter::once(Ok(self.clone())).chain(parts).collect()
    }

    pub(super) fn extends(&self, base: &Self, passed: &mut HashSet<*const Value>) -> bool {
        let mut parts = self.items("allOf").unwrap_or_default().into_iter().map(|part| part.target().ok().flatten().unwrap_or(part));
        parts.any(|part| part.is(base) || passed.insert(ptr::from_ref(part.value)) && part.extends(base, passed))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn parse(path: &Path) -> Result<Option<Value>, ProjectError> {
    let Some(bytes) = existing(fs_err::read(path)).map_err(inaccessible(path))? else { return Ok(None) };
    let document = match path.extension() {
        Some(extension) if extension == "json" => read(&bytes).map_err(|error| refused(path, format_args!("is no JSON: {error}"))),
        Some(_) | None => serde_saphyr::from_slice_with_options(&bytes, serde_saphyr::options! { budget: None }).map_err(|error| refused(path, format_args!("is no YAML: {error}"))),
    };
    document.map(Some)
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

pub(super) fn line(text: &str) -> Option<String> { Some(text.split_whitespace().join(" ")).filter(|line| !line.is_empty()) }

fn absent(reference: &str) -> String { format!("refers to `{reference}`, which the folder of the app lacks") }

fn locate(from: &Path, reference: &str) -> Result<(PathBuf, String), String> {
    let decoded = |part: &str| percent_decode_str(part).decode_utf8().map(String::from).map_err(|_| absent(reference));
    let (file, pointer) = reference.split_once('#').unwrap_or((reference, ""));
    let file = match file {
        "" => from.to_owned(),
        file if file.starts_with("//") || Url::parse(file).is_ok() => return Err(format!("refers to `{reference}` on the network. Keep a copy in the folder of the app")),
        file => from.with_file_name(decoded(file)?).normalize_lexically().map_err(|_| absent(reference))?,
    };
    Ok((file, decoded(pointer)?))
}
