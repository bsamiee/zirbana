use core::str::FromStr;

use schemars::JsonSchema;
use serde::Deserialize;
use serde_with::DeserializeFromStr;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, LOCAL};
use zirbana_managed_databases::servers::Point;

use super::releases::{Review, SavedFile, reviewed};
use super::{Moment, Reply, declared};
use crate::DeploymentError;
use crate::continuity::{self, Backups, Database, removal, restoration};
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

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct BackupList {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[command(flatten)]
    pub database: Option<Database>,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct BackupTest {
    #[arg(default_value = LOCAL, help = "The environment")]
    #[serde(default)]
    pub environment: Target,
    #[arg(help = "The service the archive came from")]
    pub instance: Option<Name>,
    #[arg(help = "The database the archive holds, 0 for a key-value store")]
    pub database: Option<String>,
    #[arg(help = "Archive UUID. Use latest or omit it for the newest retained archive")]
    pub archive: Option<ArchiveId>,
    #[arg(long, value_name = "ADDRESS", help = "Capture this live database, such as app:shop/database:db or app:shop/kv:cart, instead of reading an archive")]
    pub live: Option<Address>,
    #[arg(long, help = "Use the Docker engine of this machine, such as machine:web-1, instead of the local engine")]
    pub machine: Option<Id<{ Kind::Machine }>>,
}

#[derive(Debug, Clone, Copy, Default, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String", description = "An archive UUID, or latest for the newest retained archive of the database")]
pub enum ArchiveId {
    Exact(Uuid),
    #[default]
    Latest,
}

impl FromStr for ArchiveId {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "latest" => Ok(Self::Latest),
            _ => text.parse().map(Self::Exact).map_err(|_| "expected the UUID of an archive, or latest"),
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct BackupRemove {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(help = "The service the archive came from")]
    pub instance: Name,
    #[arg(help = "The database the archive holds, 0 for a key-value store")]
    pub database: String,
    #[arg(help = "Archive UUID, as `backup list` prints it")]
    pub archive: Uuid,
    #[command(flatten)]
    #[serde(flatten)]
    pub review: Review,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct BackupRestore {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(help = "The hosted PostgreSQL service")]
    pub instance: Name,
    #[arg(help = "Backup ID of the supplier. Omit it to list the backups the supplier holds")]
    pub backup: Option<String>,
    #[arg(long, value_name = "TIME", conflicts_with = "backup", help = "Return to this time instead, as an RFC 3339 timestamp or Unix seconds")]
    pub at: Option<Moment>,
    #[command(flatten)]
    #[serde(flatten)]
    pub review: Review,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn create(BackupCreate { environment, database }: BackupCreate, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    declared(lifetime, host, Some(&environment), async |run, document| {
        let backups = Box::pin(continuity::backup(run, document, &environment, host, database.as_ref())).await?;
        reply.send_partial(backups, Backups::failures)
    })
    .await
}

pub(super) async fn list(BackupList { environment, database }: BackupList, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    declared(lifetime, host, Some(&environment), async |run, document| reply.send(&continuity::backups(run, document, &environment, host, database.as_ref()).await?)).await
}

pub(super) async fn test(request: BackupTest, lifetime: &Run, host: &Host, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    match request {
        BackupTest { environment, live: Some(address), instance: None, database: None, archive: None, machine: None } =>
            declared(lifetime, host, environment.name(), async |run, document| reply.send(&continuity::recover(run, document, &environment, host, &address).await?)).await,
        BackupTest { environment: Target::Named(environment), live: None, instance: Some(instance), database: Some(name), archive, machine } =>
            declared(lifetime, host, Some(&environment), async |run, document| {
                let (database, archive) = (Database { instance, name }, archive.unwrap_or_default());
                reply.send(&continuity::verify(run, document, &environment, host, &database, archive, machine.as_ref().map(Id::name)).await?)
            })
            .await,
        _ => Err(DeploymentError::Destination {
            name: "backup source".to_owned(),
            reason: "state the address of a live database alone, or a named environment with the service and database of an archive".to_owned(),
        }),
    }
}

pub(super) async fn remove(
    BackupRemove { environment, instance, database, archive, review: Review { apply, out } }: BackupRemove,
    lifetime: &Run,
    host: &Host,
    reply: &mut dyn Reply,
) -> Result<(), DeploymentError> {
    let out = SavedFile::vacant(host, out).await?;
    declared(lifetime, host, Some(&environment), async |run, document| {
        let plan = removal::plan(run, document, &environment, host, &Database { instance, name: database }, archive).await?;
        Box::pin(reviewed((apply, out), plan, None, run, document, host, reply)).await
    })
    .await
}

pub(super) async fn restore(
    BackupRestore { environment, instance, backup, at, review: Review { apply, out } }: BackupRestore,
    lifetime: &Run,
    host: &Host,
    reply: &mut dyn Reply,
) -> Result<(), DeploymentError> {
    let point = match (backup, at) {
        (None, None) if !apply && out.is_none() => Ok(None),
        (Some(id), None) => Ok(Some(Point::Backup(id))),
        (None, Some(Moment(at))) => Ok(Some(Point::Time(at))),
        (None, None) | (Some(_), Some(_)) =>
            Err(DeploymentError::Destination { name: instance.to_string(), reason: "state either the ID of a backup its supplier holds, or a time with `at`".to_owned() }),
    }?;
    let out = SavedFile::vacant(host, out).await?;
    declared(lifetime, host, Some(&environment), async |run, document| match point {
        None => reply.send(&Box::pin(restoration::backups(run, document, &environment, host, &instance)).await?),
        Some(point) => {
            let plan = Box::pin(restoration::plan(run, document, &environment, host, &instance, point)).await?;
            Box::pin(reviewed((apply, out), plan, None, run, document, host, reply)).await
        }
    })
    .await
}
