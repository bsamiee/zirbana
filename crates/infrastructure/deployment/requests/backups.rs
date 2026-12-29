use schemars::JsonSchema;
use serde::Deserialize;
use uuid::Uuid;
use zirbana::errors::InvalidValue;
use zirbana::names::{Key, Name};
use zirbana::reference::{Address, Id, Kind, LOCAL, Segment};
use zirbana_backup::Versions;
use zirbana_managed_databases::servers::Point;

use super::releases::{Review, reviewed};
use super::{Moment, Reply, declared, report_variants};
use crate::DeploymentError;
use crate::continuity::recovery::{self, former};
use crate::continuity::rehearsal::{self, Rehearsal};
use crate::continuity::removal::{self, Source};
use crate::continuity::{self, ArchiveId, Backups, Database, Selector, pruning, restoration, sanitized};
use crate::definition::target::Target;
use crate::host::{Host, Run};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ARCHIVES]

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct BackupCreate {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[command(flatten)]
    pub database: Option<Database>,
    #[arg(long, conflicts_with_all = ["name", "instance"], help = "Archive this declared bucket or volume address. With --sanitized, any resource that states `copies`")]
    pub resource: Option<Address>,
    #[arg(long, conflicts_with_all = ["name", "instance"], help = "Make archives without what `copies` of each resource leaves out, from which checkouts and previews start")]
    #[serde(default)]
    pub sanitized: bool,
}

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct BackupList {
    #[arg(help = "The named environment")]
    pub environment: Name,
    #[command(flatten)]
    pub database: Option<Database>,
    #[arg(long, conflicts_with_all = ["name", "instance"], help = "List archives of this bucket or volume address. With --sanitized, of any resource that states `copies`")]
    pub resource: Option<Address>,
    #[arg(long, conflicts_with_all = ["name", "instance"], help = "List the sanitized archives")]
    #[serde(default)]
    pub sanitized: bool,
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
    #[arg(long, conflicts_with_all = ["instance", "database", "positional_archive"], requires = "archive", help = "Address of an archived bucket or volume, or with --sanitized of any resource")]
    pub resource: Option<Address>,
    #[arg(long, requires = "resource", help = "Remove a sanitized archive")]
    #[serde(default)]
    pub sanitized: bool,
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
    Archives(Option<(Selector, ArchiveId)>),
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
    Receipt(crate::releases::runs::RunHandle),
    Plan(removal::Removal),
    ArchiveRemoved(removal::Removed),
} Recorded);

report_variants!(RestoreReport {
    Receipt(crate::releases::runs::RunHandle),
    Plan(recovery::Restoration),
    DataRestored(recovery::Restored),
    HostedPlan(restoration::Restoration),
    Restored(restoration::Restored),
    HostedBackups(restoration::Restorable),
} Recorded);

report_variants!(ForgetReport {
    Receipt(crate::releases::runs::RunHandle),
    Plan(former::Plan),
    FormerDataRemoved(former::Forgotten),
} Recorded);

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ARCHIVES]

pub(super) async fn create(BackupCreate { environment, database, resource, sanitized }: BackupCreate, lifetime: &Run, host: &Host, reply: &mut dyn Reply<BackupCreate>) -> Result<(), DeploymentError> {
    declared(lifetime, host, Some(&environment), async |run, document| {
        let backups = if sanitized {
            Box::pin(sanitized::create(run, document, &environment, host, resource.as_ref())).await
        } else {
            Box::pin(continuity::backup(run, document, &environment, host, selected(database, resource).as_ref())).await
        }?;
        reply.send_partial(backups, Backups::failures)
    })
    .await
}

pub(super) async fn list(BackupList { environment, database, resource, sanitized, versions }: BackupList, lifetime: &Run, host: &Host) -> Result<Backups, DeploymentError> {
    declared(lifetime, host, Some(&environment), async |run, document| {
        let versions = if versions { Versions::All } else { Versions::Current };
        if sanitized {
            sanitized::list(run, document, &environment, host, resource.as_ref(), versions).await
        } else {
            continuity::backups(run, document, &environment, host, selected(database, resource).as_ref(), versions).await
        }
    })
    .await
}

pub(super) async fn test(request: BackupTest, lifetime: &Run, host: &Host) -> Result<Rehearsal, DeploymentError> {
    let BackupTest { environment, instance, database, archive, positional_archive, resource, live, machine } = request;
    let requested = archive.or(positional_archive);
    let named = instance.zip(database).map(|(instance, name)| Database { instance, name });
    declared(lifetime, host, environment.name(), async |run, document| match (&environment, live, selected(named, resource)) {
        (_, Some(address), None) if requested.is_none() && machine.is_none() => rehearsal::recover(run, document, &environment, host, &address).await,
        (Target::Named(environment), None, Some(selector)) => {
            let archive = (&requested.unwrap_or_default(), Uuid::new_v4());
            Box::pin(rehearsal::verify(run, document, environment, host, &selector, archive, machine.as_ref().map(Id::name))).await
        }
        _ => Err(DeploymentError::Destination { name: "backup source".to_owned(), reason: "use --live alone, or name an environment with a service and database or a --resource address".to_owned() }),
    })
    .await
}

pub(super) async fn remove(
    BackupRemove { environment, instance, database, archive, positional_archive, resource, sanitized, review }: BackupRemove,
    lifetime: &Run,
    host: &Host,
    reply: &mut dyn Reply<BackupRemove>,
) -> Result<(), DeploymentError> {
    let (source, selected) = match (instance, database, resource, archive, positional_archive) {
        (Some(instance), Some(name), None, Some(archive), None) | (Some(instance), Some(name), None, None, Some(archive)) if !sanitized =>
            Ok((Source::Original(Selector::Database(Database { instance, name })), archive)),
        (None, None, Some(resource), Some(archive), None) => Ok((if sanitized { Source::Sanitized(resource) } else { Source::Original(Selector::Resource(resource)) }, archive)),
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
        ((None, None, None), (None, None | Some(ArchiveId::Latest), None), _) => RestoreSelection::Archives(None),
        ((None, None, Some(address)), (None, archive, None), _) => {
            match address.segments() {
                [Segment::Volume(_)] => Ok(()),
                [Segment::Bucket(name)] => Name::try_new(name.as_ref()).map(drop),
                [Segment::App(_), Segment::Bucket(key)] => Key::try_new(key.as_ref()).map(drop),
                _ => Err(InvalidValue::withheld("a volume, named bucket or app bucket address")),
            }
            .map_err(|error| DeploymentError::Destination { name: address.to_string(), reason: format!("expected {}", error.expected) })?;
            RestoreSelection::Archives(Some((Selector::Resource(address), archive.unwrap_or_default())))
        }
        ((Some(instance), Some(name), None), (None, archive, None), _) => RestoreSelection::Archives(Some((Selector::Database(Database { instance, name }), archive.unwrap_or_default()))),
        ((Some(instance), Some(name), None), (Some(id), None, None), _) => {
            let archive = id.parse().map_err(|reason: &str| DeploymentError::Destination { name: id, reason: reason.to_owned() })?;
            RestoreSelection::Archives(Some((Selector::Database(Database { instance, name }), archive)))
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
        RestoreSelection::Archives(selection) => {
            let plan = Box::pin(recovery::plan(run, document, &environment, host, selection, keep_until)).await?;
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
        let plan = Box::pin(former::plan(run, document, &environment, host, id)).await?;
        Box::pin(reviewed(mode, plan, None, run, document, host, reply)).await
    })
    .await
}

// --- [SELECTION]

fn selected(database: Option<Database>, resource: Option<Address>) -> Option<Selector> { database.map(Selector::Database).or(resource.map(Selector::Resource)) }
