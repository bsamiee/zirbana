use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use bytesize::ByteSize;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Itertools, process_results};
use jiff::Timestamp;
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana::grant::Access;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id};
use zirbana::volume::Volume;
use zirbana_backup::{ArchiveId, Selection};
use zirbana_object_storage::{BucketError, BucketRestore};
use zirbana_placement::placement::Intent;
use zirbana_placement::services::ServicePlacement;
use zirbana_postgres::docker::{RecoveredLogins, RestoreReview};
use zirbana_postgres::pgbackrest::{BaseBackup, Recovery, Target};
use zirbana_valkey::container::Rehearsal;

use super::{DataOutcome, Open};
use crate::DeploymentError;
use crate::continuity::data::{Declared, declared};
use crate::continuity::{Archives, lock_end};
use crate::errors::failure::report;
use crate::operator::{Context, Operator};
use crate::releases::Applied;
use crate::state::Snapshot;
use crate::state::availability::AwaitedSource;
use crate::state::work::continuity::{
    CompletedRestore, Data, DataChange, Database, FormerArchive, FormerData, Proof, RequiredSpace, Restoration, RestoreOutcome, RestoreScope, RestoreStage, RestoredData, Selector, Write,
};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SELECTION]

#[derive(Debug, Clone)]
pub enum RestorePoint {
    Archive(Selection),
    Instant(Target),
}

impl RestorePoint {
    fn reads(&self, entry: &RestoredData) -> bool {
        let target = entry.change.recovery().map(Recovery::target);
        match (self, &entry.archive) {
            (Self::Instant(chosen), _) => target == Some(*chosen),
            (Self::Archive(selection), Some(archive)) => selection.selects(&archive.id),
            (Self::Archive(selection), None) => *selection == Selection::Latest && target == Some(Target::Newest),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Selected {
    pub(super) owners: BTreeSet<Address>,
    pub(super) on: ComputeTarget,
    pub(super) reservation: Option<Uuid>,
}

impl fmt::Display for Selected {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "on {} for {}", self.on, self.owners.iter().format(", "))?;
        self.reservation.iter().try_for_each(|reservation| write!(out, ", awaited since the loss of its machine in reservation {reservation}"))
    }
}

// --- [REPORTS]

#[report]
#[schemars(rename = "RestoredData")]
pub struct Restored {
    #[serde(flatten)]
    pub restoration: Restoration,
    pub outcomes: Vec<DataOutcome>,
    pub retained: Vec<FormerData>,
    pub unrelayed: BTreeSet<Database> = BTreeSet::new(),
    pub withdrawn: Option<String> = None,
    #[serde(skip_deserializing)]
    pub applied: Option<Applied> = None,
    pub unstarted: Vec<DeploymentError> = Vec::new(),
}

impl Restored {
    pub(super) fn new(work: &Restoration, completed: CompletedRestore) -> Self {
        let (retained, outcomes) = (work.former(&completed).retained, work.outcomes(&completed.writes));
        let CompletedRestore { unrelayed, withdrawn, .. } = completed;
        Self { restoration: work.clone(), outcomes, retained, unrelayed, withdrawn, .. }
    }

    pub(crate) fn into_failures(self) -> Vec<DeploymentError> {
        let missed = self.missed().collect::<Vec<_>>();
        iter::chain(missed, self.unsettled()).collect()
    }

    pub(super) fn unsettled(self) -> impl Iterator<Item = DeploymentError> { self.applied.into_iter().flat_map(|applied| applied.outcome.into_errors()).chain(self.unstarted) }

    pub(super) fn missed(&self) -> impl Iterator<Item = DeploymentError> {
        let is_missed = move |entry: &&DataOutcome| match entry.outcome {
            RestoreOutcome::Restored => false,
            RestoreOutcome::Unreached => true,
            RestoreOutcome::Undone | RestoreOutcome::Lost | RestoreOutcome::Undecided => self.withdrawn.is_none(),
        };
        self.outcomes.iter().filter(is_missed).map(|DataOutcome { data, outcome, .. }| DeploymentError::refused(data, outcome))
    }
}

impl fmt::Display for Restored {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { restoration, outcomes, retained, unrelayed, withdrawn, applied, unstarted } = self;
        match withdrawn {
            Some(reason) => writeln!(out, "Gave up restore {} in {}: {reason}", restoration.id, restoration.environment)?,
            None => writeln!(out, "Restored {} in {}", restoration.id, restoration.environment)?,
        }
        outcomes.iter().filter(|entry| withdrawn.is_some() || entry.outcome != RestoreOutcome::Restored).try_for_each(|entry| entry.fmt(out))?;
        outcomes.iter().try_for_each(|DataOutcome { data, verified, reached, .. }| {
            verified.iter().flat_map(|verified| &verified.changed).try_for_each(|difference| writeln!(out, "  {data} {difference}"))?;
            reached.iter().try_for_each(|end| writeln!(out, "  {data} returned to {end}"))
        })?;
        let logins = outcomes.iter().filter_map(|entry| entry.logins.as_ref()).flat_map(|RecoveredLogins { ended, passwordless, withheld }| {
            [(ended, "ended, as they are valid no longer"), (passwordless, "have no password until you set one"), (withheld, "wait for the next `apply`, as they need roles made since")]
        });
        logins.filter(|(logins, _)| !logins.is_empty()).try_for_each(|(logins, state)| writeln!(out, "  Logins that {state}: {}", logins.iter().format(", ")))?;
        unrelayed.iter().try_for_each(|database| writeln!(out, "  Messages of {database} stay in its outbox until it is restored again, as its queues disagree with the databases beside it"))?;
        retained.iter().try_for_each(|former| writeln!(out, "  {} keeps its former data at {} until at least {}", former.data, former.location, restoration.keep_until))?;
        let archived = restoration.entries.iter().flat_map(|entry| entry.former_archives.iter().map(move |former| (&entry.data, former)));
        archived.into_iter().try_for_each(|(data, FormerArchive { id, keep_until })| writeln!(out, "  {data} has its former contents in archive {id}, kept until {keep_until}"))?;
        applied.iter().try_for_each(|applied| write!(out, "{applied}"))?;
        unstarted.iter().try_for_each(|failure| writeln!(out, "  Does not run again yet: {failure}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SELECTION]

pub(super) fn select(placement: &Intent, state: &Snapshot, scope: &RestoreScope) -> Result<BTreeMap<Data, Selected>, DeploymentError> {
    let sharing = |instance: &Name| Ok::<BTreeSet<_>, DeploymentError>(state.services.stored(instance)?.ownership()?.shares.values().cloned().collect());
    if let RestoreScope::Server(instance) = scope
        && state.services.members(instance).count() == 1
    {
        let data = Data::Server(instance.clone());
        let selected = Selected { owners: sharing(instance)?, on: data.target(state)?, reservation: None };
        return Ok(BTreeMap::from([(data, selected)]));
    }
    let resources = &placement.resources;
    let volumes = resources.volumes.iter().map(|volume| (Address::from(&volume.id), volume)).collect::<BTreeMap<_, _>>();
    let writable = declared(&resources.instances, volumes.keys().cloned()).filter(|source| !source.is_read() && scope.includes(&source.data, state));
    let checked = writable.map(|source| {
        source.require_applied(state, volumes.get(&source.owner).copied())?;
        Ok::<_, DeploymentError>((source.data, [source.owner]))
    });
    let groups = process_results(checked, |sources| zirbana::errors::grouped::<_, _, BTreeSet<_>>(sources))?;
    state.awaited_archives().filter(|(data, _)| scope.includes(data, state)).try_for_each(|(data, archive)| {
        let owners = groups.get(data);
        owners.is_some_and(|owners| archive.owners.is_empty() || *owners == archive.owners).ok_or_else(|| DeploymentError::refused(data, "its lost ownership changed"))
    })?;
    let selected = groups.into_iter().map(|(data, writers)| {
        let owners = if let Data::KeyValue(instance) = &data { sharing(instance)? } else { writers };
        let (on, reservation) = (data.target(state)?, state.awaited_archive(&data).map(|awaited| awaited.reservation));
        Ok::<_, DeploymentError>((data, Selected { owners, on, reservation }))
    });
    selected.collect()
}

impl RestoreScope {
    fn includes(&self, data: &Data, state: &Snapshot) -> bool {
        match self {
            Self::Selected(selector) => selector.selects(data),
            Self::Server(instance) => data.database().is_some_and(|database| database.instance == *instance),
            Self::Databases => matches!(data, Data::Database(_) | Data::KeyValue(_)),
            Self::MachineRecovery => state.awaited_archive(data).is_some(),
        }
    }
}

impl<P: ServicePlacement> Declared<'_, P> {
    fn require_applied<M>(&self, state: &Snapshot, volume: Option<&Volume<M>>) -> Result<(), DeploymentError> {
        self.data.require_covered(state)?;
        let is_applied = match (self.share, volume) {
            (Some((instance, share)), _) => {
                let ownership = state.services.stored(instance.name())?.ownership()?;
                let stored = instance.volume.as_ref().map_or_else(|| instance.address(), Address::from);
                ownership.is_of(instance, instance.hosting.engine())
                    && state.service_volumes(instance.name()).any(|volume| volume.owner() == stored)
                    && ownership.shares.get(share.object()) == Some(&self.owner)
            }
            (None, Some(volume)) => state.volumes.declared(&volume.id).is_some_and(|recorded| recorded.storage() == volume.storage.as_ref()),
            (None, None) => false,
        };
        is_applied.ok_or_else(|| DeploymentError::refused(&self.data, "its deployed engine, volume or writable owner differs from the declaration. Apply the definition before restoring its data"))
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
                    let keep_until = deadline.ok_or_else(|| DeploymentError::refused(self.name(), "state a future time with --keep-until, or declare `schedule` or `continuous` with `keep`"))?;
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
        let selected = select(&state.intent(operator)?, state, &scope)?;
        (!selected.is_empty()).ok_or_else(|| DeploymentError::refused(&scope, "choose a deployed database, key-value store, volume or self-hosted bucket. Adopt an existing one first"))?;
        let (id, repository, shared) = (Uuid::now_v7(), self.repository().await?, OnceCell::new());
        let reading = stream::iter(selected).map(async |(data, Selected { owners, on, reservation })| {
            let docker = OnceCell::new();
            let opened = data.open_placed(operator, state, None, async || docker.get_or_try_init(async || data.docker(operator, state).await).await).await?;
            let borrowers = state.borrowers(&owners).filter(|(_, access)| *access == Access::Write).map(|(backend, _)| backend.clone()).collect();
            let waiting = state.awaited_archive(&data).map(|awaited| &awaited.source);
            let (archive, (change, space)) = match (point, waiting) {
                (RestorePoint::Instant(target), _) => {
                    let instance = data.instance().filter(|_| data.is_postgres()).ok_or_else(|| DeploymentError::refused(&data, "returns to an instant only where it is a PostgreSQL database"))?;
                    (None, opened.recovered(shared.get_or_try_init(|| operator.recovery(state, instance, *target)).await?).await?)
                }
                (RestorePoint::Archive(Selection::Latest), Some(AwaitedSource::Continuous { recovery })) => (None, opened.recovered(recovery).await?),
                (RestorePoint::Archive(selection), _) => {
                    let archive = match waiting.and_then(AwaitedSource::try_as_archive_ref).filter(|pinned| selection.selects(&pinned.id)) {
                        Some(pinned) => repository.refresh(pinned).await?,
                        None => self.find(&data, state, selection).await?.0,
                    };
                    let captured = self.read(&data, &archive).await?;
                    (Some(archive), opened.compare(&captured).await?)
                }
            };
            let former_archives = if change.former_location().is_some() {
                Vec::new()
            } else {
                self.require_lock().await?;
                vec![FormerArchive { id: Uuid::now_v7(), keep_until }]
            };
            Ok::<_, DeploymentError>(RestoredData { data, on, archive, owners, borrowers, reservation, change, space, former_archives })
        });
        let read = reading.buffered(operator.run.parallel.get()).try_collect::<Vec<RestoredData>>().await?;
        let entries = read.iter().enumerate().map(|(index, entry)| {
            let replayed = entry.change.recovery().filter(|_| read.iter().take(index).any(|earlier| entry.replayed_with(earlier).is_some()));
            let shared = replayed.map_or(0, |recovery| recovery.backup().bytes);
            RestoredData { space: entry.space.map(|space| RequiredSpace { bytes: space.bytes.saturating_sub(shared), ..space }), ..entry.clone() }
        });
        let entries = entries.collect();
        let (environment, store) = (operator.name().clone().into(), policy.store.clone().into());
        Ok(Restoration { id, environment, store, scope, keep_until, unsent, entries })
    }

    async fn revised(&self, state: &Snapshot, plan: &Restoration, writes: &BTreeMap<usize, Write>, deadline: Option<Timestamp>) -> Result<Restoration, DeploymentError> {
        let (operator, repository) = (&self.operator, self.repository().await?);
        let revising = stream::iter(plan.entries()).map(async |(index, entry)| {
            let is_settled = matches!(writes.get(&index), Some(Write::Completed(_) | Write::Unreached(_))) || entry.is_gone(state);
            let (DataChange::Bucket { restore }, Some(archive), [saved @ .., last], false) = (&entry.change, &entry.archive, entry.former_archives.as_slice(), is_settled) else {
                return Ok(entry.clone());
            };
            let is_saved = repository.find(&entry.data.subject(state), &last.id.into()).await?.is_some();
            let docker = Context::docker(operator, entry.holder(state), state).await?;
            let opened = entry.data.open(&docker, operator.home(), state, None).await?;
            let (change, _) = opened.compare(&self.read(&entry.data, &repository.refresh(archive).await?).await?).await?;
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

impl Restoration {
    fn repeats(&self, scope: &RestoreScope, point: &RestorePoint) -> bool {
        let is_whole = |scope: &RestoreScope| matches!(scope, RestoreScope::Databases | RestoreScope::MachineRecovery);
        is_whole(&self.scope) && is_whole(scope)
            || self.scope == *scope && self.entries.iter().all(|entry| point.reads(entry) || entry.reservation.is_some() && matches!(point, RestorePoint::Archive(Selection::Latest)))
    }

    pub(super) fn outcomes(&self, writes: &BTreeMap<usize, Write>) -> Vec<DataOutcome> {
        let outcomes = self.entries().map(|(index, entry)| {
            let (write, RestoredData { data, on, owners, .. }) = (writes.get(&index), entry);
            let outcome = DataOutcome { data: data.clone(), on: on.clone(), owners: owners.clone(), outcome: entry.outcome(write), .. };
            match write.and_then(Write::proof) {
                None => outcome,
                Some(Proof::Copy(copy)) => DataOutcome { verified: Some(copy.verified.clone()), reached: copy.recovered, ..outcome },
                Some(Proof::Server(server)) => DataOutcome { reached: Some(server.end), logins: Some(server.logins.clone()), ..outcome },
            }
        });
        outcomes.collect()
    }
}

impl fmt::Display for Restoration {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Restore {} in {}. Databases and volumes on a disk load while programs go on. During the exchange, writers and the outbox relay stop", self.id, self.environment)?;
        self.entries.iter().try_for_each(|entry| entry.fmt(out))?;
        self.unsent.iter().try_for_each(|queue| writeln!(out, "  Jobs of {queue} that the archive never sent go on without the rows they were sent with"))?;
        let has_former = self.entries.iter().any(|entry| entry.change.former_location().is_some());
        if has_former { writeln!(out, "Former contents beside them stay until `backup forget`, and at least until {}", self.keep_until) } else { Ok(()) }
    }
}

impl RestoredData {
    pub(super) fn holder<'held>(&'held self, state: &'held Snapshot) -> Option<&'held Name> { self.data.machine(state).ok().or_else(|| self.machine().map(Id::name)) }

    pub(super) fn is_gone(&self, state: &Snapshot) -> bool {
        let awaited = state.awaited_archive(&self.data).map(|awaited| awaited.reservation);
        self.holder(state).is_some_and(|machine| !state.target(machine).retains_work()) || awaited.is_some_and(|reservation| self.reservation != Some(reservation))
    }

    pub(super) fn is_replaced(&self, state: &Snapshot, since: Timestamp) -> bool {
        let system = self.change.restoration().map(|restoration| restoration.system).or_else(|| Some(self.change.recovery()?.backup().position.system));
        match system {
            Some(_) => self.data.instance().and_then(|instance| state.services.instances.get(instance)?.system()) != system,
            None => self.machine().and_then(|machine| state.current(&Address::from(machine))).is_some_and(|ordered| ordered.at > since),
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

impl fmt::Display for RestoredData {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { data, on, archive, owners, borrowers, reservation, change, space, former_archives } = self;
        write!(out, "{data} on {on} from ")?;
        archive.iter().try_for_each(|archive| writeln!(out, "{} at {}", archive.id, archive.captured))?;
        change.recovery().iter().try_for_each(|recovery| writeln!(out, "the continuous archive of its server at {}", recovery.target()))?;
        owners.iter().filter(|owner| data.owner() != Some(*owner)).try_for_each(|owner| writeln!(out, "  {owner}"))?;
        borrowers.iter().try_for_each(|backend| writeln!(out, "  {backend} writes to it too, and nothing here stops its programs. Stop them there first"))?;
        match change {
            DataChange::Postgres(RestoreReview { source, major, bytes, required_bytes, objects, .. }) => {
                writeln!(out, "  Cluster {}, {bytes} bytes. Requires PostgreSQL {major} or later and {required_bytes} free bytes including WAL", source.system)?;
                source.excluded.iter().try_for_each(|extension| writeln!(out, "  Comes without {extension}"))?;
                objects.iter().try_for_each(|object| writeln!(out, "  {object}"))?;
            }
            DataChange::Recovery { .. } if reservation.is_some() => writeln!(out, "  What was written to it after that instant is lost with its machine")?,
            DataChange::Recovery { .. } => writeln!(out, "  What was written to it after that instant stays in the former database alone")?,
            DataChange::Server { successor } => {
                writeln!(out, "  The whole server returns with all its databases, and what was written since stays in {} alone", successor.former_directory())?;
                writeln!(out, "  It serves until its successor is ready. A full base backup of the new timeline follows while programs run")?;
            }
            DataChange::KeyValue { rehearsal: Rehearsal { current_keys, archived_keys, capacity, .. }, .. } =>
                writeln!(out, "  {current_keys} live keys, {archived_keys} keys in the restored archive, with which the server {capacity}")?,
            DataChange::Bucket { restore } => write!(out, "{restore}")?,
            DataChange::Volume { volume, .. } => writeln!(out, "  Replace the contents of volume {volume}")?,
            DataChange::Disk { volume: name, .. } | DataChange::Claim { claim: name, .. } =>
                writeln!(out, "  Load the archive beside the present files of {name}, and replace them at once when its programs have stopped")?,
        }
        change.recovery().iter().try_for_each(|recovery| {
            let (BaseBackup { label, kind, completed, .. }, replayed) = (recovery.backup(), ByteSize(recovery.replayed_bytes()));
            writeln!(out, "  Reads {kind} base backup {label} of {completed} and replays at most {replayed} of log on timeline {}, beside the server", recovery.timeline())
        })?;
        space.iter().try_for_each(|RequiredSpace { bytes, available }| match available {
            Some(available) => writeln!(out, "  Needs {}, and {} are free there beside the present contents", ByteSize(*bytes), ByteSize(*available)),
            None => writeln!(out, "  Needs {}. How much is free there could not be read", ByteSize(*bytes)),
        })?;
        former_archives.iter().try_for_each(|FormerArchive { id, keep_until }| writeln!(out, "  Archive the contents found then as {id} until {keep_until}"))
    }
}

impl Open<'_, Restoration> {
    pub(in crate::continuity) fn reserves(&self, selector: &Selector, archive: &ArchiveId) -> bool {
        self.work.entries.iter().filter(|entry| selector.selects(&entry.data)).any(|entry| {
            let is_former = entry.former_archives.iter().any(|former| former.id == archive.uuid);
            is_former || entry.archive.as_ref().is_some_and(|restored| archive.selects(&restored.id))
        })
    }
}

fn covers(reviewed: &BucketRestore, current: &DataChange) -> Result<bool, DeploymentError> {
    let DataChange::Bucket { restore } = current else { return Ok(false) };
    match reviewed.covers(restore) {
        Err(BucketError::Changed(_)) => Ok(false),
        covered => Ok(covered.map(|()| true)?),
    }
}
