// --- [MODULES] -------------------------------------------------------------------------

mod archives;
mod synchronization;

use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use gix::object::tree::EntryKind;
use oci_spec::image::{Digest, Platform};
use serde::Serialize;
use zirbana_docker::containers::Revision;
use zirbana_filesystem::locks::Lock;
use zirbana_registry::platforms;

use self::archives::{pack, reader};
use self::synchronization::{Synchronization, places};
use crate::buildkit::Build;
use crate::definition::{Capture, Definition, generated_files};
use crate::dockerfile::{Files, identity};
use crate::ecosystems::recipe::{DEPENDENCIES, INSTALLATION, PUBLIC, Purpose, Reaction, Recipe, SOURCES};
use crate::ecosystems::{EcosystemError, Evaluation, in_repository, join_within};
use crate::errors::BuildError;
use crate::image::{Content, DevelopmentStage, Image};
use crate::source::{File, Snapshot, SourceError, WorkingTree, edit_tree};
use crate::variables::{Variable, VariableName, secrets};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Development {
    digest: Digest,
    platform: Platform,
    image: Capture,
    installation: Option<Installation>,
    contents: Contents,
}

#[derive(Debug, Clone)]
struct Installation {
    digest: Digest,
    export: Export,
}

#[derive(Debug, Clone, Serialize)]
enum Contents {
    Packed { files: Snapshot, places: BTreeMap<String, String> },
    Built(Export),
}

#[derive(Debug, Clone, Serialize)]
struct Export {
    capture: Box<Capture>,
    files: Files<'static>,
}

impl Export {
    async fn write(&self, platform: &Platform, installation: Option<Lock>, build: &Build<'_>, archive: fs::File) -> Result<(), BuildError> {
        let installing = self.capture.context.derive(move |repository, tree| {
            let installed = installation.iter().map(|installed| Ok((INSTALLATION, Some(File { kind: EntryKind::Blob, id: repository.write_blob_stream(reader(installed)?)?.detach() }))));
            edit_tree(repository, tree, installed.collect::<Result<Vec<_>, SourceError>>()?)
        });
        let capture = Capture { context: installing.await?, ..Capture::clone(&self.capture) };
        capture.files(platform, self.files, build, tokio::fs::File::from_std(archive)).await
    }
}

impl Development {
    pub const fn digest(&self) -> &Digest { &self.digest }

    pub const fn image(&self) -> &Capture { &self.image }

    pub fn archives(&self) -> impl Iterator<Item = &Digest> { iter::once(&self.digest).chain(self.installation.as_ref().map(|installation| &installation.digest)) }

    pub async fn revision(&self, archives: &Archives, build: &Build<'_>) -> Result<LockedRevision, BuildError> {
        let writing = archives.find_or_write(&self.digest, async |archive| {
            let installed = match &self.installation {
                Some(Installation { digest, export }) => Some(archives.find_or_write(digest, async |archive| export.write(&self.platform, None, build, archive).await).await?),
                None => None,
            };
            match &self.contents {
                Contents::Packed { files, places } => Ok(pack(files, places.clone(), installed, archive).await?),
                Contents::Built(export) => export.write(&self.platform, installed, build, archive).await,
            }
        });
        let revision = writing.await?;
        let installation = match &self.installation {
            Some(Installation { digest, .. }) => archives.find(digest).await?,
            None => None,
        };
        Ok(LockedRevision { revision: archives.revision(&self.digest), _locks: [Some(revision), installation] })
    }
}

#[derive(Debug)]
pub struct LockedRevision {
    pub revision: Revision,
    _locks: [Option<Lock>; 2],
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
            Content::Files(folder) => {
                let places = BTreeMap::from([(join_within("", folder)?, PUBLIC.to_owned())]);
                let (environment, contents) = Synchronization::new(places, BTreeSet::new())?.divide(self.define(image, &run).await?).await?;
                (environment, None, contents)
            }
            Content::Dockerfile(dockerfile) => {
                let DevelopmentStage { target, sync } = dockerfile.develop.clone().unwrap_or_default();
                let places = places(&dockerfile.folder()?, &sync)?;
                let capture = self.define(image, &run).await?;
                let capture = Capture { definition: Definition { target: target.or(capture.definition.target), ..capture.definition }, ..capture };
                let named = if places.is_empty() { BTreeSet::new() } else { paths(&capture).await? };
                let (environment, contents) = Synchronization::new(places, named)?.divide(capture).await?;
                (environment, None, contents)
            }
        };
        let digest = identity(&(&platform, &environment, installation.as_ref().map(|installation| &installation.digest), &contents));
        Ok(Development { digest, platform, image: environment, installation, contents })
    }

    async fn divided<E>(&self, image: &Image, variables: &BTreeMap<VariableName, Variable>, platform: &Platform, recipe: &Recipe) -> Result<(Capture, Option<Installation>, Contents), E>
    where E: From<EcosystemError> + From<SourceError> {
        let mounted = secrets(variables).map(|name| (name.clone(), Variable::Secret)).collect();
        let capture = |dockerfile, variables, context| Capture::generated(image, dockerfile, recipe.native, variables, context);
        let [dependencies, sources] = self.inputs(recipe, generated_files(&image.generated)?).await?;
        let read = recipe.files.is_none().then(|| (DEPENDENCIES, dependencies.clone()));
        let environment = capture(recipe.environment(), mounted, self.compose(read.into_iter().collect()).await?);

        let whole = self.compose(vec![(DEPENDENCIES, dependencies.clone()), (SOURCES, sources.clone())]).await?;
        let export = |dockerfile, files| Export { capture: Box::new(capture(dockerfile, variables.clone(), whole.clone())), files };
        let installation = match recipe.installation() {
            None => None,
            Some((dockerfile, files)) => {
                let read = self.compose(vec![(DEPENDENCIES, dependencies), (SOURCES, self.select(&recipe.installation.inputs).await?)]).await?;
                Some(Installation { digest: identity(&(platform, capture(dockerfile.clone(), variables.clone(), read))), export: export(dockerfile, files) })
            }
        };
        let contents = match recipe.revision() {
            None => Contents::Packed { files: sources, places: BTreeMap::from([(String::new(), in_repository(""))]) },
            Some((dockerfile, files)) => Contents::Built(export(dockerfile, files)),
        };
        Ok((environment, installation, contents))
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::archives::Archives;
