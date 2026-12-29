use std::collections::BTreeMap;
use std::io::{Error, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gix::{ObjectId, Repository};
use nonempty_collections::NEVec;
use regex::Regex;

use super::{Descendant, Refusal, Snapshot, SourceError, WorkingTree, entries, path_bytes, path_from_bytes, refusals_matching, refuse};

// --- [TYPES] ---------------------------------------------------------------------------

struct Inclusion {
    prefix: PathBuf,
    depth: Option<usize>,
}

struct Rule {
    matcher: regex::bytes::Regex,
    inclusion: Option<Inclusion>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONTEXT]

impl WorkingTree {
    pub(crate) async fn dockerfile(&self, path: PathBuf, context: PathBuf, generated: BTreeMap<String, Vec<u8>>) -> Result<(Snapshot, String), SourceError> {
        let source = self.source.clone().with_files(generated).await?;
        let refusals = Arc::clone(&self.refusals);
        let (tree, text) = source
            .open(move |repository, tree| {
                let read = |name: &Path| {
                    refuse(refusals_matching(&refusals, |held, _| name.starts_with(held)).collect())?;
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
                let exceptions = rules.iter().any(|rule| rule.inclusion.is_some());
                let faults = refusals_matching(&refusals, |name, failure| {
                    context.starts_with(name)
                        || name.strip_prefix(&context).is_ok_and(|relative| {
                            let selected = kept(&rules, relative.as_os_str().as_encoded_bytes());
                            if failure.descendants.is_empty() || !selected && !exceptions {
                                return selected;
                            }
                            failure.descendants.iter().any(|entry| match entry {
                                Descendant::File(file) => kept(&rules, relative.join(path_from_bytes(file)).as_os_str().as_encoded_bytes()),
                                Descendant::Unlisted(folder) => selects_under(&rules, &relative.join(path_from_bytes(folder))),
                            })
                        })
                });
                refuse(faults.collect())?;
                let root = match repository.find_tree(tree)?.lookup_entry_by_path(&context)? {
                    _ if context.as_os_str().is_empty() => tree,
                    Some(entry) if entry.mode().is_tree() => entry.object_id(),
                    Some(_) => return Err(refused(&context, Refusal::NotDirectory)),
                    None if refusals.keys().any(|name| path_from_bytes(name).starts_with(&context)) => ObjectId::empty_tree(repository.object_hash()),
                    None => return Err(refused(&context, Refusal::Absent)),
                };
                if rules.is_empty() {
                    return Ok((root, text));
                }
                let mut selected = repository.edit_tree(ObjectId::empty_tree(repository.object_hash()))?;
                let mut files = entries(&repository, root)?.into_iter().filter(|entry| entry.mode.is_no_tree() && kept(&rules, &entry.filepath));
                files.try_for_each(|entry| selected.upsert(entry.filepath, entry.mode.kind(), entry.oid).map(drop))?;
                Ok((selected.write()?.detach(), text))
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
            entry.mode().is_blob().ok_or_else(|| refused(path, Refusal::NotFile))?;
            repository.try_find_object(entry.object_id())?.map(|object| object.detach().data).ok_or_else(|| refused(path, Refusal::Unfetched))
        })
        .transpose()
}

fn refused(path: &Path, reason: Refusal) -> SourceError { SourceError::Refused { paths: NEVec::new((path_bytes(path), reason)) } }

// --- [IGNORE_RULES]

fn kept(rules: &[Rule], relative: &[u8]) -> bool { rules.iter().rev().find(|rule| rule.matcher.is_match(relative)).is_none_or(|rule| rule.inclusion.is_some()) }

fn selects_under(rules: &[Rule], folder: &Path) -> bool {
    let directory = folder.join("");
    let name = directory.as_os_str().as_encoded_bytes();
    let depth = folder.components().count();
    rules
        .iter()
        .enumerate()
        .rev()
        .find_map(|(position, rule)| {
            if rule.matcher.is_match(name) {
                return Some(rule.inclusion.is_some());
            }
            let inclusion =
                rule.inclusion.as_ref().filter(|candidate| candidate.depth.is_none_or(|limit| depth < limit) && (folder.starts_with(&candidate.prefix) || candidate.prefix.starts_with(folder)))?;
            let prefix = inclusion.prefix.as_os_str().as_encoded_bytes();
            let excluded = rules.iter().skip(position + 1).any(|later| later.inclusion.is_none() && (later.matcher.as_str() == rule.matcher.as_str() || later.matcher.is_match(prefix)));
            (!excluded).then_some(true)
        })
        .unwrap_or(true)
}

fn ignores(path: &Path, bytes: &[u8]) -> Result<Vec<Rule>, SourceError> {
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
                (Some(suffix), _) if let Some(name) = suffix.strip_prefix('/') => format!("(?s-u:.*/)?{}", regex::escape(name)),
                (Some(suffix), _) => format!("(?s-u:.*){}", regex::escape(suffix)),
                (None, Some(prefix)) => format!("{}(?s-u:.*)", regex::escape(prefix)),
                (None, None) => tokens
                    .find_iter(pattern)
                    .map(|token| {
                        Ok(match token.as_str() {
                            "**" if token.end() == pattern.len() => "(?s-u:.*)".to_owned(),
                            "**" | "**/" => "(?s-u:.*/)?".to_owned(),
                            "*" => "(?-u:[^/]*)".to_owned(),
                            "?" => "[^/]".to_owned(),
                            "[" | "\\" => return Err(invalid(Error::new(ErrorKind::InvalidData, "incomplete escape or malformed character class"))),
                            value if let Some(class) = value.strip_prefix('[') => format!("[{}", class.replace('[', r"\[").replace("&&", r"\&\&").replace("~~", r"\~\~")),
                            value if let Some(literal) = value.strip_prefix('\\') => regex::escape(literal),
                            value => regex::escape(value),
                        })
                    })
                    .collect::<Result<String, _>>()?,
            };
            let matcher = regex::bytes::Regex::new(&format!(r"\A{expression}(?:/|\z)")).map_err(|error| invalid(Error::new(ErrorKind::InvalidData, error)))?;
            let inclusion = inclusion.map(|_| Inclusion {
                prefix: match pattern.split_once(['*', '?', '[', '\\']) {
                    None => PathBuf::from(pattern),
                    Some((prefix, _)) => prefix.rsplit_once('/').map_or_else(PathBuf::new, |(folder, _)| Path::new(folder).join("")),
                },
                depth: (!pattern.contains("**")).then(|| relative.components().count() + pattern.matches('[').count()),
            });
            Ok(Rule { matcher, inclusion })
        })
        .collect()
}
