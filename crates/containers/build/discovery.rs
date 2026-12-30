use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use itertools::Either;
use nonempty_collections::NEVec;
use tokio::task::spawn_blocking;

use crate::ecosystems::{EcosystemError, Runnable, owning_manifest, reader, within};
use crate::image::{Content, Dockerfile};
use crate::source::{SourceError, WorkingTree};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub content: Content,
    pub entry: Option<NEVec<String>>,
}

impl From<Runnable> for Candidate {
    fn from(Runnable { application, entry }: Runnable) -> Self { Self { content: Content::Application(application), entry } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl WorkingTree {
    pub async fn discover(&self, selected: Option<&Path>) -> Result<Vec<(PathBuf, Result<Candidate, EcosystemError>)>, SourceError> {
        let (working, files) = (self.clone(), Arc::clone(self.manifests().await?));
        let selected = selected.map(|path| within(path).unwrap_or_else(|| path.to_owned()));
        let reading = spawn_blocking(move || files.keys().filter_map(|path| Some((PathBuf::from(path), candidate(&working, &files, path, selected.as_deref())?))).collect());
        Ok(reading.await.map_err(io::Error::from)?)
    }
}

fn candidate(working: &WorkingTree, files: &BTreeMap<String, Vec<u8>>, path: &str, selected: Option<&Path>) -> Option<Result<Candidate, EcosystemError>> {
    let place = Path::new(path);
    let (folder, name) = (place.parent()?, place.file_name()?.to_str()?);
    let found = match name {
        "Dockerfile" => Either::Left(Content::Dockerfile(Dockerfile { path: place.to_owned(), .. })),
        "index.html" if selected.is_some() && !folder.as_os_str().is_empty() => Either::Left(Content::Files { folder: folder.to_owned(), from: None }),
        _ => Either::Right(reader(place)?),
    };
    let is_named = selected == Some(place);
    let is_selected = is_named || selected.map_or_else(|| !folder.iter().any(|part| part == "node_modules" || part == ".venv"), |selected| selected == folder);
    let beside = |name: &str| folder.join(name).to_str().is_some_and(|file| files.contains_key(file));
    let is_superseded = !is_named && (name != "Dockerfile" && beside("Dockerfile") || owning_manifest(name).is_some_and(beside));
    (is_selected && !is_superseded).then_some(())?;
    match (working.refusal(place), found) {
        (Some(reason), _) => Some(Err(EcosystemError::malformed(path)(reason))),
        (None, Either::Left(content)) => Some(Ok(Candidate { content, entry: None })),
        (None, Either::Right(read)) => read(path, files).map(|runnable| runnable.map(Candidate::from)).transpose(),
    }
}
