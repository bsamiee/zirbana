use core::error::Error;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use nonempty_collections::nev;
use oci_spec::distribution::Reference;
use oci_spec::image::Platform;
use secrecy::SecretSlice;
use uuid::Uuid;
use zirbana_build::{Application, Build, BuildError, Builder, Capture, Content, Destination, Ecosystem, Evaluation, Evaluator, Image, VariableName, WorkingTree};
use zirbana_docker::{Docker, Host, Label, Namespace, Project};
use zirbana_docker_tests::{Catalog, Object, engine_socket, own, pull, unique_name};
use zirbana_filesystem::Cache;
use zirbana_registry::{Client, PinnedImage};

// --- [MODULES] -------------------------------------------------------------------------

mod applications;
mod development;
mod files;
mod registry;

// --- [VALUES] --------------------------------------------------------------------------

const NAMESPACE: Namespace = Namespace::new("zirbana-build-tests");

// --- [TYPES] ---------------------------------------------------------------------------

type Outcome<T> = Result<T, Box<dyn Error>>;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn engine() -> Outcome<Docker> {
    pull(&Catalog::Toolchains.references()?)?;
    Ok(Docker::connect(Host::socket(engine_socket()?))?)
}

fn unique(purpose: &str) -> String { format!("{purpose}-{}", Uuid::new_v4().simple()) }
fn checkout(case: &str) -> PathBuf { Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../tests/crates/containers/build/host/fixtures").join(case) }

// --- [CAPTURES]

fn application(ecosystem: Ecosystem) -> Application { Application { project: "shop".to_owned(), ecosystem, .. } }

fn evaluator() -> io::Result<Evaluator> {
    let namespace = Namespace::from(unique("zirbana-evaluation"));
    own(None, &[Object::Labelled(&namespace.key(Label::Project), &Project::helper(namespace.clone()).to_string())])?;
    let readings = Cache::new(Path::new(env!("CARGO_TARGET_TMPDIR")).join("readings"), env!("CARGO_MANIFEST_DIR").into());
    Ok(Evaluator { cache: readings, namespace, .. })
}

fn evaluating(docker: &Docker, platform: &Platform, secrets: BTreeMap<VariableName, SecretSlice<u8>>) -> io::Result<impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, BuildError>> {
    let evaluator = evaluator()?;
    Ok(async move |evaluation: Evaluation<'_>| evaluator.run(docker, platform, evaluation, &secrets).await)
}

fn image(content: Content) -> Image {
    let generated = if let Content::Application(Application { ecosystem, .. }) = &content {
        let (path, text) = match ecosystem {
            Ecosystem::Node { folder, .. } => (folder.join("zirbana/resources.js"), "export default 37;\n"),
            Ecosystem::Python { folder } => (folder.join(folder.file_name().unwrap_or_default()).join("app_resources/__init__.py"), "proof = 37\n"),
            Ecosystem::Rust { folder, .. } => (folder.join("backend/mod.rs"), "pub const PROOF: u8 = 37;\n"),
            Ecosystem::Dotnet { project } => (project.with_file_name("zirbana").join("Zirbana.g.cs"), "namespace Zirbana;\n\npublic static class Proof { public const int Value = 37; }\n"),
        };
        [(path.display().to_string(), text.to_owned())].into()
    } else {
        BTreeMap::new()
    };
    Image { content, generated, .. }
}

async fn captured(docker: &Docker, folder: &Path, content: Content, label: &str) -> Outcome<Capture> {
    let platform = docker.daemon().await?.platform;
    let image = Image { labels: BTreeMap::from([(NAMESPACE.key("build"), label.to_owned())]), ..image(content) };
    Ok(WorkingTree::read(folder, None).await?.capture(&image, evaluating(docker, &platform, BTreeMap::new())?).await?)
}

// --- [IMAGES]

fn repository() -> io::Result<Reference> {
    let name = format!("zirbana/{}", unique("build"));
    own(None, &[Object::Image(&name)])?;
    Ok(Reference::with_tag("docker.io".to_owned(), name, String::new()))
}

async fn loaded(docker: &Docker, capture: &Capture, repository: &Reference) -> Result<PinnedImage, BuildError> {
    let (registry, builders) = (Client::default(), [Builder::docker(docker).await?]);
    capture.build(Destination::Engines(repository, &nev![docker]), &Build { builders: &builders, registry: &registry, .. }).await
}

async fn built(docker: &Docker, folder: &Path, content: Content) -> Outcome<PinnedImage> {
    let repository = repository()?;
    let capture = captured(docker, folder, content, repository.repository()).await?;
    Ok(loaded(docker, &capture, &repository).await?)
}

fn run(image: &PinnedImage, command: &[&str]) -> io::Result<Output> {
    Command::new("docker").args(["run", "--rm", "--name", &unique_name("zirbana-build-run")?, &image.reference.whole()]).args(command).output()
}
