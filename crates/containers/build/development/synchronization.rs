use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use gix::ObjectId;
use gix::object::tree::EntryKind;
use globset::{GlobBuilder, GlobMatcher};
use oci_spec::image::Digest;

use super::Contents;
use crate::definition::Capture;
use crate::ecosystems::{EcosystemError, FileRole, join_within};
use crate::source::{File, SourceError, edit_tree, find, select};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn synchronized<E: From<EcosystemError> + From<SourceError>>(
    capture: Capture,
    places: BTreeMap<String, String>,
    read: BTreeSet<String>,
) -> Result<(Capture, Option<(Digest, Contents)>, Contents), E> {
    let named = read.into_iter().map(|path| {
        let pattern = path.trim_start_matches('/');
        let glob = GlobBuilder::new(&pattern.replace(['{', '}'], "?")).literal_separator(true).backslash_escape(true).build();
        glob.map(|glob| (PathBuf::from(pattern), glob.compile_matcher())).map_err(EcosystemError::malformed(format!("the pattern `{path}`")))
    });
    let named = named.collect::<Result<Vec<_>, _>>()?;
    let dividing = capture.context.open(move |repository, tree| {
        let root = |path: &Path| places.keys().rev().find(|root| path.starts_with(root));
        let is_built = |path: &Path| {
            root(path).is_none_or(|root| {
                let is_named = |(source, pattern): &(PathBuf, GlobMatcher)| !Path::new(root).starts_with(source) && path.ancestors().any(|at| pattern.is_match(at));
                FileRole::of(path) == Some(FileRole::Dependency) || named.iter().any(is_named)
            })
        };
        let (built, files) = (select(&repository, tree, is_built)?, select(&repository, tree, |path| root(path).is_some())?);
        let emptied = places.keys().map(|root| {
            let empty = match (find(&repository, built, Path::new(root))?, find(&repository, tree, Path::new(root))?) {
                (None, Some(File { kind: EntryKind::Tree | EntryKind::Commit, .. })) => File { kind: EntryKind::Tree, id: ObjectId::empty_tree(repository.object_hash()) },
                (None, Some(_)) => File { kind: EntryKind::Blob, id: repository.write_blob(b"")?.detach() },
                (Some(_), _) | (None, None) => return Ok(None),
            };
            Ok(Some((root, Some(empty))))
        });
        let emptied = emptied.filter_map(Result::transpose).collect::<Result<Vec<_>, SourceError>>()?;
        Ok((edit_tree(&repository, built, emptied)?, files, places))
    });
    let (built, files, places) = dividing.await?;
    let [context, files] = [built, files].map(|tree| capture.context.at(tree));
    Ok((Capture { context, ..capture }, None, Contents::Packed { files, places }))
}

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
