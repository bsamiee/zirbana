// --- [MODULES] -------------------------------------------------------------------------

mod archives;
mod synchronization;

use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gix::object::tree::EntryKind;
use oci_spec::image::{Digest, Platform};
use zirbana_docker::containers::Revision;
use zirbana_filesystem::locks::Lock;
use zirbana_registry::platforms;

use self::archives::{pack, reader};
use self::synchronization::{Synchronization, places};
use crate::buildkit::Build;
use crate::capture::Capture;
use crate::definition::{BuildDefinition, Variables, generated_files};
use crate::dockerfile::{Files, identity};
use crate::ecosystems::recipe::{DEPENDENCIES, INSTALLATION, PUBLIC, Program, Purpose, Reaction, Recipe, SOURCES, file_server};
use crate::ecosystems::{Application, EcosystemError, Evaluation, in_repository, join_within};
use crate::errors::BuildError;
use crate::image::{Content, DevelopmentStage, Dockerfile, Image};
use crate::source::{File, Snapshot, SourceError, WorkingTree, edit_tree};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Development {
    digest: Digest,
    platform: Platform,
    image: Capture,
    installation: Option<Installation>,
    contents: Contents,
    reading: Option<Reading>,
}

#[derive(Debug, Clone)]
enum Contents {
    Packed { files: Snapshot, places: BTreeMap<String, String> },
    Built(Export),
}

#[derive(Debug, Clone)]
struct Installation {
    digest: Digest,
    export: Export,
}

#[derive(Debug, Clone)]
struct Export {
    capture: Box<Capture>,
    files: Files<'static>,
}

impl Export {
    async fn write(&self, platform: &Platform, installation: Option<Arc<Lock>>, build: &Build<'_>, archive: fs::File) -> Result<(), BuildError> {
        let installing = self.capture.context().derive(move |repository, tree| {
            let installed = installation.iter().map(|installed| Ok((INSTALLATION, Some(File { kind: EntryKind::Blob, id: repository.write_blob_stream(reader(installed)?)?.detach() }))));
            edit_tree(repository, tree, installed.collect::<Result<Vec<_>, SourceError>>()?)
        });
        let capture = Capture::clone(&self.capture).with_context(installing.await?);
        capture.files(platform, self.files, build, tokio::fs::File::from_std(archive)).await
    }
}

#[derive(Debug, Clone)]
struct Reading {
    application: Application,
    purpose: Purpose,
    manifests: Arc<BTreeMap<String, Vec<u8>>>,
    recipe: Arc<Recipe>,
}

impl Development {
    fn new(platform: Platform, image: Capture, installation: Option<Installation>, contents: Contents, reading: Option<Reading>) -> Self {
        let installed = installation.as_ref().map(|installation| &installation.digest);
        let digest = match &contents {
            Contents::Packed { files, places } => identity(&(&platform, image.digest(), files.tree().to_string(), places, installed)),
            Contents::Built(export) => identity(&(&platform, image.digest(), export.capture.digest(), installed)),
        };
        Self { digest, platform, image, installation, contents, reading }
    }

    pub const fn digest(&self) -> &Digest { &self.digest }

    pub const fn image(&self) -> &Capture { &self.image }

    pub fn archives(&self) -> impl Iterator<Item = &Digest> { iter::once(&self.digest).chain(self.installation.as_ref().map(|installation| &installation.digest)) }

    pub async fn revision(&self, archives: &Archives, build: &Build<'_>) -> Result<LockedRevision, BuildError> {
        let archive = archives.find(&self.digest).await?;
        let installation = match (&self.installation, &archive) {
            (None, _) => None,
            (Some(Installation { digest, .. }), Some(_)) => archives.find(digest).await?,
            (Some(Installation { digest, export }), None) => Some(archives.find_or_write(digest, |archive| export.write(&self.platform, None, build, archive)).await?),
        };
        let installation = installation.map(Arc::new);
        let archive = match archive {
            Some(archive) => archive,
            None => archives.find_or_write(&self.digest, |archive| self.write(installation.clone(), build, archive)).await?,
        };
        Ok(LockedRevision { revision: archives.revision(&self.digest), _locks: (archive, installation) })
    }

    async fn write(&self, installation: Option<Arc<Lock>>, build: &Build<'_>, archive: fs::File) -> Result<(), BuildError> {
        match &self.contents {
            Contents::Packed { files, places } => Ok(pack(files, places.clone(), installation, archive).await?),
            Contents::Built(export) => export.write(&self.platform, installation, build, archive).await,
        }
    }
}

#[derive(Debug)]
pub struct LockedRevision {
    pub revision: Revision,
    _locks: (Lock, Option<Arc<Lock>>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl WorkingTree {
    pub async fn develop<E>(
        &self,
        image: &Image,
        platform: &Platform,
        reaction: Reaction,
        earlier: Option<&Development>,
        run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>,
        paths: impl AsyncFn(&Capture) -> Result<BTreeSet<String>, E>,
    ) -> Result<Development, E>
    where
        E: From<EcosystemError> + From<SourceError>,
    {
        let platform = platforms::normalized(platform.clone());
        match &image.content {
            Content::Application(application) => self.develop_application((image, platform), (application, None), reaction, earlier, run).await,
            Content::Files { folder, from: Some(application) } => self.develop_application((image, platform), (application, Some(folder.as_path())), Reaction::Restart, earlier, run).await,
            Content::Files { folder, from: None } => {
                let folder = join_within("", folder)?;
                let files = self.scope(BTreeSet::from([PathBuf::from(&folder)])).await?.with_files(generated_files(&image.generated)?).await?;
                let server = BuildDefinition::generated(file_server(None), true, Variables::default(), self.compose(Vec::new()).await?);
                Ok(Development::new(platform, Capture::new(image, server), None, Contents::Packed { files, places: BTreeMap::from([(folder, PUBLIC.to_owned())]) }, None))
            }
            Content::Dockerfile(dockerfile) => self.develop_dockerfile((image, platform), dockerfile, &run, paths).await,
        }
    }

    async fn develop_application<E>(
        &self,
        (image, platform): (&Image, Platform),
        (application, folder): (&Application, Option<&Path>),
        reaction: Reaction,
        earlier: Option<&Development>,
        run: impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>,
    ) -> Result<Development, E>
    where
        E: From<EcosystemError> + From<SourceError>,
    {
        let (purpose, manifests) = (Purpose::Development(reaction), self.manifests().await?);
        let earlier = earlier.filter(|earlier| earlier.platform == platform).and_then(|earlier| earlier.reading.as_ref());
        let recipe = match earlier.filter(|earlier| (&earlier.application, earlier.purpose, &earlier.manifests) == (application, purpose, manifests)) {
            Some(earlier) => Arc::clone(&earlier.recipe),
            None => Arc::new(application.recipe(purpose, manifests, run).await?),
        };
        let reading = Reading { application: application.clone(), purpose, manifests: Arc::clone(manifests), recipe };

        let variables = Variables::of(&image.content).map_err(EcosystemError::from)?;
        let recipe = Recipe::clone(&reading.recipe).serving(application, folder)?;
        let [dependencies, sources] = self.contexts(&recipe, generated_files(&image.generated)?).await?;

        let (read, public) = match recipe.program {
            Program::Workspace { .. } => (vec![(DEPENDENCIES, dependencies.clone())], Variables { arguments: BTreeMap::new(), ..variables.clone() }),
            Program::Runtime { .. } => (Vec::new(), Variables::default()),
        };
        let environment = Capture::new(image, BuildDefinition::generated(recipe.environment(), recipe.native, public, self.compose(read).await?));

        let whole = self.compose(vec![(DEPENDENCIES, dependencies.clone()), (SOURCES, sources.clone())]).await?;
        let capture = |dockerfile, files| Box::new(Capture::new(image, BuildDefinition::generated(dockerfile, recipe.native, variables.clone(), files)));
        let installation = match recipe.installation() {
            None => None,
            Some((dockerfile, files)) => {
                let read = self.compose(vec![(DEPENDENCIES, dependencies), (SOURCES, self.select(&recipe.installation.inputs).await?)]).await?;
                Some(Installation { digest: identity(&(&platform, capture(dockerfile.clone(), read).digest())), export: Export { capture: capture(dockerfile, whole.clone()), files } })
            }
        };
        let contents = match recipe.revision() {
            None => Contents::Packed { files: sources, places: BTreeMap::from([(String::new(), in_repository(""))]) },
            Some((dockerfile, files)) => Contents::Built(Export { capture: capture(dockerfile, whole), files }),
        };
        Ok(Development::new(platform, environment, installation, contents, Some(reading)))
    }

    async fn develop_dockerfile<E>(
        &self,
        (image, platform): (&Image, Platform),
        dockerfile: &Dockerfile,
        run: &impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, E>,
        paths: impl AsyncFn(&Capture) -> Result<BTreeSet<String>, E>,
    ) -> Result<Development, E>
    where
        E: From<EcosystemError> + From<SourceError>,
    {
        let DevelopmentStage { target, sync } = dockerfile.develop.clone().unwrap_or_default();
        let staged = Content::Dockerfile(Dockerfile { target: target.or_else(|| dockerfile.target.clone()), ..dockerfile.clone() });
        let capture = Capture::new(image, self.define(&staged, &image.generated, run).await?);
        let (capture, contents) = match capture.definition().declared() {
            Some(declared) if !sync.is_empty() => {
                let places = places(&declared.context, &sync)?;
                let (built, contents) = Synchronization::new(places, paths(&capture).await?)?.divide(capture.context()).await?;
                (capture.with_context(built), contents)
            }
            Some(_) | None => (capture, Contents::Packed { files: self.compose(Vec::new()).await?, places: BTreeMap::new() }),
        };
        Ok(Development::new(platform, capture, None, contents, None))
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::archives::Archives;
