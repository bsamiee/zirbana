use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use bytesize::ByteSize;
use futures::future::OptionFuture;
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use itertools::{Either, process_results};
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use uuid::Uuid;
use zirbana::grant::Access;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana::volume::Volume;
use zirbana_backup::{Archive, ArchiveId, Selection};
use zirbana_object_storage::{BucketError, BucketRestore};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::placement::Intent;
use zirbana_placement::services::ServicePlacement;
use zirbana_postgres::backup::VerifiedRestore;
use zirbana_postgres::docker::{self, RecoveryEnd};
use zirbana_postgres::pgbackrest::{BaseBackup, Recovery, Target};
use zirbana_provisioning::errors::Fault;
use zirbana_state::{Scope, StateFailure};

use self::former::{completed, retained};
use super::data::{Declared, Opened, bucket_error, declared};
use super::replacement::Machines;
use super::{ArchiveError, Archives, Selector, archiving, copies, lock_end, lost_machine, refused, restoration};
use crate::DeploymentError;
use crate::definition::target::placement;
use crate::errors::ErrorReport;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::releases::{Applied, standing};
use crate::state::availability::{AwaitedSource, Vacancy};
use crate::state::record::Engine;
use crate::state::work::Resource;
use crate::state::work::continuity::{
    CompletedRestore, Data, DataChange, Database, Exchange, FormerArchive, FormerData, Pause, RequiredSpace, Restoration, RestoreOutcome, RestoreScope, RestoreSource, RestoreStage, RestoredData,
    RevisedBucket, Write,
};
use crate::state::work::recovery::ReturnStage;
use crate::state::{Claim, Snapshot};

// --- [MODULES] -------------------------------------------------------------------------

mod exchange;
pub mod former;
pub mod server;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PLANS]

impl Restoration {
    fn entries(&self) -> impl Iterator<Item = (usize, &RestoredData)> { self.entries.iter().enumerate() }

    fn machines(&self) -> BTreeSet<Name> { self.entries.iter().flat_map(RestoredData::machines).map(|machine| machine.name().clone()).collect() }

    fn owners(&self) -> BTreeSet<Address> { self.entries.iter().flat_map(|entry| &entry.owners).cloned().collect() }

    fn archives(&self) -> impl Iterator<Item = &Archive> { self.entries.iter().filter_map(|entry| entry.source.archive()) }

    fn address(&self) -> Result<Address, DeploymentError> { Ok(Address::from(Segment::Backup).child(Segment::Snapshot(Name::try_new(format!("restore-{}", self.id))?))) }

    fn matches(&self, selection: Option<&(Extent, RestorePoint)>) -> bool {
        match (selection, self.scope) {
            (Some((extent, point)), scope) => extent.scope() == scope && self.entries.iter().all(|entry| extent.selects(&entry.data) && point.selects(&entry.source)),
            (None, RestoreScope::MachineRecovery | RestoreScope::Databases) => true,
            (None, RestoreScope::Selected | RestoreScope::Server) => false,
        }
    }

    fn extent(&self) -> Option<Extent> {
        let data = &self.entries.first()?.data;
        match self.scope {
            RestoreScope::Selected => Some(Extent::One(data.into())),
            RestoreScope::Server => data.instance().cloned().map(Extent::Server),
            RestoreScope::Databases | RestoreScope::MachineRecovery => None,
        }
    }

    fn progressed(&self, exchange: Option<&Exchange>) -> Self {
        let revised = |index: usize| exchange?.buckets.get(&index);
        let entries = self.entries().map(|(index, entry)| match revised(index) {
            Some(RevisedBucket { restore, former_archives }) => RestoredData { change: DataChange::Bucket { restore: restore.clone() }, former_archives: former_archives.clone(), ..entry.clone() },
            None => entry.clone(),
        });
        Self { entries: entries.collect(), ..self.clone() }
    }
}

impl RestoredData {
    fn machines(&self) -> impl Iterator<Item = &Id<{ Kind::Machine }>> { self.source.machine().into_iter() }

    fn holder<'held>(&'held self, state: &'held Snapshot) -> Option<&'held Name> { self.data.machine(state).ok().or_else(|| self.source.machine().map(Id::name)) }
}

// --- [OPEN_RESTORES]

pub(super) struct Open<'state> {
    address: &'state Address,
    pub(super) request: Uuid,
    pub(super) work: &'state Restoration,
    stage: &'state RestoreStage,
    is_withdrawn: bool,
}

impl<'state> Open<'state> {
    pub(super) fn of(state: &'state Snapshot) -> Option<Self> {
        state.records.iter().find_map(|(address, record)| {
            let open = record.open()?;
            let stage = open.receipt.as_ref().map_or(Some(const { &RestoreStage::Reserving }), Restoration::receipt)?;
            Some(Self { address, request: open.id, work: Restoration::work(&open.work)?, stage, is_withdrawn: open.withdrawal.is_some() })
        })
    }

    pub(super) fn owners(&self) -> BTreeSet<Address> { self.work.owners() }

    pub(super) fn reserves(&self, selector: &Selector, archive: &ArchiveId) -> bool {
        self.work.progressed(self.stage.exchange()).entries.iter().filter(|entry| selector.selects(&entry.data)).any(|entry| {
            let is_former = entry.former_archives.iter().any(|former| former.id == archive.id);
            is_former || entry.source.archive().is_some_and(|restored| archive.selects(restored))
        })
    }

    const fn finishes_alone(&self) -> bool {
        self.is_withdrawn
            || match self.stage {
                RestoreStage::Resuming { .. } | RestoreStage::Activating { .. } | RestoreStage::Undoing { .. } | RestoreStage::Abandoning { .. } => true,
                RestoreStage::Reserving | RestoreStage::Loading { .. } | RestoreStage::Pausing(_) | RestoreStage::Sealing(_) | RestoreStage::Preserving(_) | RestoreStage::Exchanging { .. } => false,
            }
    }

    fn unfinished(&self) -> DeploymentError {
        let Restoration { id, environment, .. } = self.work;
        refused(environment, format_args!("restore {id} is unfinished. Repeat its `backup restore` command, apply its saved plan, or give it up with `backup restore {environment} --withdraw`"))
    }
}

// --- [SELECTION]

#[derive(Debug, Clone, derive_more::Display)]
pub(crate) enum Extent {
    One(Selector),
    #[display("instance:{_0}")]
    Server(Name),
}

impl Extent {
    const fn one(&self) -> Option<&Selector> { if let Self::One(selector) = self { Some(selector) } else { None } }

    const fn scope(&self) -> RestoreScope {
        match self {
            Self::One(_) => RestoreScope::Selected,
            Self::Server(_) => RestoreScope::Server,
        }
    }

    fn selects(&self, data: &Data) -> bool {
        match self {
            Self::One(selector) => selector.selects(data),
            Self::Server(instance) => data.database().is_some_and(|database| *database.instance == *instance),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum RestorePoint {
    Archive(Selection),
    Instant(Target),
}

impl RestorePoint {
    pub(crate) const fn archive(&self) -> Option<&Selection> { if let Self::Archive(selection) = self { Some(selection) } else { None } }

    fn selects(&self, source: &RestoreSource) -> bool {
        match (self, source) {
            (Self::Archive(selection), RestoreSource::Archive { archive, .. }) => selection.selects(archive),
            (Self::Instant(target), RestoreSource::Continuous { recovery, .. }) => recovery.target() == *target,
            (Self::Archive(Selection::Latest), RestoreSource::Continuous { recovery, .. }) => recovery.target() == Target::Newest,
            (Self::Archive(Selection::Exact(_)), RestoreSource::Continuous { .. }) | (Self::Instant(_), RestoreSource::Archive { .. }) => false,
        }
    }
}

struct SelectedData {
    owners: BTreeSet<Address>,
    on: ComputeTarget,
    recovery: Option<Uuid>,
}

// --- [REPORTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "WithdrawnData")]
pub struct DataOutcome {
    pub data: Data,
    pub machines: BTreeSet<Name>,
    pub owners: BTreeSet<Address>,
    pub outcome: RestoreOutcome,
}

impl DataOutcome {
    fn of(restoration: &Restoration, outcomes: &BTreeMap<usize, RestoreOutcome>) -> Vec<Self> {
        let entries = restoration.entries().filter_map(|(index, entry)| Some((entry, *outcomes.get(&index)?)));
        let machines = |entry: &RestoredData| entry.machines().map(|machine| machine.name().clone()).collect();
        entries.map(|(entry, outcome)| Self { data: entry.data.clone(), machines: machines(entry), owners: entry.owners.clone(), outcome }).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "RestoreWithdrawal")]
pub struct Withdrawal {
    pub id: Uuid,
    pub backend: Name,
    pub environment: Name,
    pub outcomes: Vec<DataOutcome>,
}

#[serde_as]
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "RestoredData")]
pub struct Restored {
    #[serde(flatten)]
    pub restoration: Restoration,
    pub outcomes: Vec<DataOutcome>,
    pub retained: Vec<FormerData>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub verified: BTreeMap<String, VerifiedRestore>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub reached: BTreeMap<String, RecoveryEnd>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub unrelayed: BTreeSet<Database>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub withdrawn: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applied: Option<Applied>,
    #[serde_as(serialize_as = "Vec<ErrorReport>")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<String>")]
    pub unstarted: Vec<DeploymentError>,
}

impl Restored {
    fn new(work: &Restoration, completed: CompletedRestore, applied: Option<Applied>) -> Self {
        let CompletedRestore { outcomes, databases, former_archives, unrelayed, withdrawn } = completed;
        let copies = databases.into_iter().filter_map(|(index, installed)| Some((work.entries.get(index)?.data.to_string(), installed.stage.copy))).collect::<Vec<_>>();
        let reached = copies.iter().filter_map(|(data, copy)| Some((data.clone(), copy.recovered?))).collect();
        let verified = copies.into_iter().map(|(data, copy)| (data, copy.verified)).collect();
        let retained = retained(work, &outcomes);
        let entries = work.entries().map(|(index, entry)| match former_archives.get(&index) {
            Some(archives) => RestoredData { former_archives: archives.clone(), ..entry.clone() },
            None => entry.clone(),
        });
        let restoration = Restoration { entries: entries.collect(), ..work.clone() };
        let outcomes = DataOutcome::of(&restoration, &outcomes);
        Self { restoration, outcomes, retained, verified, reached, unrelayed, withdrawn, applied, unstarted: Vec::new() }
    }

    pub(crate) fn failures(self) -> impl Iterator<Item = DeploymentError> {
        let is_withdrawn = self.withdrawn.is_some();
        let is_missed = move |entry: &DataOutcome| match entry.outcome {
            RestoreOutcome::Restored => false,
            RestoreOutcome::Unreached => true,
            RestoreOutcome::Undone | RestoreOutcome::Lost | RestoreOutcome::Undecided => !is_withdrawn,
        };
        let missed = self.outcomes.into_iter().filter(is_missed).map(|DataOutcome { data, outcome, .. }| refused(data, outcome));
        let applied = self.applied.into_iter().flat_map(|applied| {
            let waiting = applied.outcome.withheld().next().map(|_| DeploymentError::Unresolved("restored app activation"));
            applied.outcome.into_errors().chain(waiting)
        });
        missed.chain(applied).chain(self.unstarted)
    }
}

// --- [MACHINES]

impl Machines<'_> {
    fn has_lost(&self, entry: &RestoredData) -> bool { is_gone(&self.claim.state(), entry) }

    async fn open<'opened>(&'opened self, entry: &'opened RestoredData) -> Result<Opened<'opened>, DeploymentError> {
        match entry.data.in_cluster(self.operator, self.state, Some(self.claim)).await? {
            Some(opened) => Ok(opened),
            None => {
                let machine = entry.holder(self.state).ok_or_else(|| refused(&entry.data, "has no recorded machine. Apply its current placement first"))?;
                entry.data.open((&self.reach(machine).await?.docker, &self.operator.project, self.operator.home()), self.state, self.bound).await
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SELECTION]

fn select(placement: &Intent, state: &Snapshot, awaited: &lost_machine::Awaited<'_>, scope: RestoreScope, extent: Option<&Extent>) -> Result<BTreeMap<Data, SelectedData>, DeploymentError> {
    let resources = &placement.resources;
    let is_wanted = |data: &Data| match scope {
        RestoreScope::Selected | RestoreScope::Server => extent.is_none_or(|extent| extent.selects(data)),
        RestoreScope::Databases => matches!(data, Data::Database(_) | Data::KeyValue(_)),
        RestoreScope::MachineRecovery => awaited.archive(data).is_some(),
    };
    let volumes = resources.volumes.iter().map(|volume| (Address::from(&volume.id), volume)).collect::<BTreeMap<_, _>>();
    let writable = declared(&resources.instances, volumes.keys().cloned()).filter(|source| !source.is_read() && is_wanted(&source.data));
    let checked = writable.map(|source| {
        source.require_applied(state, volumes.get(&source.owner).copied())?;
        Ok::<_, DeploymentError>((source.data, [source.owner]))
    });
    let groups = process_results(checked, |sources| zirbana::errors::grouped::<_, _, BTreeSet<_>>(sources))?;
    awaited.iter().filter(|(data, _)| is_wanted(data)).try_for_each(|(data, archive)| {
        let owners = groups.get(data);
        owners.is_some_and(|owners| archive.owners.is_empty() || *owners == archive.owners).ok_or_else(|| refused(data, "its lost ownership changed"))
    })?;
    let selected = groups.into_iter().map(|(data, writers)| {
        let shared = data.instance().map(|instance| state.services.stored(instance)?.ownership()).transpose()?;
        let owners = match shared {
            Some(ownership) if matches!(ownership.engine, Engine::KeyValue(_)) => ownership.shares.values().cloned().collect(),
            _ => writers,
        };
        let (on, recovery) = (data.target(state)?, awaited.archive(&data).map(|awaited| awaited.reservation));
        Ok::<_, DeploymentError>((data, SelectedData { owners, on, recovery }))
    });
    selected.collect()
}

impl<P: ServicePlacement> Declared<'_, P> {
    fn require_applied<M>(&self, state: &Snapshot, volume: Option<&Volume<M>>) -> Result<(), DeploymentError> {
        self.data.covered(state).ok_or_else(|| refused(&self.data, "another resource owns its data or archive history"))?;
        let is_applied = match (self.share, volume) {
            (Some((instance, share)), _) => {
                let ownership = state.services.stored(instance.name())?.ownership()?;
                let stored = instance.volume.as_ref().map_or_else(|| instance.address(), Address::from);
                instance.hosting.engine() == Some(ServiceEngine::from(&ownership.engine))
                    && instance.category == ownership.category
                    && instance.address() == state.services.address(instance.name())
                    && state.service_volumes(instance.name()).any(|volume| volume.owner() == stored)
                    && ownership.shares.get(share.object()) == Some(&self.owner)
            }
            (None, Some(volume)) => state.volumes.named.get(&volume.id).is_some_and(|recorded| recorded.storage.matches(volume.storage.as_ref())),
            (None, None) => false,
        };
        is_applied.ok_or_else(|| refused(&self.data, "its deployed engine, volume or writable owner differs from the declaration. Apply the definition before restoring its data"))
    }
}

// --- [PLANS]

pub(crate) async fn plan(
    run: &Run,
    document: &Document,
    environment: &Name,
    host: &Host,
    selection: Option<(Extent, RestorePoint)>,
    keep_until: Option<Timestamp>,
    unsent: BTreeSet<String>,
) -> Result<Restoration, DeploymentError> {
    let archives = Archives::holding(run, document, environment, host, selection.as_ref().and_then(|(extent, point)| Some((extent.one()?, point.archive()?)))).await?;
    let keep = archives.policy.schedule.map(|policy| policy.keep).or_else(|| archives.policy.continuous.map(|policy| policy.keep.into()));
    let deadline = keep_until.or_else(|| keep.map(lock_end)).filter(|until| *until > Timestamp::now());
    let planning = run.bounded(async || {
        let state = archives.operator.state().await?;
        archives.require_awaited(&state)?;
        server::Open::of(&state).map_or(Ok(()), |open| Err(open.unfinished()))?;
        match Open::of(&state) {
            Some(open) if !open.work.matches(selection.as_ref()) || !unsent.is_subset(&open.work.unsent) => Err(open.unfinished()),
            Some(Open { work, stage: RestoreStage::Exchanging { exchange, .. }, .. }) => archives.revised(run, &state, work.progressed(Some(exchange)), exchange, deadline).await,
            Some(open) => Ok(open.work.progressed(open.stage.exchange())),
            None => {
                let keep_until = deadline.ok_or_else(|| refused(environment, "state a future time with --keep-until, or declare `schedule` or `continuous` with `keep`"))?;
                Ok(Restoration { unsent, ..archives.restoration(run, &state, selection.as_ref(), keep_until).await? })
            }
        }
    });
    planning.await
}

impl Archives<'_> {
    async fn restoration(&self, run: &Run, state: &Snapshot, selection: Option<&(Extent, RestorePoint)>, keep_until: Timestamp) -> Result<Restoration, DeploymentError> {
        let Self { operator, named, policy, .. } = self;
        let placement = placement(operator.document, named, &state.native())?;
        let awaited = lost_machine::Awaited::of(state);
        let (extent, point) = selection.map_or((None, const { &RestorePoint::Archive(Selection::Latest) }), |(extent, point)| (Some(extent), point));
        let scope = match extent {
            Some(extent) => extent.scope(),
            None if awaited.is_empty() => RestoreScope::Databases,
            None => RestoreScope::MachineRecovery,
        };
        let selected = select(&placement, state, &awaited, scope, extent)?;
        let environment = named.id.name();
        let missing =
            || refused(extent.map_or_else(|| environment.to_string(), Extent::to_string), "choose a deployed database, key-value store, volume or self-hosted bucket. Adopt an existing one first");
        (!selected.is_empty()).ok_or_else(missing)?;
        let (id, repository) = (Uuid::now_v7(), self.repository().await?);
        let reading = stream::iter(selected).map(async |(data, SelectedData { owners, on, recovery })| {
            let docker;
            let opened = match data.in_cluster(operator, state, None).await? {
                Some(opened) => opened,
                None => {
                    docker = data.docker(operator, state).await?;
                    data.open((&docker, &operator.project, operator.home()), state, run.parallel).await?
                }
            };
            let borrowers = state.borrowers(&owners).filter(|(_, access)| *access == Access::Write).map(|(backend, _)| backend.clone()).collect();
            let waiting = awaited.archive(&data).map(|awaited| &awaited.source);
            let chosen = match (point, waiting) {
                (RestorePoint::Instant(target), _) => Either::Left(Either::Left(*target)),
                (RestorePoint::Archive(Selection::Latest), Some(AwaitedSource::Continuous { recovery, .. })) => Either::Left(Either::Right(recovery)),
                (RestorePoint::Archive(archive), _) => Either::Right(archive),
            };
            let archive = match chosen {
                Either::Right(archive) => archive,
                Either::Left(target) => {
                    let (recovered, change, space) = self.recovered(run, state, &opened, target).await?;
                    let source = RestoreSource::Continuous { recovery: recovered, machine: data.machine(state)?.clone().try_into()? };
                    return Ok(RestoredData { data, source, owners, borrowers, recovery, change, space: Some(space), former_archives: Vec::new() });
                }
            };
            let pinned = waiting.and_then(AwaitedSource::archive).filter(|pinned| archive.selects(pinned));
            let archive = match pinned {
                Some(pinned) => repository.refresh(pinned).await?,
                None => repository.select(&data.subject(state), archive).await?.ok_or_else(|| ArchiveError::Missing(Box::new(data.clone())))?,
            };
            let (contents, file) = self.read(&data, &archive).await?;
            let change = opened.compare(&contents, &file).await?;
            let space = opened.space(&contents).await?;
            let former_archives = if change.former_location(id).is_some() {
                Vec::new()
            } else {
                super::check_lock(repository, policy).await?;
                vec![FormerArchive { id: Uuid::now_v7(), keep_until }]
            };
            Ok::<_, DeploymentError>(RestoredData { data, source: RestoreSource::Archive { archive, on }, owners, borrowers, recovery, change, space, former_archives })
        });
        let entries = reading.buffered(run.parallel.get()).try_collect().await?;
        Ok(Restoration {
            id,
            backend: operator.document.backend.clone().into(),
            environment: environment.clone().into(),
            store: policy.store.clone().into(),
            scope,
            keep_until,
            unsent: BTreeSet::new(),
            entries,
        })
    }

    async fn recovered(&self, run: &Run, state: &Snapshot, opened: &Opened<'_>, chosen: Either<Target, &Recovery>) -> Result<(Recovery, DataChange, RequiredSpace), DeploymentError> {
        const SIZE: &str = "SELECT pg_database_size(current_database())";
        let Opened::Postgres { target, name } = opened else { return Err(refused(opened, "returns to an instant only where it is a PostgreSQL database")) };
        let recovery = match chosen {
            Either::Left(instant) => archiving::recovery(run, &self.operator, self.named, state, target.stored.name, instant).await?.1,
            Either::Right(recovery) => recovery.clone(),
        };
        let server = target.postgres()?;
        let restoration = docker::Restoration::of(&server, name).await?;
        let size = server.with_cluster(name, None, async |connection| Ok(sqlx::query_scalar::<_, i64>(SIZE).fetch_one(connection).await?)).await?;
        let volume = target.docker.volume(&target.volume()).await?;
        let space = opened.room(target.docker, volume.as_ref(), recovery.backup().bytes.saturating_add(u64::try_from(size).unwrap_or_default())).await?;
        Ok((recovery, DataChange::Recovery { restoration }, space))
    }

    async fn revised(&self, run: &Run, state: &Snapshot, plan: Restoration, exchange: &Exchange, deadline: Option<Timestamp>) -> Result<Restoration, DeploymentError> {
        let (operator, repository) = (&self.operator, self.repository().await?);
        let revising = stream::iter(plan.entries.into_iter().enumerate()).map(async |(index, entry)| {
            let is_settled = matches!(exchange.writes.get(&index), Some(Write::Completed | Write::Unreached)) || is_gone(state, &entry);
            let (DataChange::Bucket { restore }, Some(archive), [saved @ .., last], false) = (&entry.change, entry.source.archive(), entry.former_archives.as_slice(), is_settled) else {
                return Ok(entry);
            };
            let is_saved = repository.find(&entry.data.subject(state), &last.id.into()).await?.is_some();
            let docker = operator.docker(entry.holder(state), state).await?;
            let opened = entry.data.open((&docker, &operator.project, operator.home()), state, run.parallel).await?;
            let (contents, file) = self.read(&entry.data, &repository.refresh(archive).await?).await?;
            let remaining = opened.compare(&contents, &file).await?;
            if is_saved && remains(restore, &remaining)? {
                return Ok(entry);
            }
            let keep_until = deadline.map_or(last.keep_until, |deadline| deadline.max(last.keep_until));
            let (history, id) = if is_saved { (entry.former_archives.as_slice(), Uuid::now_v7()) } else { (saved, last.id) };
            let former_archives = history.iter().copied().chain([FormerArchive { id, keep_until }]).collect();
            Ok::<_, DeploymentError>(RestoredData { change: remaining, former_archives, ..entry })
        });
        let entries = revising.buffered(run.parallel.get()).try_collect().await?;
        Ok(Restoration { entries, ..plan })
    }
}

fn remains(reviewed: &BucketRestore, current: &DataChange) -> Result<bool, DeploymentError> {
    let DataChange::Bucket { restore } = current else { return Ok(false) };
    match reviewed.covers(restore) {
        Ok(()) => Ok(true),
        Err(BucketError::Changed(_)) => Ok(false),
        Err(error) => Err(bucket_error(error)),
    }
}

// --- [REVISION]

impl RestoreStage {
    fn revised(self, work: &Restoration, plan: &Restoration) -> Result<Self, DeploymentError> {
        let current = work.progressed(self.exchange());
        let is_same_restore = *plan == Restoration { entries: plan.entries.clone(), ..current.clone() } && plan.entries.len() == current.entries.len();
        let refusal = || refused(&plan.environment, format_args!("restore {} went on with other changes than the plan. Preview it again", plan.id));
        is_same_restore.ok_or_else(refusal)?;
        let changed = plan.entries().zip(&current.entries).filter(|((_, next), former)| next != former).map(|((index, next), former)| Some((index, next.revision(former)?)));
        match (self, changed.collect::<Option<BTreeMap<_, _>>>().ok_or_else(refusal)?) {
            (stage, buckets) if buckets.is_empty() => Ok(stage),
            (Self::Exchanging { pause, exchange }, revised) if revised.keys().all(|index| exchange.writes.get(index).is_none_or(|write| *write == Write::Begun)) =>
                Ok(Self::Exchanging { pause, exchange: Exchange { buckets: exchange.buckets.into_iter().chain(revised).collect(), ..exchange } }),
            _ => Err(refusal()),
        }
    }
}

impl RestoredData {
    fn revision(&self, former: &Self) -> Option<RevisedBucket> {
        let (DataChange::Bucket { restore }, DataChange::Bucket { .. }) = (&self.change, &former.change) else { return None };
        let has_history = match (self.former_archives.as_slice(), former.former_archives.as_slice()) {
            ([saved @ .., next], former) if saved == former => saved.iter().all(|former| former.id != next.id),
            ([saved @ .., next], [former @ .., last]) => saved == former && next.id == last.id && next.keep_until >= last.keep_until,
            ([], _) | (_, []) => false,
        };
        let is_same_data = *self == Self { change: self.change.clone(), former_archives: self.former_archives.clone(), ..former.clone() };
        (has_history && is_same_data).then(|| RevisedBucket { restore: restore.clone(), former_archives: self.former_archives.clone() })
    }
}

// --- [LOSS]

fn is_gone(state: &Snapshot, entry: &RestoredData) -> bool {
    let awaited = lost_machine::Awaited::of(state).archive(&entry.data).map(|awaited| awaited.reservation);
    entry.holder(state).is_some_and(|machine| !state.retains_work(machine)) || awaited.is_some_and(|reservation| entry.recovery != Some(reservation))
}

fn is_replaced(state: &Snapshot, entry: &RestoredData, since: Timestamp) -> bool {
    match &entry.change {
        DataChange::Postgres { restoration, .. } | DataChange::Recovery { restoration } => {
            let system = entry.data.instance().and_then(|instance| state.services.instances.get(instance)?.cluster()?.system);
            system != Some(restoration.system)
        }
        DataChange::KeyValue { .. } | DataChange::Bucket { .. } | DataChange::Volume { .. } | DataChange::Claim { .. } =>
            entry.machines().filter_map(|machine| state.record(&Address::from(machine))?.current.as_ref()).any(|ordered| ordered.at > since),
    }
}

// --- [WITHDRAWAL]

pub(crate) async fn withdrawal(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<Withdrawal, DeploymentError> {
    let named = crate::definition::target::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host);
    run.bounded(async || {
        let state = operator.state().await?;
        let open = Open::of(&state).ok_or_else(|| refused(environment, "has no open restore of archives to give up. Name a hosted service to give up its restore"))?;
        let Restoration { id, backend, environment, .. } = open.work.clone();
        Ok(Withdrawal { id, backend: backend.0, environment: environment.0, outcomes: DataOutcome::of(open.work, &open.stage.outcomes(open.work, &state)) })
    })
    .await
}

async fn withdraw(claim: &Claim, address: &Address, reason: String) -> Result<Result<(), Fault>, DeploymentError> {
    let withdrawing = claim.record(address, |record| match record.stage::<RestoreStage>() {
        Some(_) => record.withdraw(reason, RestoreStage::undo::<DeploymentError>),
        None => {
            record.reject(reason);
            Ok(())
        }
    });
    Ok(withdrawing.await?)
}

// --- [DEPARTURE]

impl RestoreStage {
    fn sparing(self, machine: &Id<{ Kind::Machine }>, standing: &BTreeSet<Address>) -> Self {
        let stays = |owner: &Address| !Address::from(machine).contains(owner) && !standing.contains(owner);
        let spared = |Pause { writers, deploys }: Pause| Pause { writers: writers.into_iter().filter(|(on, _)| on != machine).collect(), deploys: deploys.into_iter().filter(stays).collect() };
        match self {
            Self::Resuming { pause, exchange } => Self::Resuming { pause: spared(pause), exchange },
            Self::Activating { owners, completed } => Self::Activating { owners: owners.into_iter().filter(stays).collect(), completed },
            Self::Undoing { pause, reason } => Self::Undoing { pause: pause.map(spared), reason },
            Self::Abandoning { pause, exchange, reason } => Self::Abandoning { pause: spared(pause), exchange, reason },
            running @ (Self::Reserving | Self::Loading { .. } | Self::Pausing(_) | Self::Sealing(_) | Self::Preserving(_) | Self::Exchanging { .. }) => running,
        }
    }
}

impl Open<'_> {
    fn sparing(&self, state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> RestoreStage { self.stage.clone().sparing(machine, &standing(state, machine).collect()) }

    fn holds_up(&self, state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> bool {
        let is_exchanged = matches!(self.stage, RestoreStage::Activating { .. });
        self.sparing(state, machine) != *self.stage || !is_exchanged && self.work.entries.iter().any(|entry| entry.holder(state) == Some(machine.name()))
    }
}

pub(crate) async fn withdraw_for(run: &Run, operator: &Operator<'_>, machine: &Machine) -> Result<Vacancy, DeploymentError> {
    let id = &machine.id;
    let is_due = |open: &Open<'_>, state: &Snapshot| !state.availability(machine).accepts_work() && (!open.finishes_alone() || open.sparing(state, id) != *open.stage);
    let recovering = server::withdraw_for(run, operator, machine).await?;
    let state = run.bounded(async || operator.state().await).await?;
    let Some(open) = Open::of(&state).filter(|open| open.holds_up(&state, id)) else { return Ok(recovering) };
    let ending = is_due(&open, &state).then(|| {
        operator.claimed(run, Scope::write([Address::from(Segment::Backup)]), format!("end the restore on {id}"), async |claim| {
            let state = claim.state();
            let Some(open) = Open::of(&state).filter(|open| open.holds_up(&state, id) && is_due(open, &state)) else { return Ok(()) };
            let ended = if open.finishes_alone() {
                let spared = open.sparing(&state, id);
                claim.record(open.address, |record| record.revise(|_: RestoreStage| Ok::<_, Fault>(spared))).await?
            } else {
                withdraw(claim, open.address, format!("{id} leaves service, and it holds data of the restore")).await?
            };
            ended.map_err(|_| open.unfinished())
        })
    });
    match OptionFuture::from(ending).await.transpose() {
        Ok(_) => Ok(Vacancy::Waiting { reason: format!("restore {} on it ends first", open.work.id) }),
        Err(failure) => match failure.find() {
            Some(held @ StateFailure::Held { .. }) => Ok(Vacancy::Waiting { reason: held.to_string() }),
            _ => Err(failure),
        },
    }
}

// --- [RETURN]

fn unsettled<'state>(recorded: &'state Snapshot, state: &'state Snapshot, machine: &'state Name) -> impl Iterator<Item = (&'state Restoration, &'state CompletedRestore, BTreeSet<usize>)> {
    completed(recorded).filter_map(move |(ended, work, result)| {
        let is_here = |entry: &RestoredData| entry.machines().map(Id::name).chain(entry.holder(state)).any(|on| on == machine) && !is_gone(state, entry);
        let is_superseded = |entry: &RestoredData| is_replaced(state, entry, ended) || is_restored_since(recorded, ended, |data| *data == entry.data);
        let left = work.entries().filter(|(index, _)| result.outcomes.get(index) == Some(&RestoreOutcome::Unreached));
        let left = left.filter(|(_, entry)| is_here(entry) && !is_superseded(entry)).map(|(index, _)| index).collect::<BTreeSet<_>>();
        (!left.is_empty()).then_some((work, result, left))
    })
}

pub(crate) async fn settle_for(run: &Run, operator: &Operator<'_>, claim: &Claim, machine: &Machine) -> Result<Vacancy, DeploymentError> {
    let (state, name) = (run.bounded(async || operator.state().await).await?, machine.id.name());
    if unsettled(&state, &state, name).next().is_none() {
        return Ok(Vacancy::Ready);
    }
    let holding = match claim.beside(BTreeSet::from([Address::from(Segment::Backup)])).await {
        Err(held @ StateFailure::Held { .. }) => return Ok(Vacancy::Waiting { reason: held.to_string() }),
        claimed => claimed?,
    };
    let settling = run.bounded(async || {
        let (recorded, state) = (holding.state(), claim.current().await?);
        for (work, result, left) in unsettled(&recorded, &state, name) {
            work.settle(run, operator, (claim, &holding), result, &left).await?;
        }
        Ok::<_, DeploymentError>(())
    });
    let settled = settling.await;
    match DeploymentError::contained(holding.finish(settled).await)? {
        Ok(()) => Ok(Vacancy::Ready),
        Err(failure) if run.interrupted().now_or_never().is_some() => Err(failure),
        Err(failure) =>
            Ok(Vacancy::Waiting { reason: format!("a restore ended without the data on it, which has to serve again first. If its server is gone, `apply` makes it again: {}", Report::new(failure)) }),
    }
}

// --- [CONTINUATION]

pub(crate) async fn tick(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<(), DeploymentError> {
    let operator = Operator::connecting(run, document, Some(crate::definition::target::environment(document, environment)?), host);
    let restored = carry_on(run, &operator, |_| true).await;
    let returned = server::go_on(run, &operator, |_| true).await;
    let copied = copies::go_on(run, &operator).await;
    DeploymentError::all([restored, returned, copied, restoration::go_on(run, &operator).await].into_iter().filter_map(Result::err))
}

pub(crate) async fn go_on(run: &Run, operator: &Operator<'_>) -> Result<(), DeploymentError> {
    server::go_on(run, operator, ReturnStage::has_paused).await?;
    carry_on(run, operator, RestoreStage::has_paused).await
}

async fn carry_on(run: &Run, operator: &Operator<'_>, is_due: impl Fn(&RestoreStage) -> bool) -> Result<(), DeploymentError> {
    let state = run.bounded(async || operator.state().await).await?;
    let Some(open) = Open::of(&state).filter(|open| open.finishes_alone() && is_due(open.stage)) else { return Ok(()) };
    DeploymentError::all(open.work.progressed(open.stage.exchange()).finish(run, operator).await?.failures())
}

pub(crate) fn activated(state: &mut Snapshot, is_left: impl Fn(&Address) -> bool) {
    let activating = state.records.values_mut().filter_map(|record| {
        let Some(RestoreStage::Activating { owners, completed }) = record.stage() else { return None };
        (completed.outcomes.values().all(|outcome| *outcome != RestoreOutcome::Lost) && !owners.iter().any(&is_left)).then_some((record, completed))
    });
    activating.for_each(|(record, completed)| record.complete(Restoration::complete(completed, ())));
}

// --- [QUESTIONS]

pub(crate) fn paused(state: &Snapshot) -> BTreeSet<Address> { &Open::of(state).filter(|open| open.stage.has_paused()).map_or_default(|open| open.owners()) | &server::paused(state) }

fn is_restored_since(state: &Snapshot, since: Timestamp, is_same: impl Fn(&Data) -> bool) -> bool {
    completed(state).any(|(ended, work, result)| ended > since && work.entries().any(|(index, entry)| result.outcomes.get(&index) == Some(&RestoreOutcome::Restored) && is_same(&entry.data)))
}

pub(crate) fn unrelayed(state: &Snapshot) -> BTreeSet<Database> {
    let left = completed(state).flat_map(|(ended, _, result)| result.unrelayed.iter().filter(move |database| !is_restored_since(state, ended, |data| data.database() == Some(*database))));
    left.cloned().chain(lost_machine::Awaited::of(state).databases(state)).collect()
}

// --- [TEXT]

impl fmt::Display for Restoration {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Restore {} in {}. Databases load while programs go on. During the exchange, writers and the outbox relay stop", self.id, self.environment)?;
        self.entries.iter().try_for_each(|entry| entry.fmt(out))?;
        self.unsent.iter().try_for_each(|queue| writeln!(out, "  Jobs of {queue} that the archive never sent go on without the rows they were sent with"))?;
        let has_former = self.entries.iter().any(|entry| entry.change.former_location(self.id).is_some());
        if has_former { writeln!(out, "Former database contents stay until at least {}", self.keep_until) } else { Ok(()) }
    }
}

impl fmt::Display for RestoredData {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { data, source, owners, borrowers, change, space, former_archives, .. } = self;
        match source {
            RestoreSource::Archive { archive, on } => writeln!(out, "{data} on {on} from {} at {}", ArchiveId::from(archive), archive.captured),
            RestoreSource::Continuous { recovery, machine } => writeln!(out, "{data} on {} from the continuous archive of its server at {}", machine.name(), recovery.target()),
        }?;
        owners.iter().filter(|owner| data.owner() != Some(*owner)).try_for_each(|owner| writeln!(out, "  {owner}"))?;
        borrowers.iter().try_for_each(|backend| writeln!(out, "  {backend} writes to it too, and nothing here stops its programs. Stop them there first"))?;
        match change {
            DataChange::Postgres { source_system, reader, bytes, required_bytes, excluded, objects, .. } => {
                writeln!(out, "  Cluster {source_system}, {bytes} bytes. Requires {reader} and {required_bytes} free bytes including WAL")?;
                excluded.iter().try_for_each(|extension| writeln!(out, "  Comes without {extension}"))?;
                objects.iter().try_for_each(|object| writeln!(out, "  {} changes from {} to {}", object.object, object.current, object.archive))?;
            }
            DataChange::Recovery { .. } if self.recovery.is_some() => writeln!(out, "  What was written to it after that instant is lost with its machine")?,
            DataChange::Recovery { .. } => writeln!(out, "  What was written to it after that instant stays in the former database alone")?,
            DataChange::KeyValue { current_keys, archived_keys, capacity, .. } =>
                writeln!(out, "  {current_keys} live keys, {archived_keys} keys in the restored archive, with which the server {capacity}")?,
            DataChange::Bucket { restore } => write!(out, "{restore}")?,
            DataChange::Volume { volume, .. } => writeln!(out, "  Replace the contents of volume {volume}")?,
            DataChange::Claim { claim, .. } => writeln!(out, "  Load the archive beside the present files of claim {claim}, and replace them at once when its programs have stopped")?,
        }
        if let RestoreSource::Continuous { recovery, .. } = source {
            let (BaseBackup { label, kind, completed, .. }, replayed) = (recovery.backup(), ByteSize(recovery.replayed_bytes()));
            writeln!(out, "  Reads {kind} base backup {label} of {completed} and replays at most {replayed} of log on timeline {}, beside the server", recovery.timeline())?;
        }
        space.iter().try_for_each(|RequiredSpace { bytes, available }| match available {
            Some(available) => writeln!(out, "  Needs {}, and {} are free there beside the present contents", ByteSize(*bytes), ByteSize(*available)),
            None => writeln!(out, "  Needs {}. How much is free there could not be read", ByteSize(*bytes)),
        })?;
        former_archives.iter().try_for_each(|FormerArchive { id, keep_until }| writeln!(out, "  Archive the contents found then as {id} until {keep_until}"))
    }
}

impl fmt::Display for DataOutcome {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "  {}", self.data)?;
        iter::zip(&self.machines, iter::once(" on ").chain(iter::repeat(", "))).try_for_each(|(machine, lead)| write!(out, "{lead}{machine}"))?;
        writeln!(out, " {}", self.outcome)
    }
}

impl fmt::Display for Withdrawal {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Give up restore {} in {}. Afterwards:", self.id, self.environment)?;
        self.outcomes.iter().try_for_each(|entry| entry.fmt(out))
    }
}

impl fmt::Display for Restored {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { restoration, outcomes, retained, verified, reached, unrelayed, withdrawn, applied, unstarted } = self;
        match withdrawn {
            Some(reason) => writeln!(out, "Gave up restore {} in {}: {reason}", restoration.id, restoration.environment)?,
            None => writeln!(out, "Restored {} in {}", restoration.id, restoration.environment)?,
        }
        outcomes.iter().filter(|entry| withdrawn.is_some() || entry.outcome != RestoreOutcome::Restored).try_for_each(|entry| entry.fmt(out))?;
        verified.iter().try_for_each(|(database, verified)| verified.changed.iter().try_for_each(|difference| writeln!(out, "  {database} {difference}")))?;
        reached.iter().try_for_each(|(database, end)| writeln!(out, "  {database} holds what its server held at {end}"))?;
        unrelayed.iter().try_for_each(|database| writeln!(out, "  Messages of {database} stay in its outbox until it is restored again, as its queues disagree with the databases beside it"))?;
        retained.iter().try_for_each(|former| writeln!(out, "  {} keeps its former data at {} until at least {}", former.data, former.location, restoration.keep_until))?;
        let archived = restoration.entries.iter().flat_map(|entry| entry.former_archives.iter().map(move |former| (&entry.data, former)));
        archived.into_iter().try_for_each(|(data, FormerArchive { id, keep_until })| writeln!(out, "  {data} has its former contents in archive {id}, kept until {keep_until}"))?;
        applied.iter().try_for_each(|applied| write!(out, "{applied}"))?;
        unstarted.iter().try_for_each(|failure| writeln!(out, "  Does not run again yet: {}", Report::new(failure)))
    }
}
