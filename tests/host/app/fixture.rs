use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io;
use std::process::{Output, Stdio};

use bollard::models::ContainerInspectResponse;
use bollard::query_parameters::ListContainersOptions;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use serde_json::{Value, json};
use tokio::process::Command;
use zirbana_deployment::DriverError;
use zirbana_docker::container::wanted;
use zirbana_docker::endpoint::{Docker, observe_daemon};
use zirbana_docker::project::{Label, Project, project};
use zirbana_docker::rollout::{Change, ProjectObservation, Steps, observe_project, planned};
use zirbana_document::host::SYSTEM;
use zirbana_document::names::Name;
use zirbana_image::acquisition::{Image, acquire, select_acquisitions};
use zirbana_image::registry::Client;
use zirbana_plan::resources::resolved;

use crate::support::cleanup::Cleanup;
use crate::support::endpoint::{docker_host, local_docker};
use crate::support::unique;

pub(super) const BASE: &str = "public.ecr.aws/docker/library/busybox:1.37.0@sha256:a7dbc319b1438115a207e11930dc4bb3e643dcb3ec0bdd694bb36cd8fad289ec";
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
        self.steps.apply(async |image| acquire(docker, &image).await, async |change| Box::pin(zirbana_docker::rollout::changed(docker, change)).await, BOUND, self.images, Image::selector).await
    }
}

impl Trial {
    pub(super) fn bridge(&self) -> String { format!("zirbana.{}.local", self.backend) }

    pub(super) fn name(&self, name: &str) -> String { format!("{}.{name}", self.bridge()) }

    pub(super) async fn inspect(&self, name: &str) -> Result<ContainerInspectResponse, bollard::errors::Error> { self.docker.inspect_container(&self.name(name), None).await }

    async fn observe(&self) -> Result<ProjectObservation, io::Error> {
        observe_project(&self.docker, &self.project, BOUND).await.map_err(|errors| io::Error::other(format!("observe project: {errors:?}")))
    }

    pub(super) async fn containers(&self) -> Result<BTreeSet<String>, Box<dyn Error>> {
        let prefix = format!("{}.", self.bridge());
        let options = ListContainersOptions { all: true, filters: Some(HashMap::from([("name".to_owned(), vec![self.bridge()])])), ..ListContainersOptions::default() };
        Ok(self
            .docker
            .list_containers(Some(options))
            .await?
            .into_iter()
            .flat_map(|row| row.names.into_iter().flatten())
            .map(|name| name.trim_start_matches('/').to_owned())
            .filter(|name| name.starts_with(&prefix))
            .collect())
    }

    pub(super) async fn plan(&self, rows: Value) -> Result<Plan, Box<dyn Error>> {
        let declaration = json!({"schema":env!("CARGO_PKG_VERSION"), "backend":self.backend, "local":{"containers":rows}});
        let document = zirbana_document::definition::Project::from_json(&serde_json::to_vec(&declaration)?)?.into_document();
        let resources = resolved(&document, SYSTEM).map_err(|errors| format!("resolve local containers: {errors:?}"))?;
        let references = resources.containers.iter().map(|row| &row.image).collect::<HashSet<_>>();
        let (pinned, floating): (Vec<&Reference>, Vec<_>) = references.into_iter().partition(|reference| reference.digest().is_some());
        let registry = Client::new(None)?;
        let (seen, daemon, images) = tokio::join!(self.observe(), observe_daemon(&self.docker), registry.inspect_all(floating, BOUND));
        let (seen, gateway, now) = (seen?, daemon?.gateway, Timestamp::now());
        let images = images
            .into_iter()
            .map(|(reference, result)| result.map(|found| (reference, found.image)))
            .chain(pinned.into_iter().filter_map(|reference| Some(Ok((reference, Image::from_reference(&reference.to_string(), reference.digest()?))))))
            .collect::<Result<HashMap<_, _>, _>>()?;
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

pub(super) async fn native(arguments: &[&str]) -> io::Result<String> { String::from_utf8(native_output(arguments).await?.stdout).map(|text| text.trim_end().to_owned()).map_err(io::Error::other) }

pub(super) async fn native_output(arguments: &[&str]) -> io::Result<Output> {
    let output = Command::new("docker").args(arguments).env_remove("DOCKER_CONTEXT").env("DOCKER_HOST", docker_host()?).stdin(Stdio::null()).kill_on_drop(true).output().await?;
    match output.status.success() {
        true => Ok(output),
        false => Err(io::Error::other(format!("docker {arguments:?} exited {}: {}", output.status, String::from_utf8_lossy(&output.stderr)))),
    }
}

pub(super) fn id(container: &ContainerInspectResponse) -> Result<&str, io::Error> {
    container.id.as_deref().filter(|id| !id.is_empty()).ok_or_else(|| io::Error::other(format!("Docker returned no ID for {:?}", container.name)))
}

pub(super) fn running(container: &ContainerInspectResponse) -> Option<bool> { container.state.as_ref()?.running }
