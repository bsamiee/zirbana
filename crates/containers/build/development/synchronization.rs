use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gix::object::tree::EntryKind;
use gix::{ObjectId, Repository};
use globset::{GlobBuilder, GlobMatcher};

use super::Contents;
use crate::ecosystems::{EcosystemError, Role, join_within};
use crate::source::{File, Snapshot, SourceError, edit_tree, find, select};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Synchronization {
    places: BTreeMap<String, String>,
    named: Vec<(PathBuf, GlobMatcher)>,
}

impl Synchronization {
    pub(super) fn new(places: BTreeMap<String, String>, paths: BTreeSet<String>) -> Result<Self, EcosystemError> {
        let named = paths.into_iter().map(|path| {
            let pattern = path.trim_start_matches('/');
            let glob = GlobBuilder::new(&pattern.replace(['{', '}'], "?")).literal_separator(true).backslash_escape(true).build();
            glob.map(|glob| (PathBuf::from(pattern), glob.compile_matcher())).map_err(EcosystemError::malformed(format!("the pattern `{path}`")))
        });
        Ok(Self { places, named: named.collect::<Result<_, _>>()? })
    }

    pub(super) async fn divide(self, context: &Snapshot) -> Result<(Snapshot, Contents), SourceError> {
        let synchronization = Arc::new(self);
        let (building, placing) = (Arc::clone(&synchronization), Arc::clone(&synchronization));
        let image = context.derive(move |repository, tree| building.image(repository, tree)).await?;
        let files = context.derive(move |repository, tree| select(repository, tree, |path| placing.root(path).is_some())).await?;
        Ok((image, Contents::Packed { files, places: synchronization.places.clone() }))
    }

    fn image(&self, repository: &Repository, tree: ObjectId) -> Result<ObjectId, SourceError> {
        let built = select(repository, tree, |path| self.is_built(path))?;
        let emptied = self.places.keys().map(|root| {
            let root = Path::new(root);
            let empty = match (find(repository, built, root)?, find(repository, tree, root)?) {
                (None, Some(File { kind: EntryKind::Tree | EntryKind::Commit, .. })) => File { kind: EntryKind::Tree, id: ObjectId::empty_tree(repository.object_hash()) },
                (None, Some(File { kind: EntryKind::Blob | EntryKind::BlobExecutable | EntryKind::Link, .. })) => File { kind: EntryKind::Blob, id: repository.write_blob(b"")?.detach() },
                (Some(_), _) | (None, None) => return Ok(None),
            };
            Ok(Some((root, Some(empty))))
        });
        let emptied = emptied.filter_map(Result::transpose).collect::<Result<Vec<_>, SourceError>>()?;
        edit_tree(repository, built, emptied)
    }

    fn is_built(&self, path: &Path) -> bool {
        self.root(path).is_none_or(|root| {
            let is_named = |(source, pattern): &(PathBuf, GlobMatcher)| !Path::new(root).starts_with(source) && path.ancestors().any(|at| pattern.is_match(at));
            Role::of(path) == Some(Role::Dependency) || self.named.iter().any(is_named)
        })
    }

    fn root(&self, path: &Path) -> Option<&str> { self.places.keys().rev().find(|root| path.starts_with(root)).map(String::as_str) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn places(context: &Path, sync: &BTreeMap<PathBuf, String>) -> Result<BTreeMap<String, String>, EcosystemError> {
    let placed = sync.iter().map(|(source, place)| {
        let source = join_within("", source)?;
        match Path::new(&source).strip_prefix(context) {
            Ok(below) => Ok((below.display().to_string(), place.clone())),
            Err(_) => Err(EcosystemError::OutsideContext { path: source.into(), context: context.to_owned() }),
        }
    });
    placed.collect()
}
