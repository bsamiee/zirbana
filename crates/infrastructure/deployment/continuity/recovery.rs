use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use itertools::process_results;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::{Document, Rename, Renames};
use zirbana::provider::Store;
use zirbana::reference::{Address, Kind, Segment};
use zirbana::volume::Volume;
use zirbana_backup::Archive;
use zirbana_object_storage::{BucketError, BucketRestore};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::placement::Intent;
use zirbana_placement::services::ServicePlacement;
use zirbana_postgres::backup::VerifiedRestore;

use self::exchange::{Progress, Stage};
use self::former::Retained;
use super::data::{Data, Declared, Opened, bucket_error, declared};
use super::loading::{Change, Loaded, Slot};
use super::replacement::{Runtime, runtime};
use super::{ArchiveId, Archives, Selector, archive_id, lock_end, lost_machine, refused};
use crate::DeploymentError;
use crate::definition::disclosure::Withheld;
use crate::definition::target::placement;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::releases::Applied;
use crate::state::{Claim, Snapshot};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod exchange;
pub mod former;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PLANS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Restoration {
    pub id: Uuid,
    pub backend: Name,
    pub environment: Name,
    #[schemars(with = "Store")]
    store: Withheld<Store>,
    pub scope: RestoreScope,
    #[schemars(with = "String")]
    pub keep_until: Timestamp,
    pub entries: Vec<Entry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum RestoreScope {
    Selected,
    Databases,
    MachineRecovery,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Entry {
    pub data: Data,
    pub machine: Name,
    pub owners: BTreeSet<Address>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recovery: Option<Uuid>,
    pub archive: Archive,
    pub change: Change,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub former_archives: Vec<FormerArchive>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FormerArchive {
    pub id: Uuid,
    #[schemars(with = "String")]
    pub keep_until: Timestamp,
}

impl Rename for Restoration {
    fn renamed(self, renames: &Renames) -> Self {
        let entries = self.entries.into_iter().map(|entry| Entry {
            data: entry.data.renamed(renames),
            machine: renames.name::<{ Kind::Machine }>(entry.machine),
            owners: entry.owners.renamed(renames),
            change: entry.change.renamed(renames),
            ..entry
        });
        Self { entries: entries.collect(), ..self }
    }
}

impl Restoration {
    const fn slot(&self, index: usize) -> Slot { Slot { load: self.id, index } }

    fn entries(&self) -> impl Iterator<Item = (usize, &Entry)> { self.entries.iter().enumerate() }

    fn machines(&self) -> BTreeSet<Name> { self.entries.iter().map(|entry| entry.machine.clone()).collect() }

    fn owners(&self) -> BTreeSet<Address> { self.entries.iter().flat_map(|entry| &entry.owners).cloned().collect() }

    fn archives(&self) -> impl Iterator<Item = &Archive> { self.entries.iter().map(|entry| &entry.archive) }

    fn address(&self) -> Result<Address, DeploymentError> { address(self.id) }

    fn unfinished(&self) -> DeploymentError { refused(&self.environment, format_args!("restore {} is unfinished. Repeat its backup restore command or apply its saved plan", self.id)) }

    fn matches(&self, selection: Option<&(Selector, ArchiveId)>) -> bool {
        match (selection, self.scope, self.entries.as_slice()) {
            (Some((selector, archive)), RestoreScope::Selected, [entry]) => selector.selects(&entry.data) && archive.matches(entry.archive.id, entry.archive.version.as_deref()),
            (None, RestoreScope::MachineRecovery | RestoreScope::Databases, _) => true,
            (Some(_), RestoreScope::Selected | RestoreScope::MachineRecovery | RestoreScope::Databases, _) | (None, RestoreScope::Selected, _) => false,
        }
    }
}

// --- [SELECTION]

struct Selection {
    owners: BTreeSet<Address>,
    machine: Name,
    recovery: Option<Uuid>,
}

// --- [REPORTS]

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "RestoredData")]
pub struct Restored {
    #[serde(flatten)]
    pub restoration: Restoration,
    pub retained: Vec<Retained>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub verified: BTreeMap<String, VerifiedRestore>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applied: Option<Applied>,
}

impl Restored {
    fn new(restoration: Restoration, verified: BTreeMap<String, VerifiedRestore>, applied: Option<Applied>) -> Self {
        let retained = restoration.retained();
        Self { restoration, retained, verified, applied }
    }

    fn is_complete(&self) -> bool { self.applied.as_ref().is_none_or(|applied| applied.outcome.failures.is_empty() && applied.outcome.withheld.is_empty()) }

    pub(crate) fn failures(self) -> impl Iterator<Item = DeploymentError> {
        self.applied.into_iter().flat_map(|applied| {
            let waiting = (!applied.outcome.withheld.is_empty()).then_some(DeploymentError::Unresolved("restored app activation"));
            applied.outcome.failures.into_iter().chain(waiting)
        })
    }
}

// --- [MACHINES]

struct Machines<'held> {
    operator: &'held Operator<'held>,
    state: &'held Snapshot,
    claim: &'held Claim,
    runtime: BTreeMap<Name, Runtime<'held>>,
    bound: NonZero<usize>,
}

impl<'held> Machines<'held> {
    async fn connect(operator: &'held Operator<'held>, state: &'held Snapshot, claim: &'held Claim, required: &BTreeSet<Name>, bound: NonZero<usize>) -> Result<Self, DeploymentError> {
        Ok(Self { operator, state, claim, runtime: runtime(operator, state, claim, bound, required).await?, bound })
    }

    async fn open<'opened>(&'opened self, entry: &'opened Entry) -> Result<Opened<'opened>, DeploymentError> {
        let docker = &self.runtime.get(&entry.machine).ok_or_else(|| refused(&entry.data, "its machine is unavailable"))?.docker;
        entry.data.open(docker, &self.operator.project, self.state, self.bound).await
    }

    async fn each<'entry>(
        &self,
        entries: impl Iterator<Item = (usize, &'entry Entry)>,
        work: impl AsyncFn(usize, &'entry Entry, Opened<'_>) -> Result<(), DeploymentError>,
    ) -> Result<(), DeploymentError> {
        let working = stream::iter(entries).then(async |(index, entry)| {
            self.claim.admit().await?;
            work(index, entry, self.open(entry).await?).await
        });
        DeploymentError::all(working.collect::<Vec<_>>().await.into_iter().filter_map(Result::err))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SELECTION]

fn select(placement: &Intent, state: &Snapshot, pins: &lost_machine::Pins, scope: RestoreScope, selector: Option<&Selector>) -> Result<BTreeMap<Data, Selection>, DeploymentError> {
    let resources = &placement.resources;
    let is_wanted = |data: &Data| match scope {
        RestoreScope::Selected => selector.is_none_or(|selector| selector.selects(data)),
        RestoreScope::Databases => data.database().is_some(),
        RestoreScope::MachineRecovery => pins.of(data).is_some(),
    };
    let volumes = resources.volumes.iter().map(|volume| (Address::from(&volume.id), volume)).collect::<BTreeMap<_, _>>();
    let writable = declared(&resources.instances, volumes.keys().cloned()).filter(|source| !source.is_read() && is_wanted(&source.data));
    let checked = writable.map(|source| {
        source.require_applied(state, volumes.get(&source.owner).copied())?;
        Ok::<_, DeploymentError>((source.data, [source.owner]))
    });
    let groups = process_results(checked, |sources| zirbana::errors::grouped::<_, _, BTreeSet<_>>(sources))?;
    pins.iter().filter(|(data, _)| is_wanted(data)).try_for_each(|(data, pin)| {
        let owners = groups.get(data);
        owners.is_some_and(|owners| pin.owners.is_empty() || *owners == pin.owners).ok_or_else(|| refused(data, "its lost ownership changed"))
    })?;
    let selected = groups.into_iter().map(|(data, writers)| {
        let shared = data.instance().map(|instance| state.services.stored(instance)?.ownership()).transpose()?;
        let owners = match shared {
            Some(ownership) if matches!(ownership.engine, ServiceEngine::Valkey | ServiceEngine::Redis) => ownership.shares.values().cloned().collect(),
            _ => writers,
        };
        let (machine, recovery) = (data.machine(state)?.clone(), pins.of(&data).map(|(request, _)| *request));
        Ok::<_, DeploymentError>((data, Selection { owners, machine, recovery }))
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
                instance.placed.engine() == Some(ownership.engine)
                    && instance.category == ownership.category
                    && instance.address() == state.services.address(instance.name())
                    && state.service_volume(instance.name()).is_some_and(|(point, _)| point.replica.owner == stored)
                    && ownership.shares.get(share.object()) == Some(&self.owner)
            }
            (None, Some(volume)) => state.volumes.named(&self.owner)?.is_some_and(|(_, retained)| volume.disk.as_ref() == retained.disk()),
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
    selection: Option<(Selector, ArchiveId)>,
    keep_until: Option<Timestamp>,
) -> Result<Restoration, DeploymentError> {
    let archives = Archives::open(run, document, environment, host).await?;
    let deadline = keep_until.or_else(|| archives.policy.schedule.map(|policy| lock_end(policy.keep))).filter(|until| *until > Timestamp::now());
    let planning = run.bounded(async || {
        let state = archives.operator.state().await?;
        lost_machine::ready(&state, archives.named)?;
        match pending(&state)? {
            Some((plan, _)) if !plan.matches(selection.as_ref()) => Err(plan.unfinished()),
            Some((plan, progress)) if progress.stage == Stage::Exchanging => archives.revised(run, &state, plan, &progress, deadline).await,
            Some((plan, _)) => Ok(plan),
            None => {
                let keep_until = deadline.ok_or_else(|| refused(environment, "state a future time with --keep-until, or declare a backup schedule with keep"))?;
                archives.restoration(run, &state, selection.as_ref(), keep_until).await
            }
        }
    });
    planning.await
}

impl Archives<'_> {
    async fn restoration(&self, run: &Run, state: &Snapshot, selection: Option<&(Selector, ArchiveId)>, keep_until: Timestamp) -> Result<Restoration, DeploymentError> {
        let Self { operator, named, store, policy, .. } = self;
        let placement = placement(operator.document, named, &state.native())?;
        let pins = lost_machine::pins(state)?;
        let (selector, archive) = selection.map_or((None, &ArchiveId::Latest), |(selector, archive)| (Some(selector), archive));
        let scope = match selector {
            Some(_) => RestoreScope::Selected,
            None if pins.is_empty() => RestoreScope::Databases,
            None => RestoreScope::MachineRecovery,
        };
        let selected = select(&placement, state, &pins, scope, selector)?;
        let environment = named.id.name();
        let missing =
            || refused(selector.map_or_else(|| environment.to_string(), Selector::to_string), "choose a deployed database, key-value store, volume or self-hosted bucket. Adopt an existing one first");
        (!selected.is_empty()).ok_or_else(missing)?;
        let repository = self.repository().await?;
        let reading = stream::iter(selected).map(async |(data, Selection { owners, machine, recovery })| {
            let docker = operator.docker(Some(&machine), state).await?;
            let opened = data.open(&docker, &operator.project, state, run.parallel).await?;
            let pinned = pins.of(&data).map(|(_, pin)| &pin.archive).filter(|pinned| archive.matches(pinned.id, pinned.version.as_deref()));
            let archive = match pinned {
                Some(pinned) => repository.refresh(pinned).await?,
                None => archive.find(repository, data.subject(state), || DeploymentError::NoArchive(Box::new(data.clone()))).await?,
            };
            let (contents, file) = self.read(&data, &archive).await?;
            let change = opened.compare(&contents, &file).await?;
            let former_archives = match &change {
                Change::Postgres { .. } | Change::KeyValue { .. } => Vec::new(),
                Change::Bucket { .. } | Change::Volume { .. } => {
                    super::check_lock(repository, policy).await?;
                    vec![FormerArchive { id: Uuid::now_v7(), keep_until }]
                }
            };
            Ok::<_, DeploymentError>(Entry { data, machine, owners, recovery, archive, change, former_archives })
        });
        let entries = reading.buffered(run.parallel.get()).try_collect().await?;
        Ok(Restoration { id: Uuid::now_v7(), backend: operator.document.backend.clone(), environment: environment.clone(), store: (*store).clone().into(), scope, keep_until, entries })
    }

    async fn revised(&self, run: &Run, state: &Snapshot, plan: Restoration, progress: &Progress, deadline: Option<Timestamp>) -> Result<Restoration, DeploymentError> {
        let (operator, repository) = (&self.operator, self.repository().await?);
        let revising = stream::iter(plan.entries.into_iter().enumerate()).map(async |(index, entry)| {
            let (Change::Bucket { restore }, [saved @ .., last]) = (&entry.change, entry.former_archives.as_slice()) else { return Ok(entry) };
            let is_saved = match progress.loaded.get(&index) {
                Some(Loaded::Exchanged(_)) => return Ok(entry),
                Some(Loaded::Preserved(_)) => true,
                Some(Loaded::Started { .. } | Loaded::Database(_) | Loaded::Keys) | None => repository.find(&entry.archive.subject, last.id, None).await?.is_some(),
            };
            let docker = operator.docker(Some(&entry.machine), state).await?;
            let opened = entry.data.open(&docker, &operator.project, state, run.parallel).await?;
            let (contents, file) = self.read(&entry.data, &repository.refresh(&entry.archive).await?).await?;
            let remaining = opened.compare(&contents, &file).await?;
            if is_saved && remains(restore, &remaining)? {
                return Ok(entry);
            }
            let keep_until = deadline.map_or(last.keep_until, |deadline| deadline.max(last.keep_until));
            let (history, id) = if is_saved { (entry.former_archives.as_slice(), Uuid::now_v7()) } else { (saved, last.id) };
            let former_archives = history.iter().copied().chain([FormerArchive { id, keep_until }]).collect();
            Ok::<_, DeploymentError>(Entry { change: remaining, former_archives, ..entry })
        });
        let entries = revising.buffered(run.parallel.get()).try_collect().await?;
        Ok(Restoration { entries, ..plan })
    }
}

fn remains(reviewed: &BucketRestore, current: &Change) -> Result<bool, DeploymentError> {
    let Change::Bucket { restore } = current else { return Ok(false) };
    match reviewed.covers(restore) {
        Ok(()) => Ok(true),
        Err(BucketError::Changed(_)) => Ok(false),
        Err(error) => Err(bucket_error(error)),
    }
}

impl Restoration {
    fn revises(&self, prior: &Self) -> bool {
        *self == Self { entries: self.entries.clone(), ..prior.clone() }
            && self.entries.len() == prior.entries.len()
            && self.entries.iter().zip(&prior.entries).all(|(next, former)| next == former || next.revises(former))
    }
}

impl Entry {
    fn revises(&self, prior: &Self) -> bool {
        let has_history = match (self.former_archives.as_slice(), prior.former_archives.as_slice()) {
            ([saved @ .., next], prior) if saved == prior => saved.iter().all(|former| former.id != next.id),
            ([saved @ .., next], [prior @ .., last]) => saved == prior && next.id == last.id && next.keep_until >= last.keep_until,
            ([], _) | (_, []) => false,
        };
        has_history
            && matches!((&self.change, &prior.change), (Change::Bucket { .. }, Change::Bucket { .. }))
            && *self == Self { change: self.change.clone(), former_archives: self.former_archives.clone(), ..prior.clone() }
    }
}

// --- [RECORDS]

fn address(id: Uuid) -> Result<Address, DeploymentError> { Ok(Address::from(Segment::Backup).child(Segment::Snapshot(Name::try_new(format!("restore-{id}"))?))) }

fn pending(state: &Snapshot) -> Result<Option<(Restoration, Progress)>, DeploymentError> {
    let open = state.records.iter().find_map(|(address, record)| match address.segments() {
        [Segment::Backup, Segment::Snapshot(_)] => record.open(),
        _ => None,
    });
    open.map(|open| {
        let receipt = open.receipt.as_ref().ok_or(DeploymentError::Unresolved("restore progress"))?;
        Ok((serde_path_to_error::deserialize(&open.work)?, serde_path_to_error::deserialize(receipt)?))
    })
    .transpose()
}

pub(crate) fn ensure_idle(state: &Snapshot) -> Result<(), DeploymentError> { pending(state)?.map_or(Ok(()), |(plan, _)| Err(plan.unfinished())) }

pub(crate) fn affected(state: &Snapshot) -> Result<BTreeSet<Address>, DeploymentError> {
    Ok(pending(state)?.map_or_default(|(plan, progress)| plan.owners().into_iter().chain(progress.owners).collect()))
}

pub(super) fn reservation(state: &Snapshot) -> Result<Option<Uuid>, DeploymentError> { Ok(pending(state)?.map(|(_, progress)| progress.reservation)) }

pub(super) fn is_reserved(state: &Snapshot, selector: &Selector, archive: &ArchiveId) -> Result<bool, DeploymentError> {
    Ok(pending(state)?.is_some_and(|(plan, _)| {
        plan.entries.iter().filter(|entry| selector.selects(&entry.data)).any(|entry| {
            let is_former = matches!(archive, ArchiveId::Exact { id, .. } if entry.former_archives.iter().any(|former| former.id == *id));
            is_former || archive.matches(entry.archive.id, entry.archive.version.as_deref())
        })
    }))
}

// --- [TEXT]

impl fmt::Display for Restoration {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Restore {} in {}. During the exchange, writers and the outbox relay stop", self.id, self.environment)?;
        self.entries.iter().try_for_each(|entry| entry.fmt(out))?;
        self.retained().first().map_or(Ok(()), |_| writeln!(out, "Former database contents stay until at least {}", self.keep_until))
    }
}

impl fmt::Display for Entry {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { data, machine, owners, archive, change, former_archives, .. } = self;
        writeln!(out, "{data} on {machine} from {} at {}", archive_id(archive.id, archive.version.as_deref()), archive.captured)?;
        owners.iter().filter(|owner| data.owner() != Some(*owner)).try_for_each(|owner| writeln!(out, "  {owner}"))?;
        match change {
            Change::Postgres { source_system, reader, bytes, required_bytes, objects, .. } => {
                writeln!(out, "  Cluster {source_system}, {bytes} bytes. Requires {reader} and {required_bytes} free bytes including WAL")?;
                objects.iter().try_for_each(|object| writeln!(out, "  {} changes from {} to {}", object.object, object.current, object.archive))?;
            }
            Change::KeyValue { current_keys, archived_keys, .. } => writeln!(out, "  {current_keys} live keys, {archived_keys} keys in the restored archive")?,
            Change::Bucket { restore } => write!(out, "{restore}")?,
            Change::Volume { volume } => writeln!(out, "  Replace the contents of volume {}", volume.volume)?,
        }
        former_archives.iter().try_for_each(|FormerArchive { id, keep_until }| writeln!(out, "  Archive the contents found then as {id} until {keep_until}"))
    }
}

impl fmt::Display for Restored {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { restoration, retained, verified, applied } = self;
        writeln!(out, "Restored {} in {}", restoration.id, restoration.environment)?;
        verified.iter().try_for_each(|(database, verified)| verified.changed.iter().try_for_each(|difference| writeln!(out, "  {database} {difference}")))?;
        retained.iter().try_for_each(|former| writeln!(out, "  {} keeps its former data at {} until at least {}", former.data, former.location, restoration.keep_until))?;
        let archived = restoration.entries.iter().flat_map(|entry| entry.former_archives.iter().map(move |former| (&entry.data, former)));
        archived.into_iter().try_for_each(|(data, FormerArchive { id, keep_until })| writeln!(out, "  {data} has its former contents in archive {id}, kept until {keep_until}"))?;
        applied.iter().try_for_each(|applied| write!(out, "{applied}"))
    }
}
