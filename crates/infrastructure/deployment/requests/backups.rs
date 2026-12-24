use async_trait::async_trait;
use clap::ArgGroup;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use zirbana::names::Name;
use zirbana::reference::LOCAL;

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

#[async_trait(?Send)]
impl Request for BackupCreate {
    const NAME: &'static str = "backup create";
    const ABOUT: &'static str = "Capture PostgreSQL databases and publish them to the declared backup bucket";

    async fn answer(self, lifetime: &mut Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        defined(lifetime, host, async |run, definition| match Box::pin(continuity::backup(run, definition.document(), &self.environment, host, self.database.as_ref())).await {
            Err(DeploymentError::Backup(BackupError::Independent(backups))) => {
                let sent = reply.send(&backups).err();
                DeploymentError::all(sent.into_iter().chain([BackupError::Independent(backups).into()]))
            }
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

#[async_trait(?Send)]
impl Request for BackupList {
    const NAME: &'static str = "backup list";
    const ABOUT: &'static str = "List archives for the environment, including databases removed from the definition";

    async fn answer(self, lifetime: &mut Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        defined(lifetime, host, async |run, definition| reply.send(&continuity::backups(run, definition.document(), &self.environment, host, self.database.as_ref()).await?)).await
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[command(group(ArgGroup::new("source").required(true).args(["instance", "live"])))]
#[serde(deny_unknown_fields)]
#[schemars(extend("oneOf" = json!([
    {
        "required": ["live"],
        "properties": {
            "live": { "type": "string" },
            "instance": { "type": "null" },
            "database": { "type": "null" },
            "archive": { "type": "null" },
            "machine": { "type": "null" }
        }
    },
    {
        "required": ["environment", "instance", "database"],
        "properties": {
            "environment": { "not": { "const": LOCAL } },
            "instance": { "type": "string" },
            "database": { "type": "string" },
            "live": { "type": "null" }
        }
    }
])))]
pub struct BackupTest {
    #[arg(default_value = LOCAL, help = "The environment")]
    #[serde(default)]
    pub environment: Target,
    #[arg(requires_all = ["environment", "database"], help = "The PostgreSQL service the archive came from")]
    #[schemars(description = "The PostgreSQL service the archive came from")]
    pub instance: Option<Name>,
    #[arg(requires = "instance", help = "The database the archive holds")]
    #[schemars(description = "The database the archive holds")]
    pub database: Option<String>,
    #[arg(requires = "instance", help = "Archive UUID. Use latest or omit it for the newest retained archive")]
    pub archive: Option<ArchiveId>,
    #[arg(long, value_name = "APP.REQUEST", help = "Capture this live database request instead of reading an archive")]
    #[schemars(description = "Capture this live database request, as app.request, instead of reading an archive")]
    pub live: Option<String>,
    #[arg(long, requires = "instance", help = "Use a named machine's Docker engine instead of the local engine")]
    #[schemars(description = "Use a named machine's Docker engine instead of the local engine")]
    pub machine: Option<Name>,
}

#[async_trait(?Send)]
impl Request for BackupTest {
    const NAME: &'static str = "backup test";
    const ABOUT: &'static str = "Restore an archive or a live database into a temporary PostgreSQL instance and compare its inventory";

    async fn answer(self, lifetime: &mut Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        let Self { environment, instance, database, archive, live, machine } = self;
        match (environment, live, instance, database, archive, machine) {
            (environment, Some(request), None, None, None, None) =>
                defined(lifetime, host, async |run, definition| reply.send(&continuity::recover(run, definition.document(), &environment, host, &request).await?)).await,
            (Target::Named(environment), None, Some(instance), Some(name), archive, machine) =>
                defined(lifetime, host, async |run, definition| {
                    let recovered = continuity::verify(run, definition.document(), &environment, host, &Database { instance, name }, archive.unwrap_or_default(), machine.as_ref()).await?;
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
