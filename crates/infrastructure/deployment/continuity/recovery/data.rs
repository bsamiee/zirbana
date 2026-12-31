use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use bytesize::ByteSize;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools, process_results};
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::grant::Access;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id};
use zirbana::volume::Volume;
use zirbana_backup::{ArchiveId, Selection};
use zirbana_object_storage::{BucketError, BucketRestore};
use zirbana_placement::placement::Intent;
use zirbana_placement::services::ServicePlacement;
use zirbana_postgres::backup::VerifiedRestore;
use zirbana_postgres::docker::{self, RecoveryEnd};
use zirbana_postgres::pgbackrest::{BaseBackup, Recovery, Target};

use super::{DataOutcome, Open, Remains, completed};
use crate::DeploymentError;
use crate::continuity::data::{Declared, Opened, bucket_error, declared};
use crate::continuity::{ArchiveError, Archives, check_lock, lock_end, lost_machine, refused};
use crate::definition::target::placement;
use crate::operator::{Context, Operator};
use crate::state::Snapshot;
use crate::state::availability::AwaitedSource;
use crate::state::record::Engine;
use crate::state::work::continuity::{
    CompletedRestore, Data, DataChange, Database, FormerArchive, FormerData, RequiredSpace, Restoration, RestoreOutcome, RestoreScope, RestoreSource, RestoreStage, RestoredData, Selector, Write,
};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SELECTION]

impl RestoreScope {
    fn includes(&self, data: &Data, awaited: &lost_machine::Awaited<'_>) -> bool {
        match self {
            Self::Selected(selector) => selector.selects(data),
            Self::Server(instance) => data.database().is_some_and(|database| database.instance == *instance),
            Self::Databases => matches!(data, Data::Database(_) | Data::KeyValue(_)),
            Self::MachineRecovery => awaited.archive(data).is_some(),
        }
    }
}

pub(super) enum RestorePoint {
    Archive(Selection),
    Instant(Target),
}

impl RestorePoint {
    fn reads(&self, source: &RestoreSource) -> bool {
        match (self, source) {
            (Self::Archive(selection), RestoreSource::Archive { archive, .. }) => selection.selects(archive),
            (Self::Instant(target), RestoreSource::Continuous { recovery, .. }) => recovery.target() == *target,
            (Self::Archive(Selection::Latest), RestoreSource::Continuous { recovery, .. }) => recovery.target() == Target::Newest,
            (Self::Archive(Selection::Exact(_)), RestoreSource::Continuous { .. }) | (Self::Instant(_), RestoreSource::Archive { .. }) => false,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Selected {
    pub(super) owners: BTreeSet<Address>,
    pub(super) on: ComputeTarget,
    pub(super) recovery: Option<Uuid>,
}

impl fmt::Display for Selected {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "on {} for {}", self.on, self.owners.iter().format(", "))?;
        self.recovery.iter().try_for_each(|reservation| write!(out, ", awaited since the loss of its machine in reservation {reservation}"))
    }
}

// --- [PLANS]

impl Restoration {
    pub(super) fn entries(&self) -> impl Iterator<Item = (usize, &RestoredData)> { self.entries.iter().enumerate() }

    fn repeats(&self, scope: &RestoreScope, point: &RestorePoint) -> bool {
        let is_whole = |scope: &RestoreScope| matches!(scope, RestoreScope::Databases | RestoreScope::MachineRecovery);
        is_whole(&self.scope) && is_whole(scope)
            || self.scope == *scope && self.entries.iter().all(|entry| point.reads(&entry.source) || entry.recovery.is_some() && matches!(point, RestorePoint::Archive(Selection::Latest)))
    }

    pub(super) fn with(&self, completed: &CompletedRestore, outcome: RestoreOutcome) -> impl Iterator<Item = (usize, &RestoredData)> {
        self.entries().filter(move |(index, _)| completed.outcomes.get(index) == Some(&outcome))
    }

    pub(super) fn replaced(&self, completed: &CompletedRestore) -> impl Iterator<Item = (usize, &RestoredData, FormerData)> {
        self.with(completed, RestoreOutcome::Restored).filter_map(|(index, entry)| Some((index, entry, FormerData { data: entry.data.clone(), location: entry.change.former_location(self.id)? })))
    }

    fn outcomes(&self, outcomes: &BTreeMap<usize, RestoreOutcome>) -> Vec<DataOutcome> {
        let entries = self.entries().filter_map(|(index, entry)| Some((entry, *outcomes.get(&index)?)));
        let machines = |entry: &RestoredData| entry.source.machine().map(|machine| machine.name().clone()).into_iter().collect();
        entries.map(|(entry, outcome)| DataOutcome { data: entry.data.clone(), machines: machines(entry), owners: entry.owners.clone(), outcome }).collect()
    }
}

impl RestoredData {
    pub(super) fn holder<'held>(&'held self, state: &'held Snapshot) -> Option<&'held Name> { self.data.machine(state).ok().or_else(|| self.source.machine().map(Id::name)) }

    pub(super) fn is_gone(&self, state: &Snapshot) -> bool {
        let awaited = lost_machine::Awaited::of(state).archive(&self.data).map(|awaited| awaited.reservation);
        self.holder(state).is_some_and(|machine| !state.retains_work(machine)) || awaited.is_some_and(|reservation| self.recovery != Some(reservation))
    }

    pub(super) fn is_replaced(&self, state: &Snapshot, since: Timestamp) -> bool {
        match &self.change {
            DataChange::Postgres { restoration, .. } | DataChange::Recovery { restoration } => {
                let system = self.data.instance().and_then(|instance| state.services.instances.get(instance)?.cluster()?.system);
                system != Some(restoration.system)
            }
            DataChange::KeyValue { .. } | DataChange::Bucket { .. } | DataChange::Volume { .. } | DataChange::Claim { .. } =>
                self.source.machine().and_then(|machine| state.record(&Address::from(machine))?.current.as_ref()).is_some_and(|ordered| ordered.at > since),
        }
    }

    pub(super) fn revises(&self, former: &Self) -> bool {
        let has_history = match (self.former_archives.as_slice(), former.former_archives.as_slice()) {
            ([saved @ .., next], former) if saved == former => saved.iter().all(|former| former.id != next.id),
            ([saved @ .., next], [former @ .., last]) => saved == former && next.id == last.id && next.keep_until >= last.keep_until,
            ([], _) | (_, []) => false,
        };
        let are_buckets = matches!((&self.change, &former.change), (DataChange::Bucket { .. }, DataChange::Bucket { .. }));
        are_buckets && has_history && *self == Self { change: self.change.clone(), former_archives: self.former_archives.clone(), ..former.clone() }
    }
}

impl Open<'_, Restoration> {
    pub(in crate::continuity) fn reserves(&self, selector: &Selector, archive: &ArchiveId) -> bool {
        self.work.entries.iter().filter(|entry| selector.selects(&entry.data)).any(|entry| {
            let is_former = entry.former_archives.iter().any(|former| former.id == archive.id);
            is_former || entry.source.archive().is_some_and(|restored| archive.selects(restored))
        })
    }

    pub(super) fn remains(&self, state: &Snapshot) -> Remains { Remains::Data { outcomes: self.work.outcomes(&self.stage.outcomes(self.work, state)) } }
}

// --- [REPORTS]

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "RestoredData")]
pub struct Restored {
    #[serde(flatten)]
    pub restoration: Restoration,
    pub outcomes: Vec<DataOutcome>,
    pub retained: Vec<FormerData>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub verified: BTreeMap<String, VerifiedRestore>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub reached: BTreeMap<String, RecoveryEnd>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub unrelayed: BTreeSet<Database>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withdrawn: Option<String>,
}

impl Restored {
    pub(super) fn new(work: &Restoration, completed: CompletedRestore) -> Self {
        let (retained, outcomes) = (work.replaced(&completed).map(|(.., former)| former).collect(), work.outcomes(&completed.outcomes));
        let copies = completed.databases.into_iter().filter_map(|(index, installed)| Some((work.entries.get(index)?.data.to_string(), installed.stage.copy))).collect::<Vec<_>>();
        let reached = copies.iter().filter_map(|(data, copy)| Some((data.clone(), copy.recovered?))).collect();
        let verified = copies.into_iter().map(|(data, copy)| (data, copy.verified)).collect();
        Self { restoration: work.clone(), outcomes, retained, verified, reached, unrelayed: completed.unrelayed, withdrawn: completed.withdrawn }
    }

    pub(super) fn missed(&self) -> impl Iterator<Item = DeploymentError> {
        let is_missed = move |entry: &&DataOutcome| match entry.outcome {
            RestoreOutcome::Restored => false,
            RestoreOutcome::Unreached => true,
            RestoreOutcome::Undone | RestoreOutcome::Lost | RestoreOutcome::Undecided => self.withdrawn.is_none(),
        };
        self.outcomes.iter().filter(is_missed).map(|DataOutcome { data, outcome, .. }| refused(data, outcome))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SELECTION]

pub(super) fn select(placement: &Intent, state: &Snapshot, awaited: &lost_machine::Awaited<'_>, scope: &RestoreScope) -> Result<BTreeMap<Data, Selected>, DeploymentError> {
    let resources = &placement.resources;
    let volumes = resources.volumes.iter().map(|volume| (Address::from(&volume.id), volume)).collect::<BTreeMap<_, _>>();
    let writable = declared(&resources.instances, volumes.keys().cloned()).filter(|source| !source.is_read() && scope.includes(&source.data, awaited));
    let checked = writable.map(|source| {
        source.require_applied(state, volumes.get(&source.owner).copied())?;
        Ok::<_, DeploymentError>((source.data, [source.owner]))
    });
    let groups = process_results(checked, |sources| zirbana::errors::grouped::<_, _, BTreeSet<_>>(sources))?;
    awaited.iter().filter(|(data, _)| scope.includes(data, awaited)).try_for_each(|(data, archive)| {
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
        Ok::<_, DeploymentError>((data, Selected { owners, on, recovery }))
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
                ownership.is_of(instance, instance.hosting.engine())
                    && state.service_volumes(instance.name()).any(|volume| volume.owner() == stored)
                    && ownership.shares.get(share.object()) == Some(&self.owner)
            }
            (None, Some(volume)) => state.volumes.named.get(&volume.id).is_some_and(|recorded| recorded.storage() == volume.storage.as_ref()),
            (None, None) => false,
        };
        is_applied.ok_or_else(|| refused(&self.data, "its deployed engine, volume or writable owner differs from the declaration. Apply the definition before restoring its data"))
    }
}

// --- [PLANS]

impl Operator<'_> {
    pub(super) async fn restore_data(
        &self,
        state: &Snapshot,
        scope: RestoreScope,
        point: RestorePoint,
        keep_until: Option<Timestamp>,
        unsent: BTreeSet<String>,
    ) -> Result<Restoration, DeploymentError> {
        let archives = Archives::holding(self, if let (RestoreScope::Selected(selector), RestorePoint::Archive(archive)) = (&scope, &point) { Some((selector, archive)) } else { None }).await?;
        let keep = archives.policy.schedule.map(|policy| policy.keep).or_else(|| archives.policy.continuous.map(|policy| policy.keep.into()));
        let deadline = keep_until.or_else(|| keep.map(lock_end)).filter(|until| *until > Timestamp::now());
        let planning = self.run.bounded(async || {
            archives.require_awaited(state)?;
            let same = Open::<Restoration>::of(state).filter(|open| open.work.repeats(&scope, &point) && unsent.is_subset(&open.work.unsent));
            self.require_only(state, same.as_ref().map(|open| open.work.id))?;
            match same {
                None => {
                    let keep_until = deadline.ok_or_else(|| refused(self.name(), "state a future time with --keep-until, or declare `schedule` or `continuous` with `keep`"))?;
                    archives.restoration(state, scope, &point, keep_until, unsent).await
                }
                Some(Open { work, stage: RestoreStage::Exchanging { writes, .. }, .. }) => archives.revised(state, work, &writes, deadline).await,
                Some(open) => Ok(open.work.clone()),
            }
        });
        planning.await
    }
}

impl Archives<'_> {
    async fn restoration(&self, state: &Snapshot, scope: RestoreScope, point: &RestorePoint, keep_until: Timestamp, unsent: BTreeSet<String>) -> Result<Restoration, DeploymentError> {
        let Self { operator, policy, .. } = self;
        let (placement, awaited) = (placement(operator.document, operator.environment, &state.native())?, lost_machine::Awaited::of(state));
        let selected = select(&placement, state, &awaited, &scope)?;
        (!selected.is_empty()).ok_or_else(|| refused(&scope, "choose a deployed database, key-value store, volume or self-hosted bucket. Adopt an existing one first"))?;
        let (id, repository) = (Uuid::now_v7(), self.repository().await?);
        let reading = stream::iter(selected).map(async |(data, Selected { owners, on, recovery })| {
            let docker;
            let opened = match data.in_cluster(operator, state, None).await? {
                Some(opened) => opened,
                None => {
                    docker = data.docker(operator, state).await?;
                    data.open(&docker, operator.home(), state).await?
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
                    let (recovered, change, space) = self.recovered(state, &opened, target).await?;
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
                check_lock(repository, policy).await?;
                vec![FormerArchive { id: Uuid::now_v7(), keep_until }]
            };
            Ok::<_, DeploymentError>(RestoredData { data, source: RestoreSource::Archive { archive, on }, owners, borrowers, recovery, change, space, former_archives })
        });
        let entries = reading.buffered(operator.run.parallel.get()).try_collect().await?;
        let (backend, environment, store) = (operator.document.backend.clone().into(), operator.name().clone().into(), policy.store.clone().into());
        Ok(Restoration { id, backend, environment, store, scope, keep_until, unsent, entries })
    }

    async fn recovered(&self, state: &Snapshot, opened: &Opened<'_>, chosen: Either<Target, &Recovery>) -> Result<(Recovery, DataChange, RequiredSpace), DeploymentError> {
        const SIZE: &str = "SELECT pg_database_size(current_database())";
        let Opened::Postgres { target, name } = opened else { return Err(refused(opened, "returns to an instant only where it is a PostgreSQL database")) };
        let recovery = match chosen {
            Either::Left(instant) => self.operator.recovery(state, target.stored.name, instant).await?.1,
            Either::Right(recovery) => recovery.clone(),
        };
        let server = target.postgres()?;
        let restoration = docker::Restoration::of(&server, name).await?;
        let size = server.with_cluster(name, async |connection| Ok(sqlx::query_scalar::<_, i64>(SIZE).fetch_one(connection).await?)).await?;
        let volume = target.docker.volume(&target.volume()).await?;
        let space = opened.room(target.docker, volume.as_ref(), recovery.backup().bytes.saturating_add(u64::try_from(size).unwrap_or_default())).await?;
        Ok((recovery, DataChange::Recovery { restoration }, space))
    }

    async fn revised(&self, state: &Snapshot, plan: &Restoration, writes: &BTreeMap<usize, Write>, deadline: Option<Timestamp>) -> Result<Restoration, DeploymentError> {
        let (operator, repository) = (&self.operator, self.repository().await?);
        let revising = stream::iter(plan.entries()).map(async |(index, entry)| {
            let is_settled = matches!(writes.get(&index), Some(Write::Completed(_) | Write::Unreached)) || entry.is_gone(state);
            let (DataChange::Bucket { restore }, Some(archive), [saved @ .., last], false) = (&entry.change, entry.source.archive(), entry.former_archives.as_slice(), is_settled) else {
                return Ok(entry.clone());
            };
            let is_saved = repository.find(&entry.data.subject(state), &last.id.into()).await?.is_some();
            let docker = Context::docker(operator, entry.holder(state), state).await?;
            let opened = entry.data.open(&docker, operator.home(), state).await?;
            let (contents, file) = self.read(&entry.data, &repository.refresh(archive).await?).await?;
            let change = opened.compare(&contents, &file).await?;
            if is_saved && covers(restore, &change)? {
                return Ok(entry.clone());
            }
            let keep_until = deadline.map_or(last.keep_until, |deadline| deadline.max(last.keep_until));
            let (history, id) = if is_saved { (entry.former_archives.as_slice(), Uuid::now_v7()) } else { (saved, last.id) };
            let former_archives = history.iter().copied().chain([FormerArchive { id, keep_until }]).collect();
            Ok::<_, DeploymentError>(RestoredData { change, former_archives, ..entry.clone() })
        });
        Ok(Restoration { entries: revising.buffered(operator.run.parallel.get()).try_collect().await?, ..plan.clone() })
    }
}

fn covers(reviewed: &BucketRestore, current: &DataChange) -> Result<bool, DeploymentError> {
    let DataChange::Bucket { restore } = current else { return Ok(false) };
    match reviewed.covers(restore) {
        Ok(()) => Ok(true),
        Err(BucketError::Changed(_)) => Ok(false),
        Err(error) => Err(bucket_error(error)),
    }
}

pub(super) fn is_restored_since(state: &Snapshot, since: Timestamp, is_same: impl Fn(&Data) -> bool) -> bool {
    completed::<Restoration>(state).any(|(ended, work, result)| ended > since && work.with(result, RestoreOutcome::Restored).any(|(_, entry)| is_same(&entry.data)))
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

impl fmt::Display for Restored {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { restoration, outcomes, retained, verified, reached, unrelayed, withdrawn } = self;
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
        archived.into_iter().try_for_each(|(data, FormerArchive { id, keep_until })| writeln!(out, "  {data} has its former contents in archive {id}, kept until {keep_until}"))
    }
}
