use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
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
use zirbana_configuration::GeneratedFile;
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
    located: BTreeMap<Id<{ Kind::App }>, GeneratedFile>,
    evaluator: Evaluator,
}

impl BuildInput {
    pub(crate) fn identity(&self) -> (String, &Path) {
        let (tree, prefix) = self.working.identity();
        (tree.to_string(), prefix)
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

pub(crate) async fn input(host: &Host, apps: &[&App]) -> Result<BuildInput, DeploymentError> {
    let folder = fs_err::tokio::canonicalize(&host.root).await?;
    let home = EngineHome::User(&host.home);
    let snapshots = home.path(Location::Directory(Directory::Snapshots));
    let mut working = WorkingTree::capture(&snapshots, &folder).await?;
    loop {
        let located = source_tree(&folder, host).locate_all(apps.iter().copied()).await.map_err(DeploymentError::Resources)?;
        let current = WorkingTree::capture(&snapshots, &folder).await?;
        if current.identity() == working.identity() {
            let located = located.into_iter().map(|(app, file)| (app.id.clone(), file)).collect();
            break Ok(BuildInput { working, located, evaluator: evaluator(home) });
        }
        working = current;
    }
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
    Application { command: command.clone(), cache: cache.iter().map(|folder| folder.to_path_buf()).collect(), cache_namespace: backend.to_string(), arguments, ..Application::new(ecosystem) }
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
    let BuildInput { working, located, evaluator } = input.ok_or_else(|| missing(app.id.to_string()))?;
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
    let unnamed = |path: &Path| std::io::Error::new(std::io::ErrorKind::InvalidFilename, path.display().to_string());
    let rendered = located.get(&app.id).map(|file| (&file.path, file.render(app)));
    let generated = rendered.as_ref().map(|(path, source)| Ok::<_, DeploymentError>((path.to_str().ok_or_else(|| unnamed(path))?, source.as_str()))).transpose()?;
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
