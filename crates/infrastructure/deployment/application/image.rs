use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::Path;

use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Platform};
use secrecy::{ExposeSecret, SecretString};
use zirbana::app::App;
use zirbana::app::source::{Base, Crate, Dotnet, Files, Package, Source};
use zirbana::host::paths::{Directory, EngineHome, Location};
use zirbana::names::{Key, Name};
use zirbana::reference::{Id, Kind};
use zirbana_build::ecosystems::evaluation::Evaluator;
use zirbana_build::{Application, Ecosystem, ImageBuild, ImageContent, ImageDefinition, WorkingTree, build};
use zirbana_docker::images::{Image, ImageReference};
use zirbana_docker::{Daemon, Docker, DockerError};
use zirbana_registry::{AuthConfig, Client, PinnedImage};

use crate::DeploymentError;
use crate::configuration::source_tree;
use crate::host::Host;
use crate::ownership::{NAMESPACE, WorkloadLabel, labelled};
use crate::plan::pulls;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct BuildInput {
    working: WorkingTree,
    generated: BTreeMap<Id<{ Kind::App }>, (String, String)>,
    evaluator: Evaluator,
}

impl BuildInput {
    pub(crate) fn identity(&self) -> (String, &Path, &BTreeMap<Id<{ Kind::App }>, (String, String)>) {
        let (tree, prefix) = self.working.identity();
        (tree.to_string(), prefix, &self.generated)
    }
}

#[derive(Clone)]
pub(crate) struct Runnable {
    pub reference: ImageReference,
    pub volumes: BTreeSet<String>,
}

impl From<Image> for Runnable {
    fn from(image: Image) -> Self { Self { reference: image.reference(), volumes: image.config.into_iter().filter_map(|config| config.volumes).flatten().collect() } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn registry_client(config: Option<&SecretString>) -> Result<Client, DeploymentError> {
    Ok(Client::new(config.map_or_else(|| Ok(AuthConfig::default()), |config| config.expose_secret().parse()))?)
}

pub(crate) fn evaluator(home: EngineHome<'_>) -> Evaluator { Evaluator::new(home.path(Location::Directory(Directory::Readings)), NAMESPACE) }

pub(crate) async fn input<'app>(host: &Host, apps: impl IntoIterator<Item = &'app App>) -> Result<BuildInput, DeploymentError> {
    let folder = fs_err::tokio::canonicalize(&host.root).await?;
    let home = EngineHome::User(&host.home);
    let (snapshots, tree) = (home.path(Location::Directory(Directory::Snapshots)), source_tree(&folder, host));
    let (working, located) = tokio::join!(WorkingTree::capture(&snapshots, &folder), tree.locate_all(apps));
    let generated = located.map_err(DeploymentError::Resources)?.into_iter().map(|(app, file)| {
        let path = file.path.to_str().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidFilename, file.path.display().to_string()))?;
        Ok((app.id.clone(), (path.to_owned(), file.render(app))))
    });
    Ok(BuildInput { generated: generated.collect::<io::Result<_>>()?, working: working?, evaluator: evaluator(home) })
}

pub(crate) async fn resident(docker: &Docker, digest: &Digest, platform: &Platform) -> Result<Option<Runnable>, DockerError> {
    match docker.image(digest.as_ref(), Some(platform)).await?.map(Runnable::from) {
        Some(image) if &image.reference.digest != digest => Err(DockerError::ImageChanged { image: digest.to_string(), digest: digest.clone() }),
        image => Ok(image),
    }
}

fn application(backend: &Name, base: &Base, arguments: BTreeMap<String, String>) -> Application {
    let (ecosystem, command, cache) = match base {
        Base::Node(Package { folder, build, cache, .. }) => (Ecosystem::Node { folder: folder.to_path_buf() }, build, cache),
        Base::Python(Package { folder, build, cache, .. }) => (Ecosystem::Python { folder: folder.to_path_buf() }, build, cache),
        Base::Rust(Crate { folder, bin, build, cache, .. }) => (Ecosystem::Rust { folder: folder.to_path_buf(), binary: bin.clone() }, build, cache),
        Base::Dotnet(Dotnet { project, build, cache, .. }) => (Ecosystem::Dotnet { project: project.to_path_buf() }, build, cache),
    };
    Application { command: command.clone(), cache: cache.iter().map(|folder| folder.to_path_buf()).collect(), arguments, ..Application::new(backend.to_string(), ecosystem) }
}

pub(crate) async fn image(
    (docker, daemon): (&Docker, &Daemon),
    host: &Host,
    backend: &Name,
    app: &App,
    input: Option<&BuildInput>,
    plain: &BTreeMap<&Key, &str>,
    (planned, bound): (Option<&HashMap<Reference, PinnedImage>>, NonZero<usize>),
) -> Result<Runnable, DeploymentError> {
    let platform = &daemon.platform;
    let missing = |subject: String| DockerError::Missing { subject };
    let (base, served) = match &app.source {
        Source::Image(source) => {
            let reference = source.reference();
            let image = match planned {
                Some(images) => images.get(reference).cloned(),
                None => pulls([reference], host.auth_config.as_ref(), bound).await?.remove(reference),
            };
            return Ok(docker.acquire(&image.ok_or_else(|| missing(reference.to_string()))?, Some(platform)).await?.into());
        }
        Source::Base(base) => (Some(base), None),
        Source::Files(Files { folder, from }) => (from.as_ref(), Some(folder.as_path())),
    };
    let BuildInput { working, generated, evaluator } = input.ok_or_else(|| missing(app.id.to_string()))?;
    let arguments = base
        .into_iter()
        .flat_map(Base::environment)
        .map(|(variable, key)| {
            plain
                .get(key)
                .map(|value| (variable.to_string(), (*value).to_owned()))
                .ok_or_else(|| DeploymentError::AppOption { app: app.id.name().clone(), reason: format!("build variable {variable} requires the plain setting `{key}`") })
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let generated = generated.get(&app.id).map(|(path, text)| (path.as_str(), text.as_str()));
    let application = base.map(|base| application(backend, base, arguments));
    let inputs = match &application {
        Some(application) => Some(application.inputs(working.manifests().await?, async |evaluation| evaluator.run(docker, platform, evaluation).await.map_err(DeploymentError::from)).await?),
        None => None,
    };
    let content = match (application.as_ref().zip(inputs.as_ref()), served) {
        (Some((application, inputs)), served) => ImageContent::Application { application, inputs, generated, served },
        (None, Some(folder)) => ImageContent::Files { folder, generated },
        (None, None) => return Err(missing(app.id.to_string()).into()),
    };
    let source = working.scope(content.paths()).await?;
    let definition = ImageDefinition::try_from(&content)?;
    let identity = definition.identity(&source, platform, platform);
    let name = format!("{NAMESPACE}/{backend}/{}:{}", app.id.name(), identity.digest());
    let labels = BTreeMap::from([(NAMESPACE.key(WorkloadLabel::Build), identity.digest().to_owned()), (NAMESPACE.key(WorkloadLabel::Tree), source.tree().to_string())]);
    let observe = async |reference: &str| {
        let held = docker.image(reference, Some(platform)).await?;
        Ok::<_, DockerError>(held.filter(|held| labelled(held.config.as_ref().and_then(|config| config.labels.as_ref()), WorkloadLabel::Build) == Some(identity.digest())))
    };
    if let Some(held) = observe(&name).await? {
        return Ok(held.into());
    }
    let built = build(docker, &ImageBuild { name: &name, definition: &definition, source: &source, builder: platform, platform, labels: &labels }).await;
    match (built, observe(&name).await) {
        (Ok(digest), Ok(Some(held))) if held.manifest.is_some() && !held.has_digest(&digest) => Err(DockerError::ImageChanged { image: name, digest }.into()),
        (_, Ok(Some(held))) => Ok(held.into()),
        (Ok(digest), Ok(None)) => Ok(observe(digest.as_ref()).await?.ok_or_else(|| missing(name))?.into()),
        (Ok(_), Err(error)) => Err(error.into()),
        (Err(error), Ok(None) | Err(_)) => Err(error.into()),
    }
}
