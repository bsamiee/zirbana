use std::collections::BTreeMap;
use std::io::{Error, ErrorKind};
use std::path::{Path, PathBuf};

use gix::bstr::ByteSlice;
use gix::object::tree::EntryKind;
use gix::{ObjectId, Repository};
use nonempty_collections::NEVec;
use regex::Regex;

use super::{Refusal, Snapshot, SourceError, WorkingTree, entries, path_bytes, path_from_bytes, refuse};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl WorkingTree {
    pub(crate) async fn dockerfile(&self, path: PathBuf, context: PathBuf, generated: BTreeMap<String, Vec<u8>>) -> Result<(Snapshot, String), SourceError> {
        let source = self.source.clone().with_files(generated).await?;
        let refusals = self.refusals.clone();
        let (tree, text) = source
            .open(move |repository, tree| {
                let read = |name: &Path| {
                    refuse(refusals.iter().filter(|(held, _)| name.starts_with(path_from_bytes(held))).cloned().collect())?;
                    file(&repository, tree, name)
                };
                let adjacent = path.with_added_extension("dockerignore");
                let dockerfile = read(&path)?.ok_or_else(|| refused(&path, Refusal::Absent))?;
                let text = String::from_utf8(dockerfile).map_err(|error| SourceError::Text { path, source: error.utf8_error() })?;
                let rules = match read(&adjacent)? {
                    Some(patterns) => ignores(&adjacent, &patterns),
                    None => {
                        let fallback = context.join(".dockerignore");
                        ignores(&fallback, &read(&fallback)?.unwrap_or_default())
                    }
                }?;
                let kept = |relative: &[u8]| {
                    let name = relative.to_str_lossy();
                    rules.iter().rev().find(|(pattern, _)| pattern.is_match(&name)).is_none_or(|(_, keep)| *keep)
                };
                let faults = refusals.into_iter().filter(|(held, _)| {
                    let name = path_from_bytes(held);
                    context.starts_with(name) || name.strip_prefix(&context).is_ok_and(|relative| kept(relative.as_os_str().as_encoded_bytes()))
                });
                refuse(faults.collect())?;
                let root = if context.as_os_str().is_empty() {
                    tree
                } else {
                    let entry = repository.find_tree(tree)?.lookup_entry_by_path(&context)?.ok_or_else(|| refused(&context, Refusal::Absent))?;
                    entry.mode().is_tree().then(|| entry.object_id()).ok_or_else(|| refused(&context, Refusal::NotDirectory))?
                };
                let selected = if rules.is_empty() {
                    root
                } else {
                    let mut selected = repository.edit_tree(ObjectId::empty_tree(repository.object_hash()))?;
                    entries(&repository, root)?
                        .into_iter()
                        .filter(|entry| !entry.mode.is_tree() && kept(&entry.filepath))
                        .try_for_each(|entry| selected.upsert(entry.filepath, entry.mode.kind(), entry.oid).map(drop))?;
                    selected.write()?.detach()
                };
                Ok((selected, text))
            })
            .await?;
        Ok((Snapshot { tree, ..source }, text))
    }
}

fn file(repository: &Repository, tree: ObjectId, path: &Path) -> Result<Option<Vec<u8>>, SourceError> {
    repository
        .find_tree(tree)?
        .lookup_entry_by_path(path)?
        .map(|entry| {
            matches!(entry.mode().kind(), EntryKind::Blob | EntryKind::BlobExecutable).ok_or_else(|| refused(path, Refusal::NotFile))?;
            repository.try_find_object(entry.object_id())?.map(|object| object.detach().data).ok_or_else(|| refused(path, Refusal::Unfetched))
        })
        .transpose()
}

fn refused(path: &Path, reason: Refusal) -> SourceError { SourceError::Refused { paths: NEVec::new((path_bytes(path), reason)) } }

fn ignores(path: &Path, bytes: &[u8]) -> Result<Vec<(Regex, bool)>, SourceError> {
    let text = str::from_utf8(bytes).map_err(|source| SourceError::Text { path: path.to_owned(), source })?;
    let tokens = Regex::new(r"\\.|\*\*/?|\[\^?(?:(?:\\.|[^\]\\-])(?:-(?:\\.|[^\]\\-]))?)+\]|.").map_err(Error::other)?;
    let lines = text.strip_prefix('\u{feff}').unwrap_or(text).lines().filter(|line| !line.starts_with('#')).map(str::trim).filter(|line| !line.is_empty());
    lines
        .map(|line| {
            let invalid = |source| SourceError::Ignore { path: path.to_owned(), pattern: line.to_owned(), source };
            let inclusion = line.strip_prefix('!');
            let stated = Path::new(inclusion.map_or(line, str::trim));
            (!stated.as_os_str().is_empty()).ok_or_else(|| invalid(Error::new(ErrorKind::InvalidData, "`!` needs a pattern")))?;
            let normalized = stated.normalize_lexically().unwrap_or_else(|_| stated.to_owned());
            let relative = normalized.strip_prefix("/").or_else(|_| normalized.strip_prefix(".")).unwrap_or(&normalized);
            let pattern = relative.to_str().filter(|pattern| !pattern.is_empty()).unwrap_or(".");
            let fixed = |part: &&str| !part.contains(['*', '?', '[', ']', '\\']);
            let expression = match (pattern.strip_prefix("**").filter(fixed), pattern.strip_suffix("**").filter(fixed)) {
                (Some(suffix), _) if let Some(name) = suffix.strip_prefix('/') => format!("(?s:.*/)?{}", regex::escape(name)),
                (Some(suffix), _) => format!("(?s:.*){}", regex::escape(suffix)),
                (None, Some(prefix)) => format!("{}(?s:.*)", regex::escape(prefix)),
                (None, None) => tokens
                    .find_iter(pattern)
                    .map(|token| {
                        Ok(match token.as_str() {
                            "**" if token.end() == pattern.len() => ".*".to_owned(),
                            "**" | "**/" => "(?:.*/)?".to_owned(),
                            "*" => "[^/]*".to_owned(),
                            "?" => "[^/]".to_owned(),
                            "[" | "\\" => return Err(invalid(Error::new(ErrorKind::InvalidData, "incomplete escape or malformed character class"))),
                            value if let Some(class) = value.strip_prefix('[') => format!("[{}", class.replace('[', r"\[").replace("&&", r"\&\&").replace("~~", r"\~\~")),
                            value if let Some(literal) = value.strip_prefix('\\') => regex::escape(literal),
                            value => regex::escape(value),
                        })
                    })
                    .collect::<Result<String, _>>()?,
            };
            Regex::new(&format!(r"(?s)\A{expression}(?:/|\z)")).map(|matcher| (matcher, inclusion.is_some())).map_err(|error| invalid(Error::new(ErrorKind::InvalidData, error)))
        })
        .collect()
}
