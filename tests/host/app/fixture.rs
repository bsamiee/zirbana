use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::ContainerInspectResponse;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde_json::{Value, json};
use zirbana::names::Name;
use zirbana::values::ProgramValue;
use zirbana::{literal, reference::LOCAL};
use zirbana_deployment::containers::declared;
use zirbana_deployment::host::SYSTEM;
use zirbana_deployment::ownership::project;
use zirbana_docker::projects::plan::{Change, Plan};
use zirbana_docker::{Docker, DockerError, Project};
use zirbana_placement::resources::resolved;
use zirbana_placement::services::NativeNames;
use zirbana_registry::PinnedImage;

use crate::support::endpoint::local_docker;
use crate::support::{BUSYBOX, own_project, unique};

// --- [VALUES] --------------------------------------------------------------------------

const BOUND: NonZero<usize> = NonZero::<usize>::MIN.saturating_add(1);

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) struct Trial {
    pub(super) docker: Docker,
    backend: Name,
    project: Project,
}

impl Trial {
    pub(super) fn name(&self, name: &str) -> String { self.project.container_name(name) }

    pub(super) async fn inspect(&self, name: &str) -> Result<ContainerInspectResponse, bollard::errors::Error> { self.docker.api().inspect_container(&self.name(name), None).await }

    pub(super) async fn containers(&self) -> Result<BTreeSet<String>, Box<dyn Error>> {
        let listed = self.docker.project_containers(&self.project).await?;
        Ok(listed.into_iter().flat_map(|row| row.names.into_iter().flatten()).map(|name| name.trim_start_matches('/').to_owned()).collect())
    }

    pub(super) async fn plan(&self, rows: Value) -> Result<Plan, Box<dyn Error>> {
        let declaration = json!({"schema":env!("CARGO_PKG_VERSION"), "backend":self.backend, "local":{"containers":rows}});
        let document = zirbana::project::Project::from_json(&serde_json::to_vec(&declaration)?)?.into_document();
        let resources = resolved(&document, SYSTEM, &NativeNames::default()).map_err(|errors| format!("resolve local containers: {errors:?}"))?;
        let (seen, daemon) = tokio::join!(self.docker.observe_project(&self.project, BOUND), self.docker.daemon());
        let (seen, gateway) = (seen.map_err(|errors| format!("observe project: {errors:?}"))?, daemon?.gateway);
        let (now, image, deadlines) = (Timestamp::now(), PinnedImage::parse(BUSYBOX)?, BTreeMap::new());
        let desired = resources
            .containers
            .iter()
            .map(|row| {
                let variables = row.env.iter().map(|(key, value)| match value {
                    ProgramValue::Text(text) => Ok((key.clone(), text.clone().into())),
                    _ => Err(format!("expected literal text for {key}")),
                });
                let environment = variables.collect::<Result<_, _>>()?;
                Ok(declared(&self.project, row, gateway, &image, now, (&seen.containers, &deadlines), (Vec::new(), &environment))?)
            })
            .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
        Ok(Plan::new(&self.project, &desired, &[], &seen)?)
    }

    pub(super) async fn execute(&self, plan: Plan) -> Result<(), NEVec<DockerError>> { self.docker.apply_plan(&self.project, plan, BOUND).await.map(drop) }

    pub(super) async fn apply(&self, rows: Value) -> Result<(), Box<dyn Error>> { self.execute(self.plan(rows).await?).await.map_err(|errors| format!("apply local containers: {errors:?}").into()) }
}

pub(super) fn changes(plan: &Plan) -> Vec<&Change> { plan.steps.iter().map(|step| &step.change).collect() }

pub(super) async fn trial(purpose: &str, run: impl AsyncFnOnce(&Trial) -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let backend = Name::try_new(unique(purpose))?;
    let project = project(&backend, &literal!(Name, LOCAL));
    let docker = local_docker().await?;
    own_project(&docker, &project.name)?;
    run(&Trial { docker, backend, project }).await
}
