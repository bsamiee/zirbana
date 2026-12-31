use core::str::FromStr;
use std::collections::BTreeSet;

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::{As, DeserializeFromStr, DisplayFromStr};
use uuid::Uuid;
use zirbana::errors::InvalidValue;
use zirbana::names::{Key, Name};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_backup::{ArchiveId, InvalidArchiveId, Selection, Versions};
use zirbana_postgres::pgbackrest::Target;

use super::{Moment, choice, operations};
use crate::DeploymentError;
use crate::continuity::pruning::Pruned;
use crate::continuity::recovery::data::RestorePoint;
use crate::continuity::recovery::hosted::Restorable;
use crate::continuity::recovery::{FormerContents, Restore, RestoreSelection, Withdrawal};
use crate::continuity::rehearsal::Rehearsal;
use crate::continuity::removal::Removal;
use crate::continuity::{Backups, CreatedArchives};
use crate::releases::reviews::{Payload, Rendered, Reviewable, Reviewed};
use crate::state::work::continuity::Selector;
use crate::state::work::duties::ArchiveFolder;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ARGUMENTS]

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(try_from = "RecoveryArguments")]
#[schemars(with = "RecoveryArguments")]
pub enum Recovery {
    Restore { selection: RestoreSelection, keep_until: Option<Timestamp>, unsent: BTreeSet<String> },
    HostedBackups(Name),
    Withdrawal(Option<Name>),
}

choice! { Recovery { Stated { #[command(flatten)] arguments: RecoveryArguments } => Self::try_from(arguments)? } }

#[derive(Debug, Deserialize, JsonSchema, clap::Args)]
#[serde(rename_all = "camelCase")]
struct RecoveryArguments {
    #[arg(help = "Data to restore, such as app:shop/database:db, volume:uploads, main/shop_db, or a whole PostgreSQL service such as main, which lists its backups if a supplier hosts it. Defaults \
            to pending machine recovery selections or, when none remain, the latest copies of all covered self-hosted databases and key-value stores")]
    data: Option<Recoverable>,
    #[arg(requires = "data")]
    #[arg(help = "Archive UUID, UUID@VERSION or latest (default), or the backup ID of a hosted service. Pending restores keep the selected version for latest or the same UUID")]
    archive: Option<String>,
    #[arg(long, value_name = "TIME", requires = "data", conflicts_with = "archive")]
    #[arg(help = "Return a whole PostgreSQL service or one database of it to this time in RFC 3339 or Unix seconds. A service on a machine needs a continuous archive")]
    at: Option<Moment>,
    #[arg(long, value_name = "NUMBER", requires = "at", help = "Timeline to follow where several lead to that time, as `backup list` numbers them")]
    timeline: Option<u32>,
    #[arg(long, value_name = "TIME", help = "Keep former self-hosted data until this future RFC 3339 timestamp or Unix time in seconds. Required without `schedule` and `continuous`")]
    keep_until: Option<Moment>,
    #[arg(long, value_name = "QUEUE", help = "Restore although jobs of this queue were sent after the archive, and go on without the rows they were sent with. A refused restore names the queue")]
    unsent: Vec<String>,
    #[arg(long, conflicts_with_all = ["archive", "at", "timeline", "keep_until", "unsent"])]
    #[arg(help = "Give up the open restore, or the one of this service. Data it exchanged stays, and data it left untouched goes on as it was")]
    withdraw: bool,
}

impl TryFrom<RecoveryArguments> for Recovery {
    type Error = DeploymentError;

    fn try_from(RecoveryArguments { data, archive, at, timeline, keep_until, unsent, withdraw }: RecoveryArguments) -> Result<Self, DeploymentError> {
        (at.is_some() || timeline.is_none()).ok_or_else(|| DeploymentError::refused("timeline", "leads to a time. State `at` as well"))?;
        let target = at.map(|Moment(at)| Target::Instant { at, timeline });
        let is_plain = archive.is_none() && target.is_none() && keep_until.is_none() && unsent.is_empty();
        let selection = match (data, archive, target) {
            (None, ..) if withdraw && is_plain => return Ok(Self::Withdrawal(None)),
            (Some(Recoverable::Server(instance)), ..) if withdraw && is_plain => return Ok(Self::Withdrawal(Some(instance))),
            _ if withdraw => return Err(DeploymentError::refused("withdraw", "gives up the open restore of the environment or of one service, so name a service at most")),
            (None, None, None) => RestoreSelection::Pending,
            (None, ..) => return Err(DeploymentError::refused("data", "name what to restore from this archive or to this time")),
            (Some(Recoverable::Server(instance)), None, Some(target)) => RestoreSelection::Server { instance, target },
            (Some(Recoverable::Server(instance)), None, None) if is_plain => return Ok(Self::HostedBackups(instance)),
            (Some(Recoverable::Server(instance)), Some(id), None) => RestoreSelection::Backup { instance, id },
            (Some(Recoverable::Data(data)), None, Some(target)) if !matches!(&data, Selector::Resource(address) if matches!(address.kind(), Kind::Volume | Kind::Bucket)) =>
                RestoreSelection::Data { data, point: RestorePoint::Instant(target) },
            (Some(Recoverable::Data(data)), archive, None) => {
                let archive = archive.map(|id| id.parse().map_err(|invalid: InvalidArchiveId| DeploymentError::refused("archive", invalid))).transpose()?;
                RestoreSelection::Data { data, point: RestorePoint::Archive(archive.unwrap_or_default()) }
            }
            _ =>
                return Err(DeploymentError::refused(
                    "data",
                    "state an archive, a time for a database or a whole service, or a backup ID for a hosted service, which keeps its former server by itself",
                )),
        };
        Ok(Self::Restore { selection, keep_until: keep_until.map(|Moment(at)| at), unsent: unsent.into_iter().collect() })
    }
}

#[derive(Debug, Clone, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String")]
enum Recoverable {
    Server(Name),
    Data(Selector),
}

impl FromStr for Recoverable {
    type Err = InvalidValue;

    fn from_str(text: &str) -> Result<Self, InvalidValue> {
        if let Ok(instance) = Name::try_new(text) {
            return Ok(Self::Server(instance));
        }
        let selector = text.parse::<Selector>()?;
        if let Selector::Resource(address) = &selector {
            match address.segments() {
                [Segment::Bucket(name)] => Name::try_new(name.as_ref()).map(drop),
                [Segment::App(_), Segment::Bucket(key)] => Key::try_new(key.as_ref()).map(drop),
                [Segment::Volume(_) | Segment::Database(_) | Segment::Kv(_)] | [Segment::App(_), Segment::Database(_) | Segment::Kv(_)] => Ok(()),
                _ => Err(InvalidValue::new("a service, a database of it, or the address of a database, key-value store, volume or bucket", text)),
            }?;
        }
        Ok(Self::Data(selector))
    }
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum RehearsalSource {
    Live(Address),
    Archived {
        #[schemars(with = "String")]
        #[serde(deserialize_with = "As::<DisplayFromStr>::deserialize")]
        data: Selector,
        #[serde(default)]
        archive: Selection,
        machine: Option<Id<{ Kind::Machine }>>,
    },
    Instant {
        #[schemars(with = "String")]
        #[serde(deserialize_with = "As::<DisplayFromStr>::deserialize")]
        data: Selector,
        at: Moment,
        timeline: Option<u32>,
    },
}

choice! {
    RehearsalSource {
        Live {
            #[arg(long, value_name = "ADDRESS", help = "Capture this live database, such as app:shop/database:db or app:shop/kv:cart, instead of reading an archive")]
            live: Address,
        } => Self::Live(live),
        Archived {
            #[arg(required_unless_present = "live")]
            #[arg(help = "What the archive holds, such as app:shop/database:db, volume:uploads, a self-hosted bucket, main/shop_db, or main/0 for a key-value store")]
            data: Selector,
            #[arg(help = "Archive UUID, UUID@VERSION or latest, which is the default")]
            archive: Option<Selection>,
            #[arg(long, value_name = "TIME", conflicts_with_all = ["archive", "machine"])]
            #[arg(help = "Return a copy of this database to a time in RFC 3339 or Unix seconds from its continuous archive, beside its server")]
            at: Option<Moment>,
            #[arg(long, value_name = "NUMBER", requires = "at", help = "Timeline to follow where several lead to that time, as `backup list` numbers them")]
            timeline: Option<u32>,
            #[arg(long, help = "Use this machine for a database or volume rehearsal. Buckets use a temporary bucket on their own server")]
            machine: Option<Id<{ Kind::Machine }>>,
        } => match at {
            Some(at) => Self::Instant { data, at, timeline },
            None => Self::Archived { data, archive: archive.unwrap_or_default(), machine },
        },
    }
}

// --- [REPORTS]

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
#[schemars(rename = "RestoreReport")]
pub enum RestorePlan {
    Plan(Restore),
    Withdrawal(Withdrawal),
    HostedBackups(Restorable),
}

impl Reviewable for RestorePlan {
    type Report = Self;

    fn rendered(&self) -> Result<Rendered<Self>, DeploymentError> { Rendered::new(self) }

    fn into_payload(self) -> (Option<DeploymentError>, Result<Payload, DeploymentError>) {
        let payload = match self {
            Self::Plan(restore) => Ok(restore.into()),
            Self::Withdrawal(withdrawal) => Ok(withdrawal.into()),
            Self::HostedBackups(Restorable { instance, .. }) => Err(DeploymentError::refused(&instance, "state a supplier backup ID or a time with --at")),
        };
        (None, payload)
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    backup create: Create BackupCreate(environment) {
        #[arg(help = "The address of a resource, such as app:shop/database:db or volume:uploads, or a database by its server, such as main/shop_db. Defaults to all data")]
        #[schemars(with = "Option<String>")]
        #[serde(default, deserialize_with = "As::<Option<DisplayFromStr>>::deserialize")]
        data: Option<Selector>,
        #[arg(long, help = "Make those for checkouts and previews, without what `copies` of each resource leaves out. A supplier bills a temporary copy of a PostgreSQL server meanwhile")]
        sanitized: bool,
    } = |operator| operator.back_up(if sanitized { ArchiveFolder::Sanitized } else { ArchiveFolder::Backups }, data) => CreatedArchives: CreatedArchives::into_failures,
        "Archive databases, key-value stores, volumes or buckets";

    backup list: Read BackupList(environment) {
        #[arg(help = "The address of a resource, such as app:shop/database:db or volume:uploads, or a database by its server, such as main/shop_db. Defaults to all data")]
        #[schemars(with = "Option<String>")]
        #[serde(default, deserialize_with = "As::<Option<DisplayFromStr>>::deserialize")]
        data: Option<Selector>,
        #[arg(long, help = "List those for checkouts and previews, without what `copies` of each resource leaves out")]
        sanitized: bool,
        #[arg(long, help = "Include older versions, including archives hidden by a delete marker")]
        versions: bool,
    } = |operator| {
        let (folder, versions) = (if sanitized { ArchiveFolder::Sanitized } else { ArchiveFolder::Backups }, if versions { Versions::All } else { Versions::Current });
        operator.backups(folder, data, versions)
    } => Backups, "List archives for the environment, including databases removed from the definition, and the instants its PostgreSQL servers can return to";

    backup test: Create BackupTest(target) {
        #[command(flatten)]
        source: RehearsalSource,
    } = |context| async {
        let operator = || context.to_operator().ok_or_else(|| DeploymentError::unplanned(context.name()));
        match &source {
            RehearsalSource::Live(data) => context.rehearse_live(data).await,
            RehearsalSource::Archived { data, archive, machine } => Box::pin(operator()?.rehearse(data, archive, machine.as_ref().map(Id::name))).await,
            RehearsalSource::Instant { data, at: Moment(at), timeline } => Box::pin(operator()?.rehearse_instant(data, *at, *timeline)).await,
        }
    } => Rehearsal, "Rehearse a database, key-value, volume or bucket restore in temporary storage";

    backup remove: Change BackupRemove(review) {
        #[arg(help = "What the archive holds, such as app:shop/database:db, volume:uploads, main/shop_db, or main/0 for a key-value store")]
        #[schemars(with = "String")]
        #[serde(deserialize_with = "As::<DisplayFromStr>::deserialize")]
        data: Selector,
        #[arg(help = "Archive UUID or UUID@VERSION from backup list")]
        archive: ArchiveId,
        #[arg(long, help = "Remove a sanitized archive")]
        sanitized: bool,
    } = |reviewer| {
        reviewer.answer(|| reviewer.archive_removal(if sanitized { ArchiveFolder::Sanitized } else { ArchiveFolder::Backups }, data, &archive))
    } => Reviewed<Removal>, "Plan the removal of one archive by its ID or remove it";

    backup restore: Change BackupRestore(review)[recovery: Recovery] = |reviewer| reviewer.answer(async || match recovery {
        Recovery::Restore { selection, keep_until, unsent } => Box::pin(reviewer.restore(selection, keep_until, unsent)).await.map(RestorePlan::Plan),
        Recovery::HostedBackups(instance) => reviewer.hosted_backups(&instance).await.map(RestorePlan::HostedBackups),
        Recovery::Withdrawal(instance) => reviewer.withdrawal(instance.as_ref()).await.map(RestorePlan::Withdrawal),
    }) => Reviewed<RestorePlan>,
        "Review or restore database, key-value, volume or bucket archives, or return a PostgreSQL server or one database of it to a time or, at a provider, to a backup";

    backup forget: Change BackupForget(review) {
        #[arg(help = "Restore UUID whose retained former data can be removed")]
        id: Uuid,
    } = |reviewer| reviewer.answer(|| reviewer.former_data(id)) => Reviewed<FormerContents>, "Review or remove the former data of a completed restore after its retention ends";

    backup prune: Replace BackupPrune(environment) {
        #[arg(long, help = "Delete expired scheduled archives and abort unfinished uploads")]
        apply: bool,
    } = |operator| operator.prune_archives(apply) => Pruned: Pruned::failures, "Expire scheduled archives and discard unfinished uploads";
}
