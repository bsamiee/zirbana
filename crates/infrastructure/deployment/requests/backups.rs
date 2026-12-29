use core::{fmt, str::FromStr};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::DeserializeFromStr;
use uuid::Uuid;
use zirbana::errors::InvalidValue;
use zirbana::names::{Key, Name};
use zirbana::reference::{Address, Id, Kind, LOCAL, Segment};
use zirbana_managed_databases::servers::Point;

use super::releases::{Review, reviewed};
use super::{Moment, Reply, declared, report_variants};
use crate::DeploymentError;
use crate::continuity::{self, Backups, Database, data, pruning, removal, restoration, service_restore};
use crate::host::{Host, Run};
use crate::plan::Target;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ARCHIVES]

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct BackupCreate {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[command(flatten)]
    pub database: Option<Database>,
    #[arg(long, conflicts_with_all = ["name", "instance"], help = "Archive this declared bucket or volume address")]
    pub resource: Option<Address>,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct BackupList {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[command(flatten)]
    pub database: Option<Database>,
    #[arg(long, conflicts_with_all = ["name", "instance"], help = "List archives of this bucket or volume address")]
    pub resource: Option<Address>,
    #[arg(long, help = "Include older versions, including archives hidden by a delete marker")]
    #[serde(default)]
    pub versions: bool,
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
    #[arg(help = "Archive UUID or UUID@VERSION. Omit it for the latest archive")]
    #[serde(skip)]
    pub positional_archive: Option<ArchiveId>,
    #[arg(long, conflicts_with_all = ["positional_archive", "live"], help = "Archive UUID, UUID@VERSION or latest")]
    pub archive: Option<ArchiveId>,
    #[arg(long, conflicts_with_all = ["instance", "database", "positional_archive", "live"], help = "Rehearse a named volume or self-hosted bucket")]
    pub resource: Option<Address>,
    #[arg(long, value_name = "ADDRESS", help = "Capture this live database, such as app:shop/database:db or app:shop/kv:cart, instead of reading an archive")]
    pub live: Option<Address>,
    #[arg(long, help = "Use this machine for a database or volume rehearsal. Buckets use a temporary bucket on their own server")]
    pub machine: Option<Id<{ Kind::Machine }>>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Verification {
    Database(Box<continuity::Recovery>),
    Resource { resource: Address, archive: Uuid, version: Option<String>, machine: Option<Name>, bytes: u64 },
}

impl fmt::Display for Verification {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Database(recovery) => recovery.fmt(out),
            Self::Resource { resource, archive, version, machine, bytes } => {
                write!(out, "Restored {resource} from archive {archive}")?;
                version.iter().try_for_each(|version| write!(out, "@{version}"))?;
                machine.iter().try_for_each(|machine| write!(out, " on {machine}"))?;
                writeln!(out, " in temporary storage. Verified {bytes} archive bytes")
            }
        }
    }
}

#[derive(Debug, Clone, Default, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String", description = "Archive UUID, UUID@VERSION or latest")]
pub enum ArchiveId {
    Exact {
        id: Uuid,
        version: Option<String>,
    },
    #[default]
    Latest,
}

impl FromStr for ArchiveId {
    type Err = &'static str;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match (text, text.split_once('@')) {
            ("latest", _) => Ok(Self::Latest),
            (_, Some((_, ""))) => Err("expected an archive version after @"),
            (_, versioned) => {
                let (id, version) = versioned.map_or((text, None), |(id, version)| (id, Some(version.to_owned())));
                id.parse().map(|id| Self::Exact { id, version }).map_err(|_| "expected an archive UUID, UUID@VERSION or latest")
            }
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct BackupRemove {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(help = "The service the archive came from")]
    pub instance: Option<Name>,
    #[arg(help = "The database the archive holds, 0 for a key-value store")]
    pub database: Option<String>,
    #[arg(help = "Archive UUID or UUID@VERSION from backup list")]
    #[serde(skip)]
    pub positional_archive: Option<ArchiveId>,
    #[arg(long, help = "Archive UUID or UUID@VERSION from backup list")]
    pub archive: Option<ArchiveId>,
    #[arg(long, conflicts_with_all = ["instance", "database", "positional_archive"], requires = "archive", help = "Address of an archived bucket or volume")]
    pub resource: Option<Address>,
    #[command(flatten)]
    #[serde(flatten)]
    pub review: Review,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct BackupPrune {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(long, help = "Delete expired scheduled archives and abort unfinished uploads")]
    #[serde(default)]
    pub apply: bool,
}

// --- [RECOVERY]

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct BackupRestore {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(help = "Service name. With no target, use pending machine recovery selections or, when none remain, the latest copies of all covered self-hosted databases and key-value stores")]
    pub instance: Option<Name>,
    #[arg(help = "Hosted backup ID or, with --database, an archive ID. A hosted service alone lists its backups")]
    pub backup: Option<String>,
    #[arg(long, value_name = "TIME", requires = "instance", conflicts_with = "backup", help = "Restore a hosted service to this time in RFC 3339 or Unix seconds")]
    pub at: Option<Moment>,
    #[arg(long, requires = "instance", conflicts_with_all = ["at", "resource"], help = "The database to restore. Use 0 for the entire key-value store")]
    pub database: Option<String>,
    #[arg(
        long,
        conflicts_with_all = ["instance", "backup", "at", "database"],
        help = "Restore volume:NAME, bucket:NAME or app:APP/bucket:KEY. Pause bucket writers and review write conditions. Metadata and tags can change without a new ETag"
    )]
    pub resource: Option<Address>,
    #[arg(long, conflicts_with_all = ["backup", "at"], help = "Choose UUID, UUID@VERSION or latest (default). Pending restores and recoveries keep the selected version for latest or the same UUID")]
    pub archive: Option<ArchiveId>,
    #[arg(long, value_name = "TIME", conflicts_with = "at", help = "Keep former self-hosted data until this future RFC 3339 timestamp or Unix time in seconds. Required without a backup schedule")]
    pub keep_until: Option<Moment>,
    #[command(flatten)]
    #[serde(flatten)]
    pub review: Review,
}

enum RestoreSelection {
    Services(Option<(Database, ArchiveId)>),
    Resource(Address, ArchiveId),
    Hosted(Name, Point),
    HostedBackups(Name),
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct BackupForget {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[arg(help = "Restore UUID whose retained former data can be removed")]
    pub id: Uuid,
    #[command(flatten)]
    #[serde(flatten)]
    pub review: Review,
}

// --- [REPORTS]

report_variants!(RemoveReport {
    Receipt(crate::runs::RunHandle),
    Plan(removal::Removal),
    ArchiveRemoved(removal::Removed),
} Recorded);

report_variants!(RestoreReport {
    Receipt(crate::runs::RunHandle),
    LocalPlan(service_restore::Restoration),
    ServiceRestored(service_restore::Restored),
    ResourcePlan(continuity::DataRestoration),
    ResourceRestored(continuity::DataRestored),
    HostedPlan(restoration::Restoration),
    Restored(restoration::Restored),
    HostedBackups(restoration::Restorable),
} Recorded);

report_variants!(ForgetReport {
    Receipt(crate::runs::RunHandle),
    Plan(service_restore::FormerData),
    FormerDataRemoved(service_restore::Forgotten),
} Recorded);

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ARCHIVES]

pub(super) async fn create(BackupCreate { environment, database, resource }: BackupCreate, lifetime: &Run, host: &Host, reply: &mut dyn Reply<BackupCreate>) -> Result<(), DeploymentError> {
    declared(lifetime, host, Some(&environment), async |run, document| {
        let backups = Box::pin(continuity::backup(run, document, &environment, host, database.as_ref(), resource.as_ref())).await?;
        reply.send_partial(backups, Backups::failures)
    })
    .await
}

pub(super) async fn list(BackupList { environment, database, resource, versions }: BackupList, lifetime: &Run, host: &Host) -> Result<Backups, DeploymentError> {
    declared(lifetime, host, Some(&environment), async |run, document| continuity::backups(run, document, &environment, host, database.as_ref(), resource.as_ref(), versions).await).await
}

pub(super) async fn test(request: BackupTest, lifetime: &Run, host: &Host) -> Result<Verification, DeploymentError> {
    let BackupTest { environment, instance, database, archive, positional_archive, resource, live, machine } = request;
    let selected = archive.or(positional_archive);
    declared(lifetime, host, environment.name(), async |run, document| {
        let machine = machine.as_ref().map(Id::name);
        let recovery = match (&environment, live, resource, instance, database) {
            (_, Some(address), None, None, None) if selected.is_none() && machine.is_none() => continuity::recover(run, document, &environment, host, &address).await?,
            (Target::Named(environment), None, None, Some(instance), Some(name)) =>
                continuity::verify(run, document, environment, host, &Database { instance, name }, selected.unwrap_or_default(), machine).await?,
            (Target::Named(environment), None, Some(resource), None, None) => {
                let (verified, machine) = Box::pin(data::rehearsal::verify(run, document, environment, host, &resource, selected.unwrap_or_default(), machine)).await?;
                return Ok(Verification::Resource { resource, archive: verified.id, version: verified.version, machine, bytes: verified.bytes });
            }
            _ =>
                return Err(DeploymentError::Destination {
                    name: "backup source".to_owned(),
                    reason: "use --live alone, or name an environment with a service and database or a --resource address".to_owned(),
                }),
        };
        Ok(Verification::Database(Box::new(recovery)))
    })
    .await
}

pub(super) async fn remove(
    BackupRemove { environment, instance, database, archive, positional_archive, resource, review }: BackupRemove,
    lifetime: &Run,
    host: &Host,
    reply: &mut dyn Reply<BackupRemove>,
) -> Result<(), DeploymentError> {
    let (source, selected) = match (instance, database, resource, archive, positional_archive) {
        (Some(instance), Some(name), None, Some(archive), None) | (Some(instance), Some(name), None, None, Some(archive)) => Ok((removal::Source::Database(Database { instance, name }), archive)),
        (None, None, Some(resource), Some(archive), None) => Ok((removal::Source::Resource(resource), archive)),
        _ => Err(DeploymentError::Destination { name: environment.to_string(), reason: "name a service and database with an archive UUID, or use --resource with --archive".to_owned() }),
    }?;
    let mode = review.resolve(host).await?;
    declared(lifetime, host, Some(&environment), async |run, document| {
        let (id, version) = match selected {
            ArchiveId::Exact { id, version } => Ok((id, version)),
            ArchiveId::Latest => Err(DeploymentError::Destination { name: environment.to_string(), reason: "choose a specific archive UUID or UUID@VERSION to remove".to_owned() }),
        }?;
        let plan = removal::plan(run, document, &environment, host, &source, id, version.as_deref()).await?;
        Box::pin(reviewed(mode, plan, None, run, document, host, reply)).await
    })
    .await
}

pub(super) async fn prune(BackupPrune { environment, apply }: BackupPrune, lifetime: &Run, host: &Host, reply: &mut dyn Reply<BackupPrune>) -> Result<(), DeploymentError> {
    declared(lifetime, host, Some(&environment), async |run, document| {
        let pruned = pruning::prune(run, document, &environment, host, apply).await?;
        reply.send_partial(pruned, pruning::Pruned::failures)
    })
    .await
}

// --- [RECOVERY]

pub(super) async fn restore(request: BackupRestore, lifetime: &Run, host: &Host, reply: &mut dyn Reply<BackupRestore>) -> Result<(), DeploymentError> {
    let BackupRestore { environment, keep_until, review, .. } = request;
    let target = (request.instance, request.database, request.resource);
    let source = (request.backup, request.archive, request.at);
    let selection = match (target, source, keep_until) {
        ((None, None, None), (None, None | Some(ArchiveId::Latest), None), _) => RestoreSelection::Services(None),
        ((None, None, Some(address)), (None, archive, None), _) => {
            match address.segments() {
                [Segment::Volume(_)] => Ok(()),
                [Segment::Bucket(name)] => Name::try_new(name.as_ref()).map(drop),
                [Segment::App(_), Segment::Bucket(key)] => Key::try_new(key.as_ref()).map(drop),
                _ => Err(InvalidValue::withheld("a volume, named bucket or app bucket address")),
            }
            .map_err(|error| DeploymentError::Destination { name: address.to_string(), reason: format!("expected {}", error.expected) })?;
            RestoreSelection::Resource(address, archive.unwrap_or_default())
        }
        ((Some(instance), Some(name), None), (None, archive, None), _) => RestoreSelection::Services(Some((Database { instance, name }, archive.unwrap_or_default()))),
        ((Some(instance), Some(name), None), (Some(id), None, None), _) => {
            let archive = id.parse().map_err(|reason: &str| DeploymentError::Destination { name: id, reason: reason.to_owned() })?;
            RestoreSelection::Services(Some((Database { instance, name }, archive)))
        }
        ((Some(instance), None, None), (Some(id), None, None), None) => RestoreSelection::Hosted(instance, Point::Backup(id)),
        ((Some(instance), None, None), (None, None, Some(Moment(at))), None) => RestoreSelection::Hosted(instance, Point::Time(at)),
        ((Some(instance), None, None), (None, None, None), None) if !review.apply && review.out.is_none() => RestoreSelection::HostedBackups(instance),
        ((Some(instance), None, None), (_, None, _), None) =>
            return Err(DeploymentError::Destination { name: instance.to_string(), reason: "state a supplier backup ID or a time with --at".to_owned() }),
        _ =>
            return Err(DeploymentError::Destination {
                name: environment.to_string(),
                reason: "choose a service with --database, a bucket or volume with --resource, or a hosted service and backup point".to_owned(),
            }),
    };
    let mode = review.resolve(host).await?;
    let keep_until = keep_until.map(|Moment(at)| at);
    declared(lifetime, host, Some(&environment), async |run, document| match selection {
        RestoreSelection::Resource(address, archive) => {
            let plan = Box::pin(data::restore_plan(run, document, &environment, host, &address, archive, keep_until)).await?;
            Box::pin(reviewed(mode, plan, None, run, document, host, reply)).await
        }
        RestoreSelection::Services(selected) => {
            let plan = Box::pin(service_restore::plan(run, document, &environment, host, selected, keep_until)).await?;
            Box::pin(reviewed(mode, plan, None, run, document, host, reply)).await
        }
        RestoreSelection::Hosted(instance, point) => {
            let plan = Box::pin(restoration::plan(run, document, &environment, host, &instance, point)).await?;
            Box::pin(reviewed(mode, plan, None, run, document, host, reply)).await
        }
        RestoreSelection::HostedBackups(instance) => reply.send(&RestoreReport::HostedBackups(&Box::pin(restoration::backups(run, document, &environment, host, &instance)).await?)),
    })
    .await
}

pub(super) async fn forget(BackupForget { environment, id, review }: BackupForget, lifetime: &Run, host: &Host, reply: &mut dyn Reply<BackupForget>) -> Result<(), DeploymentError> {
    let mode = review.resolve(host).await?;
    declared(lifetime, host, Some(&environment), async |run, document| {
        let plan = Box::pin(service_restore::former(run, document, &environment, host, id)).await?;

        Box::pin(reviewed(mode, plan, None, run, document, host, reply)).await
    })
    .await
}
