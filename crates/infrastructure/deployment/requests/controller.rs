use core::marker::ConstParamTy;
use core::num::NonZero;
use std::path::PathBuf;

use schemars::JsonSchema;
use serde::Deserialize;
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Id, Kind};

use super::{declared, defined_in};
use crate::DeploymentError;
use crate::controller::{self, Status};
use crate::host::{Host, Run};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Install {
    #[arg(help = "The environment to operate")]
    pub environment: Name,
    #[arg(help = "The controller machine, such as machine:operations")]
    pub machine: Id<{ Kind::Machine }>,
    #[arg(long, help = "Absolute path to a systemd environment file on the controller machine")]
    pub credentials: Option<PathBuf>,
    #[arg(long, help = "Absolute path on the controller machine for sealed credential files and other local inputs")]
    pub workspace: Option<PathBuf>,
    #[arg(long, help = "Memory available to the controller service, such as 2GiB")]
    pub memory: Option<Size>,
    #[arg(long, help = "Maximum processors available to the controller service")]
    pub cpus: Option<NonZero<u16>>,
    #[arg(long, help = "Maximum open file descriptors for the controller service")]
    pub files: Option<NonZero<u32>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ConstParamTy, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum Action {
    Status,
    Update,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Operation<const ACTION: Action> {
    #[arg(help = "The environment whose controllers to inspect or update")]
    pub environment: Name,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Remove {
    #[arg(help = "The environment whose controller to remove")]
    pub environment: Name,
    #[arg(help = "The controller machine, such as machine:operations")]
    pub machine: Id<{ Kind::Machine }>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn install(request: Install, lifetime: &Run, host: &Host) -> Result<Status, DeploymentError> {
    let environment = request.environment.clone();
    defined_in(lifetime, host, Some(&environment), async |run, definition| Box::pin(controller::install(run, definition, host, request)).await).await
}

pub(super) async fn operate<const ACTION: Action>(Operation { environment }: Operation<ACTION>, lifetime: &Run, host: &Host) -> Result<Status, DeploymentError> {
    defined_in(lifetime, host, Some(&environment), async |run, definition| match ACTION {
        Action::Status => controller::status(run, definition.document(), &environment, host).await,
        Action::Update => Box::pin(controller::update(run, definition, &environment, host)).await,
    })
    .await
}

pub(super) async fn remove(Remove { environment, machine }: Remove, lifetime: &Run, host: &Host) -> Result<(Status, Option<DeploymentError>), DeploymentError> {
    declared(lifetime, host, Some(&environment), async |run, document| Box::pin(controller::remove(run, document, &environment, machine.name(), host)).await).await
}
