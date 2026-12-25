use core::error::Error;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use nonempty_collections::{NEVec, nev};
use oci_spec::distribution::Reference;
use oci_spec::image::Platform;
use tempfile::TempDir;
use zirbana_build::ecosystems::evaluation::{Evaluation, Evaluator};
use zirbana_build::{Application, Build, BuildError, Capture, Content, Destination, Ecosystem, Image, WorkingTree};
use zirbana_deployment::ownership::{NAMESPACE, WorkloadLabel};
use zirbana_docker::{Docker, Label, Namespace, Project};
use zirbana_docker_tests::Object;
use zirbana_filesystem::Cache;
use zirbana_registry::{AuthConfig, Client, PinnedImage};

use crate::support::{own, unique};

mod applications;
mod evaluation;
mod registry;

// --- [FIXTURES] ------------------------------------------------------------------------

fn evaluator(docker: &Docker, readings: &Path, checkout: &Path) -> io::Result<Evaluator> {
    let namespace = Namespace::from(unique("host-evaluation"));
    own(docker, &[Object::Labelled(&namespace.key(Label::Project), &Project::helper(namespace.clone()).to_string())])?;
    Ok(Evaluator::new(Cache::new(readings.to_owned(), checkout.to_owned()), namespace, AuthConfig::default()))
}

fn evaluating(docker: &Docker, platform: &Platform) -> io::Result<impl AsyncFn(Evaluation<'_>) -> Result<Vec<u8>, BuildError>> {
    let evaluator = evaluator(docker, &Path::new(env!("CARGO_TARGET_TMPDIR")).join("readings"), Path::new(env!("CARGO_MANIFEST_DIR")))?;
    Ok(async move |evaluation: Evaluation<'_>| evaluator.run(docker, platform, evaluation).await)
}

async fn working(case: &str) -> Result<WorkingTree, Box<dyn Error>> {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/host/fixtures/bases").join(case);
    Ok(WorkingTree::read(TempDir::new()?.path(), &fixture).await?)
}

pub(crate) fn application(ecosystem: Ecosystem) -> Application { Application { project: "host-image".to_owned(), ecosystem, .. } }

async fn captured(docker: &Docker, case: &str, content: Content, generated: &[(&str, &str)], label: &str) -> Result<Capture, Box<dyn Error>> {
    let platform = docker.daemon().await?.platform;
    let image = Image {
        content,
        platforms: NEVec::new(platform.clone()),
        generated: generated.iter().map(|&(path, text)| (path.to_owned(), text.to_owned())).collect(),
        labels: BTreeMap::from([(NAMESPACE.key(WorkloadLabel::Build), label.to_owned())]),
    };
    Ok(working(case).await?.capture(&image, evaluating(docker, &platform)?).await?)
}

fn repository(docker: &Docker) -> io::Result<Reference> {
    let name = format!("zirbana/{}", unique("host-image"));
    own(docker, &[Object::Image(&name)])?;
    Ok(Reference::with_tag("docker.io".to_owned(), name, String::new()))
}

async fn loaded(docker: &Docker, capture: &Capture, repository: &Reference) -> Result<PinnedImage, NEVec<BuildError>> {
    let registry = Client::new(AuthConfig::default());
    capture.build(&Build { registry: &registry, repository, destination: Destination::Engines(&nev![docker]), .. }).await
}

pub(crate) async fn built(docker: &Docker, case: &str, content: Content, generated: &[(&str, &str)]) -> Result<PinnedImage, Box<dyn Error>> {
    let repository = repository(docker)?;
    let capture = captured(docker, case, content, generated, repository.repository()).await?;
    loaded(docker, &capture, &repository).await.map_err(|failures| format!("{failures:?}").into())
}
