use clap::ArgGroup;
use schemars::JsonSchema;
use serde::Deserialize;
use zirbana::names::Name;

use super::{ArchiveId, Reply, Request, defined};
use crate::DeploymentError;
use crate::continuity::{self, BackupError, Database};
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

impl Request for BackupCreate {
    const NAME: &'static str = "backup create";
    const ABOUT: &'static str = "Capture PostgreSQL databases and publish them to the declared backup bucket";

    async fn answer(self, lifetime: &mut Run, host: &Host, reply: &mut impl Reply) -> Result<(), DeploymentError> {
        defined(lifetime, host, async |run, definition| match Box::pin(continuity::backup(run, definition.document(), &self.environment, host, self.database.as_ref())).await {
            Err(DeploymentError::Backup(BackupError::Independent(backups))) => reply.send_partial(&backups, [DeploymentError::Unresolved("database backups")]),
            backups => reply.send(&backups?),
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

impl Request for BackupList {
    const NAME: &'static str = "backup list";
    const ABOUT: &'static str = "List archives for the environment, including databases removed from the definition";

    async fn answer(self, lifetime: &mut Run, host: &Host, reply: &mut impl Reply) -> Result<(), DeploymentError> {
        defined(lifetime, host, async |run, definition| reply.send(&continuity::backups(run, definition.document(), &self.environment, host, self.database.as_ref()).await?)).await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[command(group(ArgGroup::new("source").required(true).args(["instance", "live"])))]
#[serde(deny_unknown_fields)]
pub struct BackupTest {
    #[arg(help = "The environment")]
    #[serde(default)]
    pub environment: Target,
    #[arg(requires = "database", help = "The PostgreSQL service the archive came from")]
    #[schemars(description = "The PostgreSQL service the archive came from")]
    pub instance: Option<Name>,
    #[arg(help = "The database the archive holds")]
    #[schemars(description = "The database the archive holds")]
    pub database: Option<String>,
    #[arg(default_value = ArchiveId::LATEST, help = "Archive UUID, or latest for the newest retained archive of this database")]
    #[serde(default)]
    pub archive: ArchiveId,
    #[arg(long, value_name = "APP.REQUEST", help = "Capture this live database request instead of reading an archive")]
    #[schemars(description = "Capture this live database request, as app.request, instead of reading an archive")]
    pub live: Option<String>,
    #[arg(long, conflicts_with = "live", help = "Use a named machine's Docker engine instead of the local engine")]
    #[schemars(description = "Use a named machine's Docker engine instead of the local engine")]
    pub machine: Option<Name>,
}

impl Request for BackupTest {
    const NAME: &'static str = "backup test";
    const ABOUT: &'static str = "Restore an archive or a live database into a temporary PostgreSQL instance and compare its inventory";

    async fn answer(self, lifetime: &mut Run, host: &Host, reply: &mut impl Reply) -> Result<(), DeploymentError> {
        let Self { environment, instance, database, archive, live, machine } = self;
        defined(lifetime, host, async |run, definition| {
            let document = definition.document();
            let recovered = match (live, environment, instance.zip(database)) {
                (Some(request), environment, None) => continuity::recover(run, document, &environment, host, &request).await?,
                (None, Target::Named(environment), Some((instance, name))) => continuity::verify(run, document, &environment, host, &Database { instance, name }, archive, machine.as_ref()).await?,
                _ => return Err(DeploymentError::Destination { name: "archive".to_owned(), reason: "name a live request, or a deployed environment with its service and database".to_owned() }),
            };
            reply.send(&recovered)
        })
        .await
    }
}
