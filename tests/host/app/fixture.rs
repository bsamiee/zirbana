use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::process::{Output, Stdio};

use bollard::models::ContainerInspectResponse;
use bollard::query_parameters::ListContainersOptions;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde_json::{Value, json};
use tokio::process::Command;
use zirbana::names::Name;
use zirbana_deployment::containers::declared;
use zirbana_deployment::host::SYSTEM;
use zirbana_deployment::ownership::project;
use zirbana_docker::projects::plan::{Change, Plan};
use zirbana_docker::{Docker, DockerError, ImageReference, Label, Project};
use zirbana_placement::resources::resolved;
use zirbana_registry::{PinnedImage, RegistryError};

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

impl Trial {
    pub(super) fn bridge(&self) -> String { format!("zirbana.{}.local", self.backend) }

    pub(super) fn name(&self, name: &str) -> String { format!("{}.{name}", self.bridge()) }

    pub(super) async fn inspect(&self, name: &str) -> Result<ContainerInspectResponse, bollard::errors::Error> { self.docker.api().inspect_container(&self.name(name), None).await }

    pub(super) async fn containers(&self) -> Result<BTreeSet<String>, Box<dyn Error>> {
        let prefix = format!("{}.", self.bridge());
        let options = ListContainersOptions { all: true, filters: Some(HashMap::from([("name".to_owned(), vec![self.bridge()])])), ..ListContainersOptions::default() };
        Ok(self
            .docker
            .api()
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
        let document = zirbana::project::Project::from_json(&serde_json::to_vec(&declaration)?)?.into_document();
        let resources = resolved(&document, SYSTEM).map_err(|errors| format!("resolve local containers: {errors:?}"))?;
        let (seen, daemon) = tokio::join!(self.docker.observe_project(&self.project, BOUND), self.docker.daemon());
        let (seen, gateway) = (seen.map_err(|errors| format!("observe project: {errors:?}"))?, daemon?.gateway);
        let (now, image, deadlines) = (Timestamp::now(), ImageReference::from(&PinnedImage::parse(BASE)?), BTreeMap::new());
        let desired = resources.containers.iter().map(|row| declared(&self.project, row, gateway, &image, now, (&seen.containers, &deadlines))).collect::<Result<Vec<_>, _>>()?;
        Ok(Plan::new(&self.project, &desired, &[], &seen)?)
    }

    pub(super) async fn execute(&self, plan: Plan) -> Result<(), NEVec<DockerError>> {
        let images = images(&plan).map_err(DockerError::from)?;
        self.docker.apply_plan(&self.project, plan, images, &BTreeSet::new(), BOUND).await
    }

    pub(super) async fn apply(&self, rows: Value) -> Result<(), Box<dyn Error>> { self.execute(self.plan(rows).await?).await.map_err(|errors| format!("apply local containers: {errors:?}").into()) }
}

pub(super) fn images(plan: &Plan) -> Result<Vec<PinnedImage>, RegistryError> { plan.images([&PinnedImage::parse(BASE)?]) }

pub(super) fn changes(plan: &Plan) -> Vec<&Change> { plan.create.iter().chain(plan.levels.iter().flatten()).chain(&plan.remove).collect() }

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
