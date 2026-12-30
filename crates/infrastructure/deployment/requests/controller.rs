use core::marker::ConstParamTy;
use core::num::NonZero;
use std::path::PathBuf;

use schemars::JsonSchema;
use serde::Deserialize;
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Id, Kind};

use super::{Answered, Declaration, Operation, Reply, Single, declared, defined, operations};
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

impl Operation for Install {
    type Answer<'answer> = Single<Status>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let environment = self.environment.clone();
        reply.send(&defined(lifetime, host, Some(&environment), async |run, definition| Box::pin(controller::install(run, definition, host, self)).await).await?)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ConstParamTy, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum Action {
    Status,
    Update,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Controllers<const ACTION: Action> {
    #[arg(help = "The environment whose controllers to inspect or update")]
    pub environment: Name,
}

impl<const ACTION: Action> Operation for Controllers<ACTION>
where Self: Declaration
{
    type Answer<'answer> = Single<Status>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment } = self;
        reply.send(
            &defined(lifetime, host, Some(&environment), async |run, definition| match ACTION {
                Action::Status => controller::status(run, definition.document(), &environment, host).await,
                Action::Update => Box::pin(controller::update(run, definition, &environment, host)).await,
            })
            .await?,
        )
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct Remove {
    #[arg(help = "The environment whose controller to remove")]
    pub environment: Name,
    #[arg(help = "The controller machine, such as machine:operations")]
    pub machine: Id<{ Kind::Machine }>,
}

impl Operation for Remove {
    type Answer<'answer> = Single<Status>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, machine } = self;
        let (report, failures) = declared(lifetime, host, Some(&environment), async |run, document| Box::pin(controller::remove(run, document, &environment, &machine, host)).await).await?;
        reply.send_partial(report, |_| failures)
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    controller install: Change Install, "Install a controller on a declared Linux machine, and ask the other controllers to follow with its engine and definition";
    controller status: Read Controllers<{ Action::Status }>, "Show the controllers, their leader and engine versions, what is short of copies or machines, and the apps that wait for an import";
    controller update: Change Controllers<{ Action::Update }>, "Ask all installed controllers to run this engine and definition, in place of those of the last installation or update";
    controller remove: Change Remove, "Withdraw a machine’s controller and remove its service";
}
