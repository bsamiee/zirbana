use core::str::FromStr;
use std::collections::BTreeSet;

use futures::future::OptionFuture;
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

use super::{At, Moment, Partial, Unary, decoded, operations, request};
use crate::continuity::pruning::Pruned;
use crate::continuity::recovery::hosted::Restorable;
use crate::continuity::recovery::{FormerContents, Restore, RestoreSelection, Withdrawal};
use crate::continuity::rehearsal::Rehearsal;
use crate::continuity::removal::{Removal, Source};
use crate::continuity::{Backups, CreatedArchives};
use crate::host::boxed;
use crate::releases::reviews::{Rendered, Reviewable, Reviewed, Saved};
use crate::state::work::continuity::{Database, Selector};
use crate::state::work::duties::ArchiveFolder;
use crate::{DeploymentError, Operator};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ARCHIVES]

#[derive(Debug, Default, Deserialize, JsonSchema, clap::Args)]
pub struct ArchivedData {
    #[arg(help = "The address of a resource, such as app:shop/database:db or volume:uploads, or a database by its server, such as main/shop_db. Defaults to all data")]
    #[schemars(with = "Option<String>")]
    #[serde(default, deserialize_with = "As::<Option<DisplayFromStr>>::deserialize")]
    pub data: Option<Selector>,
    #[arg(long)]
    #[arg(help = "The archives for checkouts and previews, without what `copies` of each resource leaves out. A supplier bills a temporary copy of a PostgreSQL server while they are made")]
    #[serde(default)]
    pub sanitized: bool,
}

impl ArchivedData {
    async fn resource(&self, operator: &Operator<'_>) -> Result<Option<Address>, DeploymentError> { OptionFuture::from(self.data.as_ref().map(|data| resource(operator, data))).await.transpose() }

    async fn stored(self, operator: &Operator<'_>) -> Result<Option<Selector>, DeploymentError> { OptionFuture::from(self.data.map(|data| stored(operator, data))).await.transpose() }
}

#[request(environment)]
pub struct BackupCreate {
    #[command(flatten)]
    #[serde(flatten)]
    pub of: ArchivedData,
}

impl Unary for BackupCreate {
    type Answer = Partial<Rendered<CreatedArchives>>;

    async fn answer(self, operator: At<'_, Self>) -> Result<Self::Answer, DeploymentError> {
        let Self { of, .. } = self;
        let (folder, selector) = if of.sanitized { (ArchiveFolder::Sanitized, of.resource(operator).await?.map(Selector::Resource)) } else { (ArchiveFolder::Backups, of.stored(operator).await?) };
        let created = Box::pin(operator.back_up(folder, selector.as_ref())).await?;
        Partial::failing(created, |created| created.failures)
    }
}

#[request(environment)]
pub struct BackupList {
    #[command(flatten)]
    #[serde(flatten)]
    pub of: ArchivedData,
    #[arg(long, help = "Include older versions, including archives hidden by a delete marker")]
    #[serde(default)]
    pub versions: bool,
}

impl Unary for BackupList {
    type Answer = Backups;

    async fn answer(self, operator: At<'_, Self>) -> Result<Backups, DeploymentError> {
        let Self { of, versions, .. } = self;
        let versions = if versions { Versions::All } else { Versions::Current };
        if of.sanitized { operator.sanitized_archives(of.resource(operator).await?.as_ref(), versions).await } else { operator.backups(of.stored(operator).await?.as_ref(), versions).await }
    }
}

#[request(review)]
pub struct BackupRemove {
    #[arg(help = "What the archive holds, such as app:shop/database:db, volume:uploads, main/shop_db, or main/0 for a key-value store")]
    #[schemars(with = "String")]
    #[serde(deserialize_with = "As::<DisplayFromStr>::deserialize")]
    pub data: Selector,
    #[arg(help = "Archive UUID or UUID@VERSION from backup list")]
    pub archive: ArchiveId,
    #[arg(long, help = "Remove a sanitized archive")]
    #[serde(default)]
    pub sanitized: bool,
}

impl Unary for BackupRemove {
    type Answer = Partial<Reviewed<Removal>>;

    async fn answer(self, reviewer: At<'_, Self>) -> Result<Self::Answer, DeploymentError> {
        let planning = async {
            let source = if self.sanitized { Source::Sanitized(resource(&reviewer, &self.data).await?) } else { Source::Original(stored(&reviewer, self.data).await?) };
            reviewer.archive_removal(&source, &self.archive).await
        };
        reviewer.answer(boxed(|| planning)).await
    }
}

#[request(environment)]
pub struct BackupPrune {
    #[arg(long, help = "Delete expired scheduled archives and abort unfinished uploads")]
    #[serde(default)]
    pub apply: bool,
}

impl Unary for BackupPrune {
    type Answer = Partial<Rendered<Pruned>>;

    async fn answer(self, operator: At<'_, Self>) -> Result<Self::Answer, DeploymentError> { Partial::failing(operator.prune_archives(self.apply).await?, Pruned::failures) }
}

// --- [REHEARSALS]

#[request(target)]
pub struct BackupTest {
    #[arg(required_unless_present = "live", help = "What the archive holds, such as app:shop/database:db, volume:uploads, a self-hosted bucket, main/shop_db, or main/0 for a key-value store")]
    #[schemars(with = "Option<String>")]
    #[serde(default, deserialize_with = "As::<Option<DisplayFromStr>>::deserialize")]
    pub data: Option<Selector>,
    #[arg(requires = "data", help = "Archive UUID, UUID@VERSION or latest, which is the default")]
    pub archive: Option<Selection>,
    #[arg(
        long,
        value_name = "TIME",
        requires = "data",
        conflicts_with_all = ["archive", "machine"],
        help = "Return a copy of this database to a time in RFC 3339 or Unix seconds from its continuous archive, beside its server"
    )]
    pub at: Option<Moment>,
    #[arg(long, value_name = "NUMBER", requires = "at", help = "Timeline to follow where several lead to that time, as `backup list` numbers them")]
    pub timeline: Option<u32>,
    #[arg(long, value_name = "ADDRESS", conflicts_with_all = ["data", "archive", "at", "timeline", "machine"])]
    #[arg(help = "Capture this live database, such as app:shop/database:db or app:shop/kv:cart, instead of reading an archive")]
    pub live: Option<Address>,
    #[arg(long, help = "Use this machine for a database or volume rehearsal. Buckets use a temporary bucket on their own server")]
    pub machine: Option<Id<{ Kind::Machine }>>,
}

impl Unary for BackupTest {
    type Answer = Rehearsal;

    async fn answer(self, context: At<'_, Self>) -> Result<Rehearsal, DeploymentError> {
        let Self { data, archive, at, timeline, live, machine, .. } = self;
        let data = match (data, live) {
            (None, Some(live)) => return context.rehearse_live(&live).await,
            (Some(data), None) => data,
            (Some(_), Some(_)) | (None, None) => return Err(refused("data", "name what an archive holds, or a live database with `live`")),
        };
        let operator = context.to_operator().ok_or_else(|| DeploymentError::Unplanned { name: context.name() })?;
        let data = stored(&operator, data).await?;
        match at {
            Some(Moment(at)) => Box::pin(operator.rehearse_instant(&data, at, timeline)).await,
            None => Box::pin(operator.rehearse(&data, &archive.unwrap_or_default(), machine.as_ref().map(Id::name))).await,
        }
    }
}

// --- [RECOVERY]

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(try_from = "RecoveryArguments")]
#[schemars(with = "RecoveryArguments")]
pub enum Recovery {
    Restore { selection: RestoreSelection, keep_until: Option<Timestamp>, unsent: BTreeSet<String> },
    HostedBackups(Name),
    Withdrawal(Option<Name>),
}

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
    #[serde(default)]
    unsent: Vec<String>,
    #[arg(long, conflicts_with_all = ["archive", "at", "keep_until", "unsent"])]
    #[arg(help = "Give up the open restore, or the one of this service. Data it exchanged stays, and data it left untouched goes on as it was")]
    #[serde(default)]
    withdraw: bool,
}

decoded! { RecoveryArguments => Recovery }

impl TryFrom<RecoveryArguments> for Recovery {
    type Error = DeploymentError;

    fn try_from(RecoveryArguments { data, archive, at, timeline, keep_until, unsent, withdraw }: RecoveryArguments) -> Result<Self, DeploymentError> {
        let target = at.map(|Moment(at)| Target::Instant { at, timeline });
        let selection = match (data, archive, target) {
            (None, None, None) if withdraw => return Ok(Self::Withdrawal(None)),
            (Some(Recoverable::Server(instance)), None, None) if withdraw => return Ok(Self::Withdrawal(Some(instance))),
            _ if withdraw => return Err(refused("withdraw", "gives up the open restore of the environment or of one service, so name a service at most")),
            (None, None, None) => RestoreSelection::Pending,
            (Some(Recoverable::Server(instance)), None, Some(target)) => RestoreSelection::Server { instance, target },
            (Some(Recoverable::Server(instance)), None, None) if keep_until.is_none() => return Ok(Self::HostedBackups(instance)),
            (Some(Recoverable::Server(instance)), Some(id), None) if keep_until.is_none() => RestoreSelection::Backup { instance, id },
            (Some(Recoverable::Data(data)), None, Some(target)) if !matches!(&data, Selector::Resource(address) if matches!(address.kind(), Kind::Volume | Kind::Bucket)) =>
                RestoreSelection::Instant { data, target },
            (Some(Recoverable::Data(data)), archive, None) => {
                let archive = archive.map(|id| id.parse().map_err(|invalid: InvalidArchiveId| refused("archive", invalid.to_string()))).transpose()?;
                RestoreSelection::Archive { data, archive: archive.unwrap_or_default() }
            }
            _ => return Err(refused("data", "state an archive, a time for a database or a whole service, or a backup ID for a hosted service, which keeps its former server by itself")),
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

#[request(review)]
pub struct BackupRestore {
    #[command(flatten)]
    #[serde(flatten)]
    pub recovery: Recovery,
}

impl Unary for BackupRestore {
    type Answer = Partial<Reviewed<RestorePlan>>;

    async fn answer(self, reviewer: At<'_, Self>) -> Result<Self::Answer, DeploymentError> {
        let planning = async {
            match self.recovery {
                Recovery::Restore { selection, keep_until, unsent } => {
                    let selection = match selection {
                        RestoreSelection::Archive { data, archive } => RestoreSelection::Archive { data: stored(&reviewer, data).await?, archive },
                        RestoreSelection::Instant { data, target } => RestoreSelection::Instant { data: stored(&reviewer, data).await?, target },
                        whole @ (RestoreSelection::Pending | RestoreSelection::Server { .. } | RestoreSelection::Backup { .. }) => whole,
                    };
                    Box::pin(reviewer.restore(selection, keep_until, unsent)).await.map(RestorePlan::Plan)
                }
                Recovery::HostedBackups(instance) => reviewer.hosted_backups(&instance).await.map(RestorePlan::HostedBackups),
                Recovery::Withdrawal(instance) => reviewer.withdrawal(instance.as_ref()).await.map(RestorePlan::Withdrawal),
            }
        };
        reviewer.answer(boxed(|| planning)).await
    }
}

#[request(review)]
pub struct BackupForget {
    #[arg(help = "Restore UUID whose retained former data can be removed")]
    pub id: Uuid,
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

    fn into_saved(self) -> (Option<DeploymentError>, Result<Saved, DeploymentError>) {
        let saved = match self {
            Self::Plan(restore) => Ok(restore.into()),
            Self::Withdrawal(withdrawal) => Ok(withdrawal.into()),
            Self::HostedBackups(Restorable { instance, .. }) => Err(refused(instance.as_ref(), "state a supplier backup ID or a time with --at")),
        };
        (None, saved)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn stored(operator: &Operator<'_>, data: Selector) -> Result<Selector, DeploymentError> {
    let address = match data {
        Selector::Resource(address) if matches!(address.kind(), Kind::Database | Kind::Kv) => address,
        Selector::Resource(_) | Selector::Database(_) => return Ok(data),
    };
    let state = operator.state().await?;
    let (instance, object) = state.services.home(&address).ok_or_else(|| refused(&address.to_string(), "has no data on a server of the environment yet"))?;
    let instance = instance.clone().into();
    Ok(Selector::Database(if address.kind() == Kind::Kv { Database::key_value(instance) } else { Database { instance, name: object.to_owned() } }))
}

async fn resource(operator: &Operator<'_>, data: &Selector) -> Result<Address, DeploymentError> {
    match data {
        Selector::Resource(address) => Ok(address.clone()),
        Selector::Database(database) => {
            let state = operator.state().await?;
            let owner = state.services.stored(&database.instance)?.ownership()?.shares.get(&database.name).cloned();
            owner.ok_or_else(|| refused(&database.to_string(), "is the database of no resource on record. Name the resource, such as app:shop/database:db"))
        }
    }
}

fn refused(name: &str, reason: impl Into<String>) -> DeploymentError { DeploymentError::Destination { name: name.to_owned(), reason: reason.into() } }

// --- [COMPOSITION] ---------------------------------------------------------------------

operations! {
    backup create: Create BackupCreate, "Archive databases, key-value stores, volumes or buckets";
    backup list: Read BackupList, "List archives for the environment, including databases removed from the definition, and the instants its PostgreSQL servers can return to";
    backup test: Create BackupTest, "Rehearse a database, key-value, volume or bucket restore in temporary storage";
    backup remove: Change BackupRemove, "Plan the removal of one archive by its ID or remove it";
    backup restore: Change BackupRestore, "Review or restore database, key-value, volume or bucket archives, or return a PostgreSQL server or one database of it to a time or, at a provider, to a \
        backup";
    backup forget: Change BackupForget(id) = reviewer.answer(boxed(|| reviewer.former_data(id))) => Partial<Reviewed<FormerContents>>,
        "Review or remove the former data of a completed restore after its retention ends";
    backup prune: Replace BackupPrune, "Expire scheduled archives and discard unfinished uploads";
}
