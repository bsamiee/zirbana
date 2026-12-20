use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::process::Stdio;

use bollard::models::ContainerInspectResponse;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde_json::{Value, json};
use tokio::process::Command;
use zirbana_deployment::error::DriverError;
use zirbana_deployment::execution::apply_containers;
use zirbana_docker::container::wanted;
use zirbana_docker::endpoint::{Docker, observe_daemon};
use zirbana_docker::project::{Label, Project, project};
use zirbana_docker::rollout::{Change, ProjectObservation, Steps, observe_project, planned};
use zirbana_document::definition::Document;
use zirbana_document::host::SYSTEM;
use zirbana_document::names::Name;
use zirbana_image::acquisition::{Image, acquire, select_acquisitions};
use zirbana_image::registry::manifest::inspect_images;
use zirbana_plan::resources::resolved;

use crate::support::cleanup::Cleanup;
use crate::support::endpoint::{docker_host, local_docker};
use crate::support::unique;

pub(super) const BASE: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";
const BOUND: NonZero<usize> = NonZero::<usize>::MIN.saturating_add(1);

pub(super) struct Trial {
    pub(super) docker: Docker,
    backend: String,
    project: Project,
}

#[derive(Debug)]
pub(super) struct Plan {
    pub(super) images: Vec<Image>,
    steps: Steps,
}

impl Plan {
    pub(super) fn changes(&self) -> impl Iterator<Item = &Change> { self.steps.prepared.iter().chain(self.steps.waves.iter().flatten()).chain(&self.steps.cleared) }

    pub(super) async fn apply(self, docker: &Docker) -> Result<(), NEVec<DriverError>> {
        apply_containers(async |image| acquire(docker, &image).await, async |change| Box::pin(zirbana_docker::rollout::changed(docker, change)).await, BOUND, self.images, self.steps).await
    }
}

impl Trial {
    pub(super) fn bridge(&self) -> String { format!("zirbana.{}.local", self.backend) }

    pub(super) fn name(&self, name: &str) -> String { format!("{}.{name}", self.bridge()) }

    pub(super) async fn inspect(&self, name: &str) -> Result<ContainerInspectResponse, bollard::errors::Error> { self.docker.inspect_container(&self.name(name), None).await }

    pub(super) async fn observe(&self) -> Result<ProjectObservation, io::Error> {
        observe_project(&self.docker, &self.project, BOUND).await.map_err(|errors| io::Error::other(format!("observe project: {errors:?}")))
    }

    pub(super) async fn containers(&self) -> Result<BTreeSet<String>, Box<dyn Error>> {
        self.docker
            .project_containers(&self.project)
            .await?
            .into_iter()
            .map(|row| row.names.as_ref().and_then(|names| names.first()).map(|name| name.trim_start_matches('/').to_owned()).ok_or_else(|| "Docker omitted a container name".into()))
            .collect()
    }

    pub(super) async fn plan(&self, rows: Value) -> Result<Plan, Box<dyn Error>> {
        let declaration = json!({"schema":env!("CARGO_PKG_VERSION"), "backend":self.backend, "local":{"containers":rows}});
        let document = Document::validated(declaration.to_string().as_bytes())?;
        let resources = resolved(&document, SYSTEM).map_err(|errors| format!("resolve local containers: {errors:?}"))?;
        let (seen, daemon, images) = tokio::join!(self.observe(), observe_daemon(&self.docker), inspect_images(resources.containers.iter().map(|container| &container.image), None, BOUND));
        let (seen, gateway, now) = (seen?, daemon?.gateway, Timestamp::now());
        let images = images.into_iter().map(|(reference, result)| result.map(|found| (reference, found.image))).collect::<Result<HashMap<_, _>, _>>()?;
        let desired = resources
            .containers
            .iter()
            .map(|row| {
                let image = images.get(&row.image).ok_or_else(|| format!("registry omitted {}", row.image))?;
                Ok::<_, Box<dyn Error>>(wanted(&self.project, row, gateway, &image.selector(), now, &seen.containers, &BTreeMap::new())?)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let steps = planned(&self.project, &desired, &[], &seen)?;
        Ok(Plan { images: select_acquisitions(&steps, images.values()), steps })
    }

    pub(super) async fn apply(&self, rows: Value) -> Result<(), Box<dyn Error>> {
        self.plan(rows).await?.apply(&self.docker).await.map_err(|errors| format!("apply local containers: {errors:?}").into())
    }
}

pub(super) async fn trial(purpose: &str, run: impl AsyncFnOnce(&Trial) -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let backend = unique(purpose);
    let project = project(&Name::try_new(backend.clone()).map_err(io::Error::other)?, &Name::try_new("local").map_err(io::Error::other)?);
    let docker = local_docker().await?;
    let cleanup = Cleanup::labelled(&docker, Label::Project, format!("{backend}.local"), None);
    let outcome = run(&Trial { docker, backend, project }).await;
    let cleaned = cleanup.closed().await;
    outcome?;
    cleaned.map_err(Into::into)
}

pub(super) async fn native(arguments: &[&str]) -> io::Result<String> {
    let output = Command::new("docker").args(arguments).env_remove("DOCKER_CONTEXT").env("DOCKER_HOST", docker_host()?).stdin(Stdio::null()).kill_on_drop(true).output().await?;
    match output.status.success() {
        true => String::from_utf8(output.stdout).map(|text| text.trim_end().to_owned()).map_err(io::Error::other),
        false => Err(io::Error::other(format!("docker {arguments:?} exited {}: {}", output.status, String::from_utf8_lossy(&output.stderr)))),
    }
}

pub(super) fn id(container: &ContainerInspectResponse) -> Result<&str, io::Error> {
    container.id.as_deref().filter(|id| !id.is_empty()).ok_or_else(|| io::Error::other(format!("Docker returned no ID for {:?}", container.name)))
}

pub(super) fn running(container: &ContainerInspectResponse) -> Option<bool> { container.state.as_ref()?.running }
