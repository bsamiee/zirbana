use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::BufReader;

use futures::future::OptionFuture;
use gix::object::tree::EntryKind;
use oci_spec::image::{Digest, Platform};
use serde::Serialize;
use zirbana_docker::containers::Revision;
use zirbana_filesystem::locks::Lock;
use zirbana_registry::platforms;

use self::archives::pack;
use self::synchronization::{places, synchronized};
use crate::buildkit::Build;
use crate::definition::{Capture, Definition, generated_files};
use crate::dockerfile::{Files, identity};
use crate::ecosystems::recipe::{DEPENDENCIES, INSTALLATION, PUBLIC, Purpose, Reaction, Recipe, SOURCES};
use crate::ecosystems::{EcosystemError, Evaluation, in_repository, join_within};
use crate::errors::BuildError;
use crate::image::{Content, DevelopmentStage, Image};
use crate::source::{File, Snapshot, SourceError, WorkingTree, edit_tree};
use crate::variables::{Variable, VariableName, secrets};

// --- [MODULES] -------------------------------------------------------------------------

mod archives;
mod synchronization;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Development {
    pub mut(self) digest: Digest,
    pub mut(self) image: Capture,
    platform: Platform,
    installation: Option<(Digest, Contents)>,
    contents: Contents,
}

impl Development {
    pub fn archives(&self) -> impl Iterator<Item = &Digest> { iter::once(&self.digest).chain(self.installation.as_ref().map(|(digest, _)| digest)) }

    pub async fn revision(&self, archives: &Archives, build: &Build<'_>) -> Result<LockedRevision, BuildError> {
        let writing = archives.find_or_write(&self.digest, async |archive| {
            let install = async |(digest, contents): &(Digest, Contents)| archives.find_or_write(digest, async |archive| contents.write(&self.platform, None, build, archive).await).await;
            let installed = OptionFuture::from(self.installation.as_ref().map(install)).await.transpose()?;
            self.contents.write(&self.platform, installed, build, archive).await
        });
        let revision = writing.await?;
        let installation = OptionFuture::from(self.installation.as_ref().map(|(digest, _)| archives.find(digest))).await.transpose()?.flatten();
        Ok(LockedRevision { revision: archives.revision(&self.digest), _locks: [Some(revision), installation] })
    }
}

#[derive(Debug)]
pub struct LockedRevision {
    pub revision: Revision,
    _locks: [Option<Lock>; 2],
}

#[derive(Debug, Clone, Serialize)]
enum Contents {
    Packed { files: Snapshot, places: BTreeMap<String, String> },
    Built { capture: Box<Capture>, files: Files<'static> },
}

impl Contents {
    async fn write(&self, platform: &Platform, installation: Option<Lock>, build: &Build<'_>, archive: fs::File) -> Result<(), BuildError> {
        let (capture, files) = match self {
            Self::Packed { files, places } => return Ok(pack(files, places.clone(), installation, archive).await?),
            Self::Built { capture, files } => (capture, *files),
        };
        let installing = capture.context.derive(move |repository, tree| {
            let installed = installation.iter().map(|installed| Ok((INSTALLATION, Some(File { kind: EntryKind::Blob, id: repository.write_blob_stream(BufReader::new(installed.file()))?.detach() }))));
            edit_tree(repository, tree, installed.collect::<Result<Vec<_>, SourceError>>()?)
        });
        let capture = Capture { context: installing.await?, ..Capture::clone(capture) };
        capture.files(platform, files, build, tokio::fs::File::from_std(archive)).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl WorkingTree {
    pub async fn develop<E>(
        &self,
        image: &Image,
        platform: &Platform,
        reaction: Reaction,
        run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>,
        paths: impl AsyncFn(&Capture) -> Result<BTreeSet<String>, E>,
    ) -> Result<Development, E>
    where
        E: From<EcosystemError> + From<SourceError>,
    {
        let platform = platforms::normalized(platform.clone());
        let (environment, installation, contents) = match &image.content {
            Content::Application(application) => {
                let recipe = self.recipe(application, Purpose::Development(reaction), run).await?;
                self.divided::<E>(image, &application.variables, &platform, &recipe).await?
            }
            Content::Files(folder) => synchronized::<E>(self.define(image, &run).await?, BTreeMap::from([(join_within("", folder)?, PUBLIC.to_owned())]), BTreeSet::new()).await?,
            Content::Dockerfile(dockerfile) => {
                let DevelopmentStage { target, sync } = dockerfile.develop.clone().unwrap_or_default();
                let places = places(&dockerfile.folder()?, &sync)?;
                let capture = self.define(image, &run).await?;
                let capture = Capture { definition: Definition { target: target.or(capture.definition.target), ..capture.definition }, ..capture };
                let named = if places.is_empty() { BTreeSet::new() } else { paths(&capture).await? };
                synchronized::<E>(capture, places, named).await?
            }
        };
        let digest = identity(&(&platform, &environment, installation.as_ref().map(|(digest, _)| digest), &contents));
        Ok(Development { digest, image: environment, platform, installation, contents })
    }

    async fn divided<E>(&self, image: &Image, variables: &BTreeMap<VariableName, Variable>, platform: &Platform, recipe: &Recipe) -> Result<(Capture, Option<(Digest, Contents)>, Contents), E>
    where E: From<EcosystemError> + From<SourceError> {
        let mounted = secrets(variables).map(|name| (name.clone(), Variable::Secret)).collect();
        let capture = |dockerfile, variables, context| Capture::generated(image, dockerfile, recipe.native, variables, context);
        let [dependencies, sources] = self.inputs(recipe, generated_files(&image.generated)?).await?;
        let read = recipe.files.is_none().then(|| (DEPENDENCIES, dependencies.clone()));
        let environment = capture(recipe.environment(), mounted, self.compose(read.into_iter().collect()).await?);

        let whole = self.compose(vec![(DEPENDENCIES, dependencies.clone()), (SOURCES, sources.clone())]).await?;
        let built = |dockerfile, files| Contents::Built { capture: Box::new(capture(dockerfile, variables.clone(), whole.clone())), files };
        let installation = match recipe.installation() {
            None => None,
            Some((dockerfile, files)) => {
                let read = self.compose(vec![(DEPENDENCIES, dependencies), (SOURCES, self.select(&recipe.installation.inputs).await?)]).await?;
                Some((identity(&(platform, capture(dockerfile.clone(), variables.clone(), read))), built(dockerfile, files)))
            }
        };
        let contents = match recipe.revision() {
            None => Contents::Packed { files: sources, places: BTreeMap::from([(String::new(), in_repository(""))]) },
            Some((dockerfile, files)) => built(dockerfile, files),
        };
        Ok((environment, installation, contents))
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::archives::Archives;
