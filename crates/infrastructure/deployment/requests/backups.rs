use std::collections::BTreeSet;

use schemars::JsonSchema;
use serde::Deserialize;
use uuid::Uuid;
use zirbana::errors::InvalidValue;
use zirbana::names::{Key, Name};
use zirbana::reference::{Address, Id, Kind, LOCAL, Segment};
use zirbana_backup::{ArchiveId, InvalidArchiveId, Selection, Versions};
use zirbana_managed_databases::servers::Point;
use zirbana_postgres::pgbackrest;

use super::releases::{Review, reviewed};
use super::{Answered, Moment, Operation, Reply, Single, declared, operations, report_variants};
use crate::continuity::recovery::{self, Extent, RestorePoint, former, server};
use crate::continuity::rehearsal::{self, Rehearsal};
use crate::continuity::removal::{self, Source};
use crate::continuity::{self, Backups, Selector, pruning, restoration, sanitized};
use crate::definition::target::Target;
use crate::host::{Host, Run};
use crate::state::work::continuity::{Database, Restoration};
use crate::state::work::recovery::ServerReturn;
use crate::{DeploymentError, RunHandle};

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
    #[arg(
        long,
        conflicts_with_all = ["name", "instance"],
        help = "Make archives for checkouts and previews, without what `copies` of each resource leaves out. A supplier bills a temporary copy of a PostgreSQL server until its rows are archived"
    )]
    #[serde(default)]
    pub sanitized: bool,
}

impl Operation for BackupCreate {
    type Answer<'answer> = Single<Backups>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, database, resource, sanitized } = self;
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

impl Operation for BackupList {
    type Answer<'answer> = Single<Backups>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, database, resource, sanitized, versions } = self;
        reply.send(
            &declared(lifetime, host, Some(&environment), async |run, document| {
                let versions = if versions { Versions::All } else { Versions::Current };
                if sanitized {
                    sanitized::list(run, document, &environment, host, resource.as_ref(), versions).await
                } else {
                    continuity::list(run, document, &environment, host, selected(database, resource).as_ref(), versions).await
                }
            })
            .await?,
        )
    }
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
    pub positional_archive: Option<Selection>,
    #[arg(long, conflicts_with_all = ["positional_archive", "live"], help = "Archive UUID, UUID@VERSION or latest")]
    pub archive: Option<Selection>,
    #[arg(long, conflicts_with_all = ["instance", "database", "positional_archive", "live"], help = "Rehearse a named volume or self-hosted bucket")]
    pub resource: Option<Address>,
    #[arg(
        long,
        value_name = "TIME",
        requires = "database",
        conflicts_with_all = ["positional_archive", "archive", "resource", "live", "machine"],
        help = "Return a copy of this database to a time in RFC 3339 or Unix seconds from its continuous archive, beside its server"
    )]
    pub at: Option<Moment>,
    #[arg(long, value_name = "NUMBER", requires = "at", help = "Timeline to follow where several lead to that time, as `backup list` numbers them")]
    pub timeline: Option<u32>,
    #[arg(long, value_name = "ADDRESS", help = "Capture this live database, such as app:shop/database:db or app:shop/kv:cart, instead of reading an archive")]
    pub live: Option<Address>,
    #[arg(long, help = "Use this machine for a database or volume rehearsal. Buckets use a temporary bucket on their own server")]
    pub machine: Option<Id<{ Kind::Machine }>>,
}

impl Operation for BackupTest {
    type Answer<'answer> = Single<Rehearsal>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, instance, database, archive, positional_archive, resource, at, timeline, live, machine } = self;
        let requested = archive.or(positional_archive);
        let named = instance.zip(database).map(|(instance, name)| Database { instance: instance.into(), name });
        reply.send(
            &declared(lifetime, host, environment.name(), async |run, document| match (&environment, live, selected(named, resource), at) {
                (Target::Named(environment), None, Some(Selector::Database(database)), Some(Moment(at))) if requested.is_none() && machine.is_none() =>
                    Box::pin(rehearsal::replay(run, document, environment, host, database, (at, timeline))).await,
                (_, Some(address), None, None) if requested.is_none() && machine.is_none() => rehearsal::recover(run, document, &environment, host, &address).await,
                (Target::Named(environment), None, Some(selector), None) =>
                    Box::pin(rehearsal::verify(run, document, environment, host, &selector, &requested.unwrap_or_default(), machine.as_ref().map(Id::name))).await,
                _ => Err(DeploymentError::Destination {
                    name: "backup source".to_owned(),
                    reason: "use --live alone, name an environment with a service and database or a --resource address, or a database with --at".to_owned(),
                }),
            })
            .await?,
        )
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
    #[arg(long, conflicts_with_all = ["instance", "database", "positional_archive"], requires = "archive", help = "Address of an archived bucket or volume, or with --sanitized of any resource")]
    pub resource: Option<Address>,
    #[arg(long, requires = "resource", help = "Remove a sanitized archive")]
    #[serde(default)]
    pub sanitized: bool,
    #[command(flatten)]
    #[serde(flatten)]
    pub review: Review,
}

impl Operation for BackupRemove {
    type Answer<'answer> = Single<RemoveReport<'answer>>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, instance, database, archive, positional_archive, resource, sanitized, review } = self;
        let (source, archive) = match (instance, database, resource, archive, positional_archive) {
            (Some(instance), Some(name), None, Some(archive), None) | (Some(instance), Some(name), None, None, Some(archive)) if !sanitized =>
                Ok((Source::Original(Selector::Database(Database { instance: instance.into(), name })), archive)),
            (None, None, Some(resource), Some(archive), None) => Ok((if sanitized { Source::Sanitized(resource) } else { Source::Original(Selector::Resource(resource)) }, archive)),
            _ => Err(DeploymentError::Destination { name: environment.to_string(), reason: "name a service and database with an archive UUID, or use --resource with --archive".to_owned() }),
        }?;
        let mode = review.resolve(host).await?;
        declared(lifetime, host, Some(&environment), async |run, document| {
            let plan = removal::plan(run, document, &environment, host, &source, &archive).await?;
            Box::pin(reviewed(mode, plan, None, run, document, host, reply)).await
        })
        .await
    }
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

impl Operation for BackupPrune {
    type Answer<'answer> = Single<pruning::Pruned>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, apply } = self;
        declared(lifetime, host, Some(&environment), async |run, document| {
            let pruned = pruning::prune(run, document, &environment, host, apply).await?;
            reply.send_partial(pruned, pruning::Pruned::failures)
        })
        .await
    }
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
    #[arg(
        long,
        value_name = "TIME",
        requires = "instance",
        conflicts_with = "backup",
        help = "Return a whole PostgreSQL service, or with --database one database of it, to this time in RFC 3339 or Unix seconds. A service on a machine needs a continuous archive"
    )]
    pub at: Option<Moment>,
    #[arg(long, value_name = "NUMBER", requires = "at", help = "Timeline to follow where several lead to that time, as `backup list` numbers them")]
    pub timeline: Option<u32>,
    #[arg(long, requires = "instance", conflicts_with = "resource", help = "The database to restore. Use 0 for the entire key-value store")]
    pub database: Option<String>,
    #[arg(
        long,
        conflicts_with_all = ["instance", "backup", "at", "database"],
        help = "Restore volume:NAME, bucket:NAME or app:APP/bucket:KEY. Pause bucket writers and review write conditions. Metadata and tags can change without a new ETag"
    )]
    pub resource: Option<Address>,
    #[arg(long, conflicts_with_all = ["backup", "at"], help = "Choose UUID, UUID@VERSION or latest (default). Pending restores and recoveries keep the selected version for latest or the same UUID")]
    pub archive: Option<Selection>,
    #[arg(long, value_name = "TIME", help = "Keep former self-hosted data until this future RFC 3339 timestamp or Unix time in seconds. Required without `schedule` and `continuous`")]
    pub keep_until: Option<Moment>,
    #[arg(long, value_name = "QUEUE", help = "Restore although jobs of this queue were sent after the archive, and go on without the rows they were sent with. A refused restore names the queue")]
    #[serde(default)]
    pub unsent: Vec<String>,
    #[arg(
        long,
        conflicts_with_all = ["backup", "at", "database", "resource", "archive", "keep_until", "unsent"],
        help = "Give up the open restore, or the one of this service. Data it exchanged stays, and data it left untouched goes on as it was"
    )]
    #[serde(default)]
    pub withdraw: bool,
    #[command(flatten)]
    #[serde(flatten)]
    pub review: Review,
}

impl Operation for BackupRestore {
    type Answer<'answer> = Single<RestoreReport<'answer>>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, keep_until, timeline, unsent, withdraw, review, .. } = self;
        let target = (self.instance, self.database, self.resource);
        let source = (self.backup, self.archive, self.at);
        let selection = match (target, source, keep_until) {
            ((instance, None, None), (None, None, None), None) if withdraw => RestoreSelection::Withdrawal(instance),
            ((None, None, None), (None, None | Some(Selection::Latest), None), _) => RestoreSelection::Archives(None),
            ((None, None, Some(address)), (None, archive, None), _) => {
                match address.segments() {
                    [Segment::Volume(_)] => Ok(()),
                    [Segment::Bucket(name)] => Name::try_new(name.as_ref()).map(drop),
                    [Segment::App(_), Segment::Bucket(key)] => Key::try_new(key.as_ref()).map(drop),
                    _ => Err(InvalidValue::withheld("a volume, named bucket or app bucket address")),
                }
                .map_err(|error| DeploymentError::Destination { name: address.to_string(), reason: format!("expected {}", error.expected) })?;
                RestoreSelection::Archives(Some((Extent::One(Selector::Resource(address)), RestorePoint::Archive(archive.unwrap_or_default()))))
            }
            ((Some(instance), Some(name), None), (None, None, Some(Moment(at))), _) =>
                RestoreSelection::Archives(Some((Extent::One(Selector::Database(Database { instance: instance.into(), name })), RestorePoint::Instant(pgbackrest::Target::Instant { at, timeline })))),
            ((Some(instance), Some(name), None), (None, archive, None), _) =>
                RestoreSelection::Archives(Some((Extent::One(Selector::Database(Database { instance: instance.into(), name })), RestorePoint::Archive(archive.unwrap_or_default())))),
            ((Some(instance), Some(name), None), (Some(id), None, None), _) => {
                let archive = id.parse().map_err(|error: InvalidArchiveId| DeploymentError::Destination { name: id, reason: error.to_string() })?;
                RestoreSelection::Archives(Some((Extent::One(Selector::Database(Database { instance: instance.into(), name })), RestorePoint::Archive(archive))))
            }
            ((Some(instance), None, None), (Some(id), None, None), None) => RestoreSelection::Hosted(instance, Point::Backup(id)),
            ((Some(instance), None, None), (None, None, Some(Moment(at))), _) => RestoreSelection::Server(instance, pgbackrest::Target::Instant { at, timeline }),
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
                let plan = Box::pin(recovery::plan(run, document, &environment, host, selection, keep_until, unsent.into_iter().collect())).await?;
                Box::pin(reviewed(mode, plan, None, run, document, host, reply)).await
            }
            RestoreSelection::Server(instance, target) => {
                let (is_plain, unsent) = (timeline.is_none() && keep_until.is_none(), unsent.into_iter().collect::<BTreeSet<_>>());
                let plan = Box::pin(server::plan(run, document, &environment, host, (&instance, target), keep_until, unsent.clone())).await?;
                match (plan, target) {
                    (server::Way::Successor(plan), _) => Box::pin(reviewed(mode, *plan, None, run, document, host, reply)).await,
                    (server::Way::Databases, _) => {
                        let selection = Some((Extent::Server(instance), RestorePoint::Instant(target)));
                        let plan = Box::pin(recovery::plan(run, document, &environment, host, selection, keep_until, unsent)).await?;
                        Box::pin(reviewed(mode, plan, None, run, document, host, reply)).await
                    }
                    (server::Way::Supplier, pgbackrest::Target::Instant { at, .. }) if is_plain => {
                        let plan = Box::pin(restoration::plan(run, document, &environment, host, &instance, (Point::Time(at), unsent))).await?;
                        Box::pin(reviewed(mode, plan, None, run, document, host, reply)).await
                    }
                    (server::Way::Supplier, _) => Err(DeploymentError::Destination {
                        name: instance.to_string(),
                        reason: "runs at a supplier, which keeps the former server and follows one timeline. Leave out `--timeline` and `--keep-until`".to_owned(),
                    }),
                }
            }
            RestoreSelection::Hosted(instance, point) => {
                let plan = Box::pin(restoration::plan(run, document, &environment, host, &instance, (point, unsent.into_iter().collect()))).await?;
                Box::pin(reviewed(mode, plan, None, run, document, host, reply)).await
            }
            RestoreSelection::Withdrawal(instance) => match (server::withdrawal(run, document, &environment, host, instance.as_ref()).await?, instance) {
                (Some(plan), _) => Box::pin(reviewed(mode, plan, None, run, document, host, reply)).await,
                (None, None) => {
                    let plan = recovery::withdrawal(run, document, &environment, host).await?;
                    Box::pin(reviewed(mode, plan, None, run, document, host, reply)).await
                }
                (None, Some(instance)) => {
                    let plan = restoration::withdrawal(run, document, &environment, host, &instance).await?;
                    Box::pin(reviewed(mode, plan, None, run, document, host, reply)).await
                }
            },
            RestoreSelection::HostedBackups(instance) => reply.send(&RestoreReport::HostedBackups(&Box::pin(restoration::backups(run, document, &environment, host, &instance)).await?)),
        })
        .await
    }
}

enum RestoreSelection {
    Archives(Option<(Extent, RestorePoint)>),
    Server(Name, pgbackrest::Target),
    Hosted(Name, Point),
    HostedBackups(Name),
    Withdrawal(Option<Name>),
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

impl Operation for BackupForget {
    type Answer<'answer> = Single<ForgetReport<'answer>>;

    async fn answer(self, lifetime: &Run, host: &Host, reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let Self { environment, id, review } = self;
        let mode = review.resolve(host).await?;
        declared(lifetime, host, Some(&environment), async |run, document| {
            if let Some(plan) = Box::pin(server::former(run, document, &environment, host, id)).await? {
                return Box::pin(reviewed(mode, plan, None, run, document, host, reply)).await;
            }
            let plan = Box::pin(former::plan(run, document, &environment, host, id)).await?;
            Box::pin(reviewed(mode, plan, None, run, document, host, reply)).await
        })
        .await
    }
}

// --- [REPORTS]

report_variants!(RemoveReport {
    Receipt(RunHandle),
    Plan(removal::Removal),
    ArchiveRemoved(removal::Removed),
} Recorded);

report_variants!(RestoreReport {
    Receipt(RunHandle),
    Plan(Restoration),
    DataRestored(recovery::Restored),
    Withdrawal(recovery::Withdrawal),
    ServerPlan(ServerReturn),
    ServerReturned(server::Returned),
    ServerWithdrawal(server::Withdrawal),
    HostedPlan(restoration::Restoration),
    HostedWithdrawal(restoration::Withdrawal),
    Withdrawn(restoration::Withdrawn),
    Restored(restoration::Restored),
    HostedBackups(restoration::Restorable),
} Recorded);

report_variants!(ForgetReport {
    Receipt(RunHandle),
    Plan(former::Plan),
    ServerPlan(server::Former),
    FormerDataRemoved(former::Forgotten),
} Recorded);

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ARCHIVES]

// --- [RECOVERY]

// --- [SELECTION]

fn selected(database: Option<Database>, resource: Option<Address>) -> Option<Selector> { database.map(Selector::Database).or(resource.map(Selector::Resource)) }

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    backup create: Create BackupCreate, "Archive databases, key-value stores, volumes or buckets";
    backup list: Read BackupList, "List archives for the environment, including databases removed from the definition, and the instants its PostgreSQL servers can return to";
    backup test: Create BackupTest, "Rehearse a database, key-value, volume or bucket restore in temporary storage";
    backup remove: Change BackupRemove, "Plan the removal of one archive by its ID or remove it";
    backup restore: Change BackupRestore, "Review or restore database, key-value, volume or bucket archives, or return a PostgreSQL server or one database of it to a time or, at a provider, to a \
        backup";
    backup forget: Change BackupForget, "Review or remove the former data of a completed restore after its retention ends";
    backup prune: Replace BackupPrune, "Expire scheduled archives and discard unfinished uploads";
}
