use std::collections::{BTreeMap, BTreeSet};

use futures::future::join3;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{EitherOrBoth, Itertools};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::{Document, Rename, Renames};
use zirbana::reference::{Address, Kind, Segment};
use zirbana_backup::{Capture, Expiry, Extent};
use zirbana_jobs::postgres::schema::Schema;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::placement::Intent;
use zirbana_placement::services::ShareKind;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;

use super::{Entry, Machines, Restoration, RestoreScope, Restored, Selection, pending, select};
use crate::DeploymentError;
use crate::continuity::data::{Contents, Data, Database, Opened};
use crate::continuity::loading::{Access, Change, Loaded};
use crate::continuity::replacement::{self, Paused, Writers, pause_writers, resume};
use crate::continuity::{Archives, Selector, check_lock, databases, lock_end, lost_machine, refused, release, reserve};
use crate::definition::disclosure::Withheld;
use crate::definition::target::placement;
use crate::host::progress::{Phase, Progress as Event};
use crate::host::{Host, Run};
use crate::releases::Applied;
use crate::services::ServiceTarget;
use crate::services::postgres::queues::session;
use crate::state::{Claim, Review, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Stage {
    Loading,
    Pausing,
    Sealing,
    Preserving,
    Exchanging,
    Resuming,
    Undoing { reopens: bool },
}

impl Stage {
    const fn next(self) -> Option<Self> {
        match self {
            Self::Loading => Some(Self::Pausing),
            Self::Pausing => Some(Self::Sealing),
            Self::Sealing => Some(Self::Preserving),
            Self::Preserving => Some(Self::Exchanging),
            Self::Exchanging => Some(Self::Resuming),
            Self::Resuming | Self::Undoing { .. } => None,
        }
    }

    fn undoing(self, error: &DeploymentError) -> Option<Self> {
        let is_interrupted = matches!(error, DeploymentError::Ended { .. }) || error.is_superseded();
        let undoing = match self {
            Self::Loading | Self::Pausing => Some(Self::Undoing { reopens: false }),
            Self::Sealing | Self::Preserving => Some(Self::Undoing { reopens: true }),
            Self::Undoing { .. } => Some(self),
            Self::Exchanging | Self::Resuming => None,
        };
        undoing.filter(|_| !is_interrupted)
    }

    fn is_sealed(self) -> bool { (Self::Sealing..=Self::Exchanging).contains(&self) }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Progress {
    pub(super) reservation: Uuid,
    pub(super) stage: Stage = Stage::Loading,
    pub(super) loaded: BTreeMap<usize, Loaded> = BTreeMap::new(),
    paused: BTreeMap<Name, Paused> = BTreeMap::new(),
    pub(super) owners: BTreeSet<Address> = BTreeSet::new(),
}

impl Progress {
    pub(crate) fn renamed(self, renames: &Renames) -> Result<Self, zirbana_state::StateFailure> {
        let paused = crate::state::renames::remap(self.paused, |machine, paused| Ok((renames.name::<{ Kind::Machine }>(machine), paused.renamed(renames))))?;
        Ok(Self { paused, owners: self.owners.renamed(renames), ..self })
    }

    fn excluded(&self, state: &Snapshot, placement: &Intent) -> Result<BTreeSet<Address>, DeploymentError> {
        Ok(replacement::writers(state, &placement.dependencies)?.into_keys().chain(self.owners.iter().cloned()).collect())
    }

    async fn record(&mut self, claim: &Claim, address: &Address, stage: Stage) -> Result<(), DeploymentError> {
        self.stage = stage;
        let receipt = serde_json::to_value(&*self)?;
        let recording = claim.record(address, |record| {
            record.latest.as_mut().filter(|request| request.outcome.is_none()).ok_or(DeploymentError::Unresolved("restore"))?.receipt = Some(receipt);
            Ok(())
        });
        recording.await?
    }
}

struct Context<'held> {
    archives: &'held Archives<'held>,
    placement: &'held Intent,
    writers: &'held Writers,
    machines: Machines<'held>,
}

impl Context<'_> {
    async fn read(&self, entry: &Entry) -> Result<(Contents, NamedTempFile), DeploymentError> {
        let archive = self.archives.repository().await?.refresh(&entry.archive).await?;
        self.archives.read(&entry.data, &archive).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [EXECUTION]

impl Restoration {
    pub(crate) async fn apply(self, run: &Run, document: &Document, host: &Host) -> Result<Restored, DeploymentError> {
        let archives = Archives::open(run, document, &self.environment, host).await?;
        let store = Withheld::from(archives.store.clone());
        (self.backend == document.backend).ok_or_else(|| refused(&self.environment, format_args!("the plan is for backend {}, and this definition declares {}", self.backend, document.backend)))?;
        (self.store == store).ok_or_else(|| refused(&self.environment, format_args!("the plan reads its archives from {}, and the definition names {store}", self.store)))?;
        let command = format!("backup restore {} {}", self.environment, self.id);
        archives.operator.overlapping(run, zirbana_state::Scope::everything(), command, async |review| Box::pin(self.restore(run, &archives, review)).await).await
    }

    async fn restore(self, run: &Run, archives: &Archives<'_>, review: Review<'_>) -> Result<Restored, DeploymentError> {
        let (operator, snapshot, address, claim) = (&archives.operator, review.state(), self.address()?, review.claim);
        let state = &*snapshot;
        lost_machine::ready(state, archives.named)?;
        match state.record(&address) {
            Some(record) if record.removed().is_some() => return Err(refused(self.id, "its former data was already retired")),
            Some(record) if let Some(done) = &record.current => {
                (done.work == serde_json::to_value(&self)?).ok_or_else(|| refused(self.id, "a different restore already completed under this ID"))?;
                return Ok(Restored::new(self, state.output(&address, "verified")?.unwrap_or_default(), None));
            }
            _ => (),
        }
        crate::rotation::ensure_idle(state, &self.environment)?;
        let placement = placement(operator.document, archives.named, &state.native())?;
        let writers = Writers::for_data(state, &placement.dependencies, &self.owners(), self.machines());
        let (mut progress, prior) = self.progress(state, &writers)?;
        let machines = run.bounded(async || Machines::connect(operator, state, claim, &writers.machines, run.parallel).await).await?;
        let context = Context { archives, placement: &placement, writers: &writers, machines };
        let reviewed = run.bounded(async || self.review(&context, &progress, prior.as_ref()).await).await;
        let outcome = match reviewed {
            Ok(()) => {
                review.accept().await?;
                self.begin(run, &context, &progress, prior.is_some()).await?;
                run.progressed(Event::Change { address: address.clone(), phase: Phase::Started { request: self.id, resumed: prior.is_some() } });
                self.advance(run, &context, &mut progress).await
            }
            Err(error) if prior.is_none() || progress.stage.undoing(&error).is_none() => return Err(error),
            refused => {
                review.accept().await?;
                refused
            }
        };
        if let Err(error) = outcome {
            let undone = match progress.stage.undoing(&error) {
                Some(stage) => self.undo(&context, &mut progress, stage, &error).await,
                None => Ok(()),
            };
            return DeploymentError::cleaned(Err(error), undone);
        }
        let applied = Box::pin(self.finish(run, &context, &progress)).await?;
        let verified = progress.loaded.iter().filter_map(|(index, loaded)| Some((self.entries.get(*index)?.data.to_string(), loaded.database()?.verified.clone())));
        let verified = verified.collect();
        let restored = Restored::new(self, verified, applied);
        if restored.is_complete() {
            let outputs = Outputs::default().with("retained", &restored.retained)?.with("verified", &restored.verified)?;
            claim.record(&address, |record| record.complete(outputs)).await?;
            run.progressed(Event::Change { address, phase: Phase::Completed });
        }
        Ok(restored)
    }

    fn progress(&self, state: &Snapshot, writers: &Writers) -> Result<(Progress, Option<Self>), DeploymentError> {
        let is_rejected = state.record(&self.address()?).is_some_and(|record| record.latest.is_some() && record.open().is_none());
        let (mut progress, prior) = match pending(state)? {
            Some((prior, progress)) if *self == prior => (progress, Some(prior)),
            Some((prior, mut progress)) if progress.stage == Stage::Exchanging && self.revises(&prior) => {
                progress.loaded.retain(|index, _| self.entries.get(*index) == prior.entries.get(*index));
                (progress, Some(prior))
            }
            Some((prior, _)) => return Err(prior.unfinished()),
            None if is_rejected && self.entries.iter().any(|entry| !entry.former_archives.is_empty()) =>
                return Err(refused(self.id, "writers resumed after the restore was rejected. Plan the restore again")),
            None => (Progress { reservation: Uuid::new_v4(), .. }, None),
        };
        if self.entries.iter().any(|entry| entry.recovery.is_some()) {
            let daemons = writers.machines.iter().map(|machine| Address::from(Segment::Machine(machine.clone())).child(Segment::Daemons));
            progress.owners.extend(writers.owners.iter().cloned().chain(daemons));
        }
        Ok((progress, prior))
    }

    async fn begin(&self, run: &Run, context: &Context<'_>, progress: &Progress, is_resumed: bool) -> Result<(), DeploymentError> {
        let claim = context.machines.claim;
        let (address, work, receipt) = (self.address()?, serde_json::to_value(self)?, serde_json::to_value(progress)?);
        if !is_resumed {
            let repository = context.archives.repository().await?;
            let reserving = run.bounded(async || reserve(self.archives(), claim, repository, progress.reservation, run.parallel).await).await;
            if let Err(error) = reserving {
                return DeploymentError::cleaned(Err(error), release(self.archives(), claim, repository, progress.reservation, run.parallel).await);
            }
        }
        let recording = claim.record(&address, |record| {
            if let Some(open) = record.latest.as_mut().filter(|request| is_resumed && request.outcome.is_none()) {
                open.work.clone_from(&work);
            }
            record.intend(&address, Action::Run, work, receipt, None).map(drop)
        });
        Ok(recording.await??)
    }

    async fn advance(&self, run: &Run, context: &Context<'_>, progress: &mut Progress) -> Result<(), DeploymentError> {
        let address = self.address()?;
        if progress.stage.is_sealed() {
            run.bounded(async || self.pause(run, context, progress).await).await?;
        }
        while let Some(next) = progress.stage.next() {
            run.bounded(async || self.perform(run, context, progress).await).await?;
            progress.record(context.machines.claim, &address, next).await?;
        }
        Ok(())
    }

    async fn perform(&self, run: &Run, context: &Context<'_>, progress: &mut Progress) -> Result<(), DeploymentError> {
        match progress.stage {
            Stage::Loading => self.load(context, progress).await,
            Stage::Pausing => self.pause(run, context, progress).await,
            Stage::Sealing => {
                self.set_connections(context, progress, Access::Closing).await?;
                self.require_receipts(context, progress).await
            }
            Stage::Preserving => {
                for (index, entry) in self.entries() {
                    self.preserve(context, index, entry, progress).await?;
                }
                Ok(())
            }
            Stage::Exchanging => {
                self.set_connections(context, progress, Access::Exchanging).await?;
                for (index, entry) in self.entries() {
                    let address = entry.owners.first().cloned().or_else(|| entry.data.server(context.machines.state)).unwrap_or_else(|| Segment::Backup.into());
                    let is_exchanged = matches!(progress.loaded.get(&index), Some(Loaded::Exchanged(_)));
                    run.progressed(Event::Change { address: address.clone(), phase: Phase::Started { request: self.id, resumed: is_exchanged } });
                    if !is_exchanged {
                        self.exchange(context, index, entry, progress).await?;
                    }
                    run.progressed(Event::Change { address, phase: Phase::Completed });
                }
                Ok(())
            }
            Stage::Resuming | Stage::Undoing { .. } => Ok(()),
        }
    }

    async fn undo(&self, context: &Context<'_>, progress: &mut Progress, stage: Stage, error: &DeploymentError) -> Result<(), DeploymentError> {
        let Context { archives, placement, machines, .. } = context;
        let (address, claim) = (self.address()?, machines.claim);
        progress.record(claim, &address, stage).await?;
        let progress = &*progress;
        let restarting = async {
            if stage == (Stage::Undoing { reopens: true }) {
                self.set_connections(context, progress, Access::Returned).await?;
            }
            resume(&machines.runtime, &progress.paused, &progress.excluded(machines.state, placement)?, claim).await
        };
        let discarding = machines.each(self.entries(), async |index, entry, opened| match progress.loaded.get(&index) {
            Some(loaded) => opened.discard(self.slot(index), &entry.change, loaded).await,
            None => Ok(()),
        });
        let releasing = async { release(self.archives(), claim, archives.repository().await?, progress.reservation, machines.bound).await };
        let outcomes: [_; 3] = join3(restarting, discarding, releasing).await.into();
        DeploymentError::all(outcomes.into_iter().filter_map(Result::err))?;
        claim.record(&address, |record| record.reject(error.to_string())).await?;
        Ok(())
    }

    async fn finish(&self, run: &Run, context: &Context<'_>, progress: &Progress) -> Result<Option<Applied>, DeploymentError> {
        let Context { archives, placement, machines, .. } = context;
        let (operator, claim) = (&archives.operator, machines.claim);
        run.bounded(async || {
            let repository = archives.repository().await?;
            self.set_connections(context, progress, Access::Restored).await?;
            release(self.archives(), claim, repository, progress.reservation, run.parallel).await?;
            lost_machine::recovered(claim, repository, &self.entries.iter().map(|entry| &entry.data).collect()).await
        })
        .await?;
        let excluded = progress.excluded(&claim.state(), placement)?;
        let applied = Box::pin(crate::releases::recover(run, operator.document, &self.environment, operator.host, claim, &progress.owners)).await;
        DeploymentError::cleaned(applied, run.bounded(async || resume(&machines.runtime, &progress.paused, &excluded, claim).await).await)
    }
}

// --- [REVIEW]

impl Restoration {
    async fn review(&self, context: &Context<'_>, progress: &Progress, prior: Option<&Self>) -> Result<(), DeploymentError> {
        let Context { placement, writers, machines: Machines { operator, state, runtime, bound, .. }, .. } = context;
        match progress.stage {
            Stage::Undoing { .. } => return Err(refused(self.id, "an earlier run was refused and ended before it had cleaned up")),
            Stage::Resuming => return Ok(()),
            Stage::Loading | Stage::Pausing | Stage::Sealing | Stage::Preserving | Stage::Exchanging => (),
        }
        (prior.is_some() || self.keep_until > Timestamp::now()).ok_or_else(|| refused(&self.environment, "the restore plan expired. Plan the restore again"))?;
        writers.containers(runtime, operator, *bound).await?;
        let pins = lost_machine::pins(state)?;
        let selector = match self.scope {
            RestoreScope::Selected => self.entries.first().map(|entry| Selector::from(&entry.data)),
            RestoreScope::Databases | RestoreScope::MachineRecovery => None,
        };
        let selected = select(placement, state, &pins, self.scope, selector.as_ref())?;
        let planned = self.entries.iter().map(|entry| (&entry.data, entry)).collect::<BTreeMap<_, _>>();
        let changes = planned.into_iter().merge_join_by(&selected, |(planned, _), (data, _)| planned.cmp(data)).filter_map(|pair| match pair {
            EitherOrBoth::Left((data, _)) => Some(refused(data, "is in the plan and no longer part of this restore. Plan the restore again")),
            EitherOrBoth::Right((data, _)) => Some(refused(data, "is part of this restore and not in the plan. Plan the restore again")),
            EitherOrBoth::Both((_, entry), (_, selection)) => entry.require(selection).err(),
        });
        DeploymentError::all(changes)?;
        let reviewing = stream::iter(self.entries()).map(async |(index, entry)| {
            let (Entry { data, archive, .. }, subject) = (entry, entry.data.subject(state));
            (archive.subject == subject).ok_or_else(|| refused(data, format_args!("the plan names an archive of {}, and its archives are those of {subject}", archive.subject)))?;
            let pinned = pins.of(data).map(|(_, pin)| &pin.archive).filter(|_| self.scope == RestoreScope::MachineRecovery);
            let other = pinned.filter(|pinned| !pinned.same_capture(archive) || pinned.version != archive.version);
            other.map_or(Ok(()), |pinned| Err(refused(data, format_args!("the plan names archive {}, and {} is reserved for the lost machine", archive.id, pinned.id))))?;
            if prior.is_none_or(|prior| prior.entries.get(index) != Some(entry)) {
                entry.require_former_archives(context.archives).await?;
            }
            if progress.stage == Stage::Exchanging {
                return Ok(());
            }
            context.archives.repository().await?.refresh(archive).await?;
            let opened = context.machines.open(entry).await?;
            match progress.stage {
                Stage::Loading => opened.require(&entry.change, false).await,
                stage => opened.admit(self.slot(index), &entry.change, progress.loaded.get(&index), stage.is_sealed()).await,
            }?;
            entry.require_bucket(context, &opened).await
        });
        reviewing.buffered(bound.get()).try_collect().await
    }
}

impl Entry {
    fn require(&self, selection: &Selection) -> Result<(), DeploymentError> {
        let Self { data, machine, owners, recovery, .. } = self;
        (*machine == selection.machine).ok_or_else(|| refused(data, format_args!("the plan restores it on {machine}, and it is on {}", selection.machine)))?;
        let names = |owners: &BTreeSet<Address>| owners.iter().format(", ").to_string();
        (*owners == selection.owners).ok_or_else(|| refused(data, format_args!("it belonged to {} in the plan, and belongs to {}", names(owners), names(&selection.owners))))?;
        (*recovery == selection.recovery).ok_or_else(|| refused(data, "the recovery of its lost machine began or ended after the plan. Plan the restore again"))
    }

    async fn require_former_archives(&self, archives: &Archives<'_>) -> Result<(), DeploymentError> {
        let Some((next, saved)) = self.former_archives.split_last() else { return Ok(()) };
        let repository = archives.repository().await?;
        check_lock(repository, archives.policy).await?;
        for former in saved {
            repository.find(&self.archive.subject, former.id, None).await?.ok_or_else(|| refused(&self.data, format_args!("archive {} of its former contents is gone", former.id)))?;
        }
        let taken = repository.find(&self.archive.subject, next.id, None).await?;
        taken.map_or(Ok(()), |taken| Err(refused(&self.data, format_args!("archive {} exists already, and the plan saves the former contents under that ID. Plan the restore again", taken.id))))
    }

    async fn require_bucket(&self, context: &Context<'_>, opened: &Opened<'_>) -> Result<(), DeploymentError> {
        let Change::Bucket { .. } = &self.change else { return Ok(()) };
        let (contents, file) = context.read(self).await?;
        (opened.compare(&contents, &file).await? == self.change).ok_or_else(|| refused(&self.data, "the bucket changed after review. Plan the restore again"))
    }
}

// --- [STEPS]

impl Restoration {
    async fn load(&self, context: &Context<'_>, progress: &mut Progress) -> Result<(), DeploymentError> {
        let (address, claim) = (self.address()?, context.machines.claim);
        for (index, entry) in self.entries() {
            let opened = context.machines.open(entry).await?;
            let started = match progress.loaded.get(&index) {
                None => opened.start(&entry.change).await?,
                Some(Loaded::Started { oid }) => Some(Loaded::Started { oid: *oid }),
                Some(Loaded::Database(_) | Loaded::Keys | Loaded::Preserved(_) | Loaded::Exchanged(_)) => None,
            };
            let Some(Loaded::Started { oid }) = started else { continue };
            progress.loaded.insert(index, Loaded::Started { oid });
            progress.record(claim, &address, Stage::Loading).await?;
            let (contents, file) = context.read(entry).await?;
            claim.admit().await?;
            let loaded = opened.load(self.slot(index), (&entry.change, Loaded::Started { oid }), &contents, &file).await?;
            progress.loaded.insert(index, loaded);
            progress.record(claim, &address, Stage::Loading).await?;
        }
        context.machines.each(self.entries(), async |index, entry, opened| opened.admit(self.slot(index), &entry.change, progress.loaded.get(&index), false).await).await
    }

    async fn pause(&self, run: &Run, context: &Context<'_>, progress: &mut Progress) -> Result<(), DeploymentError> {
        let Machines { operator, state, claim, runtime, .. } = &context.machines;
        let active = context.writers.participants(run, runtime, operator, state).await?;
        active.into_iter().for_each(|(machine, active)| progress.paused.entry(machine).or_default().extend(active));
        progress.record(claim, &self.address()?, progress.stage).await?;
        pause_writers(runtime, &progress.paused, claim).await
    }

    async fn preserve(&self, context: &Context<'_>, index: usize, entry: &Entry, progress: &mut Progress) -> Result<(), DeploymentError> {
        let Some(former) = entry.former_archives.last() else { return Ok(()) };
        if matches!(progress.loaded.get(&index), Some(Loaded::Preserved(_) | Loaded::Exchanged(_))) {
            return Ok(());
        }
        let (repository, claim) = (context.archives.repository().await?, context.machines.claim);
        let archive = match repository.find(&entry.archive.subject, former.id, None).await? {
            Some(archive) => archive,
            None => {
                let opened = context.machines.open(entry).await?;
                opened.require(&entry.change, true).await?;
                entry.require_bucket(context, &opened).await?;
                let captured = opened.capture(|_| false, drop).await?;
                claim.admit().await?;
                let capture = Capture {
                    subject: &entry.archive.subject,
                    id: former.id,
                    captured: captured.at,
                    expiry: Expiry::At(former.keep_until),
                    description: &captured.contents,
                    file: captured.file.path(),
                    retain_until: context.archives.policy.lock.map(|period| lock_end(period).max(former.keep_until)),
                    ..
                };
                repository.save(capture).await?
            }
        };
        claim.admit().await?;
        repository.reserve(&archive, progress.reservation, Extent::Archive).await?;
        progress.loaded.insert(index, Loaded::Preserved(Box::new(archive)));
        progress.record(claim, &self.address()?, progress.stage).await
    }

    async fn exchange(&self, context: &Context<'_>, index: usize, entry: &Entry, progress: &mut Progress) -> Result<(), DeploymentError> {
        self.preserve(context, index, entry, progress).await?;
        let archive = match entry.change {
            Change::Postgres { .. } | Change::KeyValue { .. } => None,
            Change::Bucket { .. } | Change::Volume { .. } => Some(context.read(entry).await?.1),
        };
        let claim = context.machines.claim;
        claim.admit().await?;
        context.machines.open(entry).await?.exchange(self.slot(index), &entry.change, progress.loaded.get(&index), archive.as_ref()).await?;
        let exchanged = progress.loaded.remove(&index).map_or(Loaded::Exchanged(None), Loaded::exchanged);
        progress.loaded.insert(index, exchanged);
        progress.record(claim, &self.address()?, Stage::Exchanging).await
    }

    async fn set_connections(&self, context: &Context<'_>, progress: &Progress, access: Access) -> Result<(), DeploymentError> {
        let loaded = self.entries().filter(|(index, _)| progress.loaded.get(index).and_then(Loaded::database).is_some());
        context.machines.each(loaded, async |index, entry, opened| opened.set_connections(&entry.change, progress.loaded.get(&index), access).await).await
    }
}

// --- [RELAY_RECEIPTS]

impl Restoration {
    async fn require_receipts(&self, context: &Context<'_>, progress: &Progress) -> Result<(), DeploymentError> {
        let restored = progress.loaded.iter().filter_map(|(index, loaded)| {
            let (entry, database) = (self.entries.get(*index)?, loaded.database()?);
            let (Change::Postgres { system, .. }, Data::Database(name)) = (&entry.change, &entry.data) else { return None };
            Some((name, (*system, &database.relay)))
        });
        let restored = restored.collect::<BTreeMap<_, _>>();
        if restored.is_empty() {
            return Ok(());
        }
        let Context { placement, machines: Machines { operator, state, runtime, bound, .. }, .. } = context;
        let current = databases(&placement.resources.instances).filter_map(|(database, share)| matches!(share.kind, ShareKind::Database { .. }).then_some(database));
        let recorded = state.services.instances.iter().filter_map(|(name, instance)| {
            let ownership = instance.ownership.as_ref()?;
            (ownership.engine == ServiceEngine::Postgres).then_some((name, ownership))
        });
        let recorded = recorded.flat_map(|(instance, ownership)| ownership.shares.keys().map(|name| Database { instance: instance.clone(), name: name.clone() }));
        let read = current.chain(recorded).collect::<BTreeSet<_>>();
        let reading = stream::iter(read).map(async |database| {
            let machine = state.home(&database.instance).ok_or_else(|| database.unmanaged())?;
            let docker = &runtime.get(machine).ok_or_else(|| refused(machine, "cannot read relay receipts"))?.docker;
            let target = ServiceTarget { docker, project: &operator.project, stored: state.services.stored(&database.instance)?, bound: *bound };
            let (system, proposed) = restored.get(&database).copied().unzip();
            let (server, schema) = (target.postgres()?, Schema::default());
            let live = session(&server, &database.name, system, async |connection| schema.relay_progress(connection).await).await?;
            proposed.is_none_or(|copy| !copy.behind(&live)).ok_or_else(|| refused(&database, "the archive predates live relay receipts or pruned outbox messages"))?;
            Ok::<_, DeploymentError>((database.to_string(), (live, proposed)))
        });
        let databases: BTreeMap<_, _> = reading.buffered(bound.get()).try_collect().await?;
        let origins = databases
            .iter()
            .filter_map(|(database, (live, proposed))| Some((database, live, (*proposed)?)))
            .flat_map(|(database, live, proposed)| live.origin.into_iter().chain(proposed.origin).map(move |origin| (origin, (database, proposed))))
            .collect::<BTreeMap<_, _>>();
        let failures = databases.iter().flat_map(|(database, (live, proposed))| {
            let (databases, origins) = (&databases, &origins);
            let source = proposed.unwrap_or(live);
            let outgoing = source.outgoing.iter().filter_map(move |(queue, sent)| {
                let peer = sent.destination.as_ref().and_then(|destination| databases.get(destination));
                let is_affected = proposed.is_some() || peer.is_some_and(|(_, next)| next.is_some());
                let destination = peer.map(|(live, next)| next.unwrap_or(live));
                (is_affected && source.crosses(queue, sent, destination)).then(|| refused(database, format_args!("the archive cannot reconcile relay receipts for {queue}")))
            });
            let incoming = source.receipts.iter().flat_map(move |(&origin, queues)| {
                queues.iter().filter_map(move |(queue, &position)| {
                    let (sender, proposed) = origins.get(&origin)?;
                    (!proposed.covers(origin, queue, database, position)).then(|| refused(sender, format_args!("the archive omits a receipt for {queue} on {database}")))
                })
            });
            outgoing.chain(incoming)
        });
        DeploymentError::all(failures)
    }
}
