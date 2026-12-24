use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, LOCAL};

use super::{ArchiveId, Effect, Reply, Request, defined};
use crate::DeploymentError;
use crate::continuity::{self, Database};
use crate::host::{Host, Run};
use crate::plan::Target;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct BackupCreate {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[command(flatten)]
    pub database: Option<Database>,
}

#[async_trait(?Send)]
impl Request for BackupCreate {
    const NAME: &'static str = "backup create";
    const ABOUT: &'static str = "Capture PostgreSQL databases and publish them to the declared backup bucket";
    const EFFECT: Effect = Effect::Create;

    fn environment(&self) -> Option<&Name> { Some(&self.environment) }

    async fn answer(self, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        defined(lifetime, host, async |run, definition| {
            let backups = Box::pin(continuity::backup(run, definition.document(), &self.environment, host, self.database.as_ref())).await?;
            reply.send_partial(backups, |backups| backups.failure())
        })
        .await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct BackupList {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[command(flatten)]
    pub database: Option<Database>,
}

#[async_trait(?Send)]
impl Request for BackupList {
    const NAME: &'static str = "backup list";
    const ABOUT: &'static str = "List archives for the environment, including databases removed from the definition";
    const EFFECT: Effect = Effect::Read;

    fn environment(&self) -> Option<&Name> { Some(&self.environment) }

    async fn answer(self, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        defined(lifetime, host, async |run, definition| reply.send(&continuity::backups(run, definition.document(), &self.environment, host, self.database.as_ref()).await?)).await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct BackupTest {
    #[arg(default_value = LOCAL, help = "The environment")]
    #[serde(default)]
    pub environment: Target,
    #[arg(help = "The PostgreSQL service the archive came from")]
    pub instance: Option<Name>,
    #[arg(help = "The database the archive holds")]
    pub database: Option<String>,
    #[arg(help = "Archive UUID. Use latest or omit it for the newest retained archive")]
    pub archive: Option<ArchiveId>,
    #[arg(long, value_name = "ADDRESS", help = "Capture this live database, such as app:shop/database:db, instead of reading an archive")]
    pub live: Option<Address>,
    #[arg(long, help = "Use the Docker engine of this machine, such as machine:web-1, instead of the local engine")]
    pub machine: Option<Id<{ Kind::Machine }>>,
}

#[async_trait(?Send)]
impl Request for BackupTest {
    const NAME: &'static str = "backup test";
    const ABOUT: &'static str = "Restore an archive or a live database into a temporary PostgreSQL instance and compare its inventory";
    const EFFECT: Effect = Effect::Create;

    fn environment(&self) -> Option<&Name> { self.environment.name() }

    async fn answer(self, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        match self {
            Self { environment, live: Some(request), instance: None, database: None, archive: None, machine: None } =>
                defined(lifetime, host, async |run, definition| reply.send(&continuity::recover(run, definition.document(), &environment, host, &request).await?)).await,
            Self { environment: Target::Named(environment), live: None, instance: Some(instance), database: Some(name), archive, machine } =>
                defined(lifetime, host, async |run, definition| {
                    let recovered =
                        continuity::verify(run, definition.document(), &environment, host, &Database { instance, name }, archive.unwrap_or_default(), machine.as_ref().map(Id::name)).await?;
                    reply.send(&recovered)
                })
                .await,
            _ => Err(DeploymentError::Destination {
                name: "backup source".to_owned(),
                reason: "select a live database request or name the deployed environment, PostgreSQL service and database for an archive".to_owned(),
            }),
        }
    }
}
