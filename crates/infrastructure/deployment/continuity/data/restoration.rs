use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use futures::{
    StreamExt, TryStreamExt,
    future::{OptionFuture, join},
    stream,
};
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use tempfile::NamedTempFile;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::{Document, Rename, Renames};
use zirbana::provider::Store;
use zirbana::reference::{Address, Kind, Segment};
use zirbana_backup::{Archive, Capture, Repository, Subject};
use zirbana_docker::Docker;
use zirbana_object_storage::{BucketError, BucketRestore};
use zirbana_placement::services::ServicePlacement;
use zirbana_provisioning::execution::Outputs;
use zirbana_provisioning::graph::Action;

use super::{Contents, Data, Source, bucket_error, refused};
use crate::DeploymentError;
use crate::continuity::{Archives, lock_end, lost_machine, release, replacement, reserve, service_restore};
use crate::disclosure::Withheld;
use crate::host::{Host, Run};
use crate::plan::placement;
use crate::record::Retained;
use crate::requests::backups::ArchiveId;
use crate::state::{Claim, Review, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DataRestoration {
    id: Uuid,
    backend: Name,
    pub(crate) environment: Name,
    #[schemars(with = "Store")]
    store: Withheld<Store>,
    target: Data,
    machine: Name,
    #[serde(skip_serializing_if = "Option::is_none")]
    recovery: Option<Uuid>,
    volume: Option<Retained>,
    pub archive: Archive,
    #[schemars(with = "String")]
    keep_until: Timestamp,
    bucket: Option<BucketRestore>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    intervening_archives: Vec<Preservation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Preservation {
    id: Uuid,
    #[schemars(with = "String")]
    keep_until: Timestamp,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DataRestored {
    #[serde(flatten)]
    pub restoration: DataRestoration,
    pub former_archive: Uuid,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Former {
    reservation: Uuid,
    contents: Contents,
    #[serde(rename = "formerUntil")]
    retain_until: Timestamp,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Resume {
    reservation: Uuid,
    writers: BTreeMap<Name, replacement::Paused>,
    phase: Phase,
}

impl Resume {
    pub(crate) fn renamed(self, renames: &Renames) -> Result<Self, zirbana_state::StateFailure> {
        let writers = crate::state::renames::remap(self.writers, |machine, writers| Ok((renames.name::<{ Kind::Machine }>(machine), writers.renamed(renames))))?;
        Ok(Self { writers, ..self })
    }
}

impl Rename for DataRestoration {
    fn renamed(self, renames: &Renames) -> Self {
        let target = match self.target {
            Data::Volume(owner) => Data::Volume(owner.renamed(renames)),
            Data::Bucket { owner, instance, name, writable } => Data::Bucket { owner: owner.renamed(renames), instance, name, writable },
        };
        Self { target, machine: renames.name::<{ Kind::Machine }>(self.machine), volume: self.volume.renamed(renames), ..self }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Phase {
    Pausing,
    Preserving,
    Replacing(Box<Archive>),
    Resuming,
    Aborting,
}

impl Phase {
    const fn revisable(&self) -> bool { matches!(self, Self::Preserving | Self::Replacing(_)) }
}

impl Resume {
    async fn preserved(&self, repository: &Repository, plan: &DataRestoration) -> Result<Option<Archive>, DeploymentError> {
        let copy = plan.preservation();
        let archive = match &self.phase {
            Phase::Replacing(held) => Some(repository.reviewed(held).await?),
            Phase::Pausing | Phase::Preserving => repository.find(&plan.archive.subject, copy.id).await?,
            Phase::Resuming | Phase::Aborting => None,
        };
        archive
            .map(|held| {
                let former = held.read_description::<Former>()?;
                (held.id == copy.id && held.subject == plan.archive.subject && former.retain_until == copy.keep_until && former.reservation == self.reservation)
                    .ok_or_else(|| refused(plan.owner(), "the retained copy changed after review"))?;
                contents(plan.owner(), &held)?;
                Ok(held)
            })
            .transpose()
    }
}

pub(in crate::continuity) enum Execution<'held> {
    Standalone { review: Review<'held>, writers: Option<&'held BTreeSet<Address>> },
    Integrated { claim: &'held Claim, parent: &'held Address },
}

impl<'held> Execution<'held> {
    async fn accept(self) -> Result<&'held Claim, DeploymentError> {
        match self {
            Self::Standalone { review, .. } => Ok(review.accept().await?),
            Self::Integrated { claim, .. } => Ok(claim),
        }
    }
}

impl fmt::Display for DataRestoration {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let archive = super::super::archive_id(self.archive.id, self.archive.version.as_deref());
        writeln!(out, "Restore {} on {} from archive {archive}, captured {}", self.owner(), self.machine, self.archive.captured)?;
        match &self.bucket {
            Some(plan) => write!(out, "{plan}")?,
            None => writeln!(out, "Replace the contents of volume {}", self.volume.as_ref().map_or("", |volume| volume.volume.as_str()))?,
        }
        match self.intervening_archives.last() {
            None => writeln!(out, "Pause writers and archive the former contents as {} until {}", self.id, self.keep_until),
            Some(Preservation { id, keep_until }) => writeln!(out, "Keep writers paused and archive intervening changes as {id} until {keep_until}. Former data remains in {}", self.id),
        }
    }
}

impl DataRestoration {
    #[must_use]
    pub const fn owner(&self) -> &Address { self.target.owner() }

    #[must_use]
    pub const fn bucket(&self) -> Option<&BucketRestore> { self.bucket.as_ref() }

    pub(crate) const fn machine(&self) -> &Name { &self.machine }

    pub(crate) const fn former_archive(&self) -> Uuid { self.id }

    pub(in crate::continuity) fn report(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let archive = super::super::archive_id(self.archive.id, self.archive.version.as_deref());
        writeln!(out, "Restored {} from {archive}. Former data is in archive {}, kept until {}", self.owner(), self.id, self.keep_until)?;
        self.intervening_archives.iter().try_for_each(|Preservation { id, keep_until }| writeln!(out, "Intervening changes are in archive {id}, kept until {keep_until}"))
    }
}

impl fmt::Display for DataRestored {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.restoration.report(out) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANS]

pub(crate) async fn restore_plan(
    run: &Run,
    document: &Document,
    environment: &Name,
    host: &Host,
    owner: &Address,
    selected: ArchiveId,
    keep_until: Option<Timestamp>,
) -> Result<DataRestoration, DeploymentError> {
    let archives = Archives::open(run, document, environment, host).await?;
    run.bounded(async || {
        let state = archives.operator.state().await?;
        lost_machine::ready(&state, archives.named)?;
        service_restore::ensure_idle(&state)?;
        match unfinished(&state)? {
            Some((mut plan, progress)) if plan.owner() == owner && selected.matches(plan.archive.id, plan.archive.version.as_deref()) => {
                plan.reconsider(run, &archives, &state, progress.as_ref(), keep_until).await?;
                Ok(plan)
            }
            Some((plan, _)) => Err(plan.unfinished()),
            None => {
                let pin = lost_machine::resource_archive(&state, owner)?;
                plan_resource(run, &archives, &state, owner, selected, keep_until, pin.as_ref()).await
            }
        }
    })
    .await
}

pub(in crate::continuity) async fn lost_plans(
    run: &Run,
    archives: &Archives<'_>,
    state: &Snapshot,
    keep_until: Timestamp,
    pins: &BTreeMap<Address, (Uuid, lost_machine::PinnedArchive)>,
) -> Result<Vec<DataRestoration>, DeploymentError> {
    stream::iter(pins).map(async |(owner, pin)| plan_resource(run, archives, state, owner, ArchiveId::Latest, Some(keep_until), Some(pin)).await).buffered(run.parallel.get()).try_collect().await
}

pub(in crate::continuity) async fn reconsider(run: &Run, archives: &Archives<'_>, state: &Snapshot, plans: &mut [DataRestoration], keep_until: Option<Timestamp>) -> Result<(), DeploymentError> {
    let pending = pending(state)?;
    let revising = stream::iter(plans).map(async |plan| {
        let progress = pending.as_ref().filter(|(held, _)| held.id == plan.id).map(|(_, progress)| progress);
        plan.reconsider(run, archives, state, progress, keep_until).await
    });
    revising.buffered(run.parallel.get()).try_collect().await
}

pub(in crate::continuity) fn revises(updated: &[DataRestoration], prior: &[DataRestoration]) -> bool {
    updated.len() == prior.len() && updated.iter().zip(prior).all(|(next, held)| next.revises(held))
}

pub(in crate::continuity) async fn review(run: &Run, archives: &Archives<'_>, state: &Snapshot, plans: &[DataRestoration]) -> Result<(), DeploymentError> {
    let pending = pending(state)?;
    let operator = &archives.operator;
    let pins = lost_machine::pins(state)?.resources;
    let reviewing = stream::iter(plans).map(async |plan| {
        let prior = pending.as_ref().filter(|(held, _)| held.id == plan.id);
        let phase = match plan.phase(state, prior, Phase::Preserving)? {
            None | Some(Phase::Resuming) => return Ok(()),
            Some(phase) => phase,
        };
        let pinned = pins.get(plan.owner()).is_some_and(|(request, pin)| Some(*request) == plan.recovery && plan.archive.version == pin.archive.version && plan.archive.same_capture(&pin.archive));
        pinned.ok_or_else(|| refused(plan.owner(), "the machine recovery changed after review"))?;
        let docker = operator.docker(Some(&plan.machine), state).await?;
        plan.inputs(run, archives, state, &docker, &phase, prior).await.map(drop)
    });
    run.bounded(async || reviewing.buffered(run.parallel.get()).try_collect().await).await
}

async fn plan_resource(
    run: &Run,
    archives: &Archives<'_>,
    state: &Snapshot,
    owner: &Address,
    selected: ArchiveId,
    keep_until: Option<Timestamp>,
    pin: Option<&(Uuid, lost_machine::PinnedArchive)>,
) -> Result<DataRestoration, DeploymentError> {
    let (operator, named) = (&archives.operator, archives.named);
    let (target, machine) = resolve(archives, state, owner)?;
    let keep_until = deadline(owner, archives, keep_until)?;
    let repository = archives.repository().await?;
    crate::continuity::check_lock(repository, archives.policy).await?;
    let held = match pin {
        Some((_, pin)) if selected.matches(pin.archive.id, pin.archive.version.as_deref()) => repository.reviewed(&pin.archive).await?,
        _ => select(repository, state, owner, selected).await?,
    };
    let (docker, opened) = join(operator.docker(Some(machine), state), open(repository, &target, &held)).await;
    let (docker, file) = crate::errors::both(docker, opened)?;
    let (volume, bucket) = match target.open(run, &docker, archives, state).await? {
        Source::Volume { identity, .. } => (Some(identity), None),
        source @ Source::Bucket { .. } => (None, source.bucket_plan(&file).await?),
    };
    Ok(DataRestoration {
        id: Uuid::now_v7(),
        backend: operator.document.backend.clone(),
        environment: named.id.name().clone(),
        store: archives.store.clone().into(),
        target,
        machine: machine.clone(),
        recovery: pin.map(|(request, _)| *request),
        volume,
        archive: held,
        keep_until,
        bucket,
        intervening_archives: Vec::new(),
    })
}

fn deadline(owner: &Address, archives: &Archives<'_>, requested: Option<Timestamp>) -> Result<Timestamp, DeploymentError> {
    requested
        .or_else(|| archives.policy.schedule.map(|policy| lock_end(policy.keep)))
        .filter(|until| *until > Timestamp::now())
        .ok_or_else(|| refused(owner, "state a future time with --keep-until, or declare a backup schedule with keep"))
}

// --- [RESTORATION]

impl DataRestoration {
    async fn incoming(&self, repository: &Repository) -> Result<NamedTempFile, DeploymentError> { open(repository, &self.target, &repository.reviewed(&self.archive).await?).await }

    fn preservation(&self) -> Preservation { self.intervening_archives.last().copied().unwrap_or(Preservation { id: self.id, keep_until: self.keep_until }) }

    async fn reconsider(&mut self, run: &Run, archives: &Archives<'_>, state: &Snapshot, progress: Option<&Resume>, keep_until: Option<Timestamp>) -> Result<(), DeploymentError> {
        if progress.is_some_and(|held| !held.phase.revisable()) || state.record(&self.address()?).is_some_and(|record| record.standing.is_some()) {
            return Ok(());
        }
        self.require_placement(archives, state)?;
        let operator = &archives.operator;
        let repository = archives.repository().await?;
        let copy = self.preservation();
        let preserved = OptionFuture::from(progress.map(|held| held.preserved(repository, self))).await.transpose()?.flatten();
        let changed = match &self.bucket {
            Some(reviewed) => {
                let (docker, file) = join(operator.docker(Some(&self.machine), state), self.incoming(repository)).await;
                let (docker, file) = crate::errors::both(docker, file)?;
                let current = self.target.open(run, &docker, archives, state).await?.bucket_plan(&file).await?;
                let remaining = current.ok_or_else(|| refused(self.owner(), "the bucket changed after review"))?;
                match reviewed.covers(&remaining) {
                    Ok(()) if progress.is_some_and(|held| matches!(held.phase, Phase::Replacing(_))) || *reviewed == remaining => None,
                    Ok(()) | Err(BucketError::Changed(_)) => Some(remaining),
                    Err(error) => return Err(bucket_error(error)),
                }
            }
            None => None,
        };
        if preserved.is_some() && changed.is_none() {
            return Ok(());
        }
        let keep_until = deadline(self.owner(), archives, Some(copy.keep_until).filter(|until| *until > Timestamp::now()).or(keep_until))?;
        match preserved {
            Some(_) => self.intervening_archives.push(Preservation { id: Uuid::now_v7(), keep_until }),
            None => *self.intervening_archives.last_mut().map_or(&mut self.keep_until, |latest| &mut latest.keep_until) = keep_until,
        }
        if let Some(remaining) = changed {
            self.bucket = Some(remaining);
        }
        Ok(())
    }

    pub(crate) async fn apply(self, run: &Run, document: &Document, host: &Host) -> Result<DataRestored, DeploymentError> {
        let archives = Archives::open(run, document, &self.environment, host).await?;
        let owner = self.target.owner();
        self.require_store(&archives)?;
        archives
            .operator
            .reviewed(run, zirbana_state::Scope::everything(), format_args!("backup restore {} {owner}", self.environment), async |review| {
                let state = review.state();
                crate::rotation::ensure_idle(&state, &self.environment)?;
                lost_machine::ready(&state, archives.named)?;
                service_restore::ensure_idle(&state)?;
                let activation = self.activation_address()?;
                let writers = match activating(&state)? {
                    Some((plan, writers)) if self.revises(&plan) => Some(writers),
                    Some((plan, _)) => return Err(plan.unfinished()),
                    None if state.record(&self.address()?).is_some_and(|record| record.standing.is_some()) => None,
                    None if self.recovery.is_some() => {
                        let dependencies = placement(document, archives.named, &state.native())?.dependencies;
                        let writers = replacement::writers(&state, &dependencies)?.into_iter().filter_map(|(writer, needs)| needs.contains(owner).then_some(writer));
                        let daemons = Address::from(Segment::Machine(self.machine.clone())).child(Segment::Daemons);
                        Some(writers.chain([daemons]).collect::<BTreeSet<_>>())
                    }
                    None => None,
                };
                let claim = Box::pin(self.restore_in_claim(run, &archives, &state, Execution::Standalone { review, writers: writers.as_ref() })).await?;
                let starting = writers.as_ref().map(async |affected| {
                    let outcome = Box::pin(crate::rollout::recover(run, document, &self.environment, host, claim, affected)).await?;
                    DeploymentError::all(outcome.into_iter().flat_map(|applied| {
                        let waiting = (!applied.outcome.withheld.is_empty()).then_some(DeploymentError::Unresolved("restored app activation"));
                        applied.outcome.failures.into_iter().chain(waiting)
                    }))?;
                    claim.record(&activation, |held| held.complete(Outputs::default())).await?;
                    Ok::<_, DeploymentError>(())
                });
                OptionFuture::from(starting).await.transpose().map(drop)
            })
            .await?;
        let former_archive = self.id;
        Ok(DataRestored { restoration: self, former_archive })
    }

    fn require_store(&self, archives: &Archives<'_>) -> Result<(), DeploymentError> {
        (self.backend == archives.operator.document.backend && &self.environment == archives.named.id.name() && self.store == archives.store.clone().into())
            .ok_or_else(|| refused(self.owner(), "the backup store changed after review. Plan the restore again"))
    }

    fn require_placement(&self, archives: &Archives<'_>, state: &Snapshot) -> Result<(), DeploymentError> {
        self.require_store(archives)?;
        let owner = self.owner();
        let (target, machine) = resolve(archives, state, owner)?;
        (target == self.target && machine == &self.machine && super::subject(&super::archived_owner(state, owner)) == self.archive.subject)
            .ok_or_else(|| refused(owner, "its placement or ownership changed after review"))
    }

    fn phase(&self, state: &Snapshot, prior: Option<&(Self, Resume)>, initial: Phase) -> Result<Option<Phase>, DeploymentError> {
        let record = state.record(&self.address()?);
        match (record.and_then(|held| held.standing.as_ref()), prior) {
            (Some(done), _) => (done.work == serde_json::to_value(self)?).then_some(None).ok_or_else(|| refused(self.owner(), "a different restore already completed under this ID")),
            (_, Some((held, progress))) if held == self => Ok(Some(progress.phase.clone())),
            (_, Some((held, progress))) if progress.phase.revisable() && self.revises(held) => Ok(Some(Phase::Preserving)),
            (_, Some((held, _))) => Err(held.unfinished()),
            (_, None) if record.and_then(|held| held.latest.as_ref()).is_some() => Err(refused(self.owner(), "writers resumed after the restore was rejected. Plan the restore again")),
            (_, None) if self.keep_until <= Timestamp::now() || !self.intervening_archives.is_empty() => Err(refused(self.owner(), "the restore plan expired. Plan the restore again")),
            (_, None) => Ok(Some(initial)),
        }
    }

    async fn inputs(&self, run: &Run, archives: &Archives<'_>, state: &Snapshot, docker: &Docker, phase: &Phase, prior: Option<&(Self, Resume)>) -> Result<NamedTempFile, DeploymentError> {
        self.require_placement(archives, state)?;
        let repository = archives.repository().await?;
        crate::continuity::check_lock(repository, archives.policy).await?;
        let preserving = self.preservation();
        match prior {
            None => repository
                .find(&self.archive.subject, preserving.id)
                .await?
                .is_none()
                .ok_or_else(|| refused(self.owner(), "the former archive already exists without an active restore. Plan the restore again"))?,
            Some((previous, progress)) => {
                let same = previous.preservation().id == preserving.id;
                let valid = match progress.preserved(repository, previous).await? {
                    Some(_) => previous == self || !same && preserving.keep_until > Timestamp::now(),
                    None => same && preserving.keep_until > Timestamp::now(),
                };
                valid.ok_or_else(|| refused(self.owner(), "the retained copy changed or expired. Review the remaining changes"))?;
            }
        }
        let (source, file) = join(self.destination(run, archives, state, docker), self.incoming(repository)).await;
        let (source, file) = crate::errors::both(source, file)?;
        self.require_bucket(&source, &file, phase).await?;
        Ok(file)
    }

    async fn destination<'opened>(&'opened self, run: &Run, archives: &'opened Archives<'_>, state: &'opened Snapshot, docker: &'opened Docker) -> Result<Source<'opened>, DeploymentError> {
        let source = self.target.open(run, docker, archives, state).await?;
        match (&source, &self.volume, &self.bucket) {
            (Source::Volume { identity, .. }, Some(volume), None) if identity == volume => Ok(source),
            (Source::Bucket { .. }, None, Some(_)) => Ok(source),
            _ => Err(refused(self.owner(), "the restore destination changed after review")),
        }
    }

    async fn require_bucket(&self, source: &Source<'_>, file: &NamedTempFile, phase: &Phase) -> Result<(), DeploymentError> {
        match (&self.bucket, source.bucket_plan(file).await?) {
            (None, None) => Ok(()),
            (Some(reviewed), Some(current)) if matches!(phase, Phase::Replacing(_)) => reviewed.covers(&current).map_err(bucket_error),
            (Some(reviewed), Some(current)) if *reviewed == current => Ok(()),
            _ => Err(refused(self.owner(), "the bucket changed after review. Plan the restore again")),
        }
    }

    pub(in crate::continuity) async fn restore_in_claim<'held>(&self, run: &Run, archives: &Archives<'_>, state: &Snapshot, execution: Execution<'held>) -> Result<&'held Claim, DeploymentError> {
        let owner = self.target.owner();
        let address = self.address()?;
        let pending = pending(state)?;
        let starting = pending.is_none();
        let operator = &archives.operator;
        let (claim, writers, parent) = match &execution {
            Execution::Standalone { review, writers } => (review.claim, *writers, None),
            Execution::Integrated { claim, parent } => (*claim, None, Some(*parent)),
        };
        let Some(phase) = self.phase(state, pending.as_ref(), parent.map_or(Phase::Pausing, |_| Phase::Preserving))? else {
            return match execution {
                Execution::Standalone { review, writers: None } => Ok(review.claim),
                continuing => continuing.accept().await,
            };
        };
        let work = serde_json::to_value(self)?;
        let revising = pending.as_ref().is_some_and(|(previous, _)| previous != self);
        let repository = run.bounded(async || archives.repository().await).await?;
        let activation = self.activation_address()?;
        let opening = async || {
            let docker = claim.fenced(operator.docker(Some(&self.machine), state).await?);
            let recovery = lost_machine::resource_archive(state, owner)?.map(|(request, _)| request);
            (recovery == self.recovery).ok_or_else(|| refused(owner, "the machine recovery changed after review"))?;
            let file = self.inputs(run, archives, state, &docker, &phase, pending.as_ref()).await?;
            Ok::<_, DeploymentError>((docker, file))
        };
        let incoming = match phase {
            Phase::Aborting => Err(refused(owner, "resuming cleanup of the refused restore")),
            Phase::Resuming => Ok(None),
            Phase::Pausing if !starting => run.bounded(opening).await.map(Some),
            Phase::Pausing | Phase::Preserving | Phase::Replacing(_) => Ok(Some(run.bounded(opening).await?)),
        };
        let mut progress = match pending {
            None => Resume { reservation: Uuid::now_v7(), writers: BTreeMap::new(), phase },
            Some((_, progress)) => Resume { phase, ..progress },
        };
        let record = async |resume: &Resume| {
            let receipt = serde_json::to_value(resume)?;
            let activating = writers.map(serde_json::to_value).transpose()?;
            claim
                .update(|next| {
                    parent.into_iter().try_for_each(|parent| service_restore::accepted(next, parent, self))?;
                    let mut save = |key: &Address, action, evidence| {
                        let record = next.records.entry(key.clone()).or_default();
                        if let Some(open) = record.latest.as_mut().filter(|request| revising && request.action == action && request.outcome.is_none()) {
                            open.work.clone_from(&work);
                        }
                        record.intend(key, action, work.clone(), evidence, None).map(drop)
                    };
                    save(&address, Action::Replace, receipt)?;
                    activating.into_iter().try_for_each(|evidence| save(&activation, Action::Run, evidence))?;
                    Ok::<_, DeploymentError>(())
                })
                .await
        };
        let (peers, blocked, affected) = match parent {
            None => {
                let dependencies = placement(operator.document, archives.named, &state.native())?.dependencies;
                let blocked = replacement::writers(state, &dependencies)?.into_keys().chain(writers.into_iter().flatten().cloned()).collect::<BTreeSet<_>>();
                let affected = replacement::Writers::for_data(state, &dependencies, &BTreeSet::from([owner.clone()]), [self.machine.clone()].into());
                let peers = run.bounded(async || replacement::runtime(operator, state, claim, run.parallel, &affected.machines).await).await?;
                if starting {
                    run.bounded(async || affected.containers(&peers, operator, run.parallel).await).await?;
                }
                (peers, blocked, Some(affected))
            }
            Some(_) => (BTreeMap::new(), BTreeSet::new(), None),
        };
        execution.accept().await?;
        let releasing = |reservation| release([&self.archive], claim, repository, reservation, run.parallel);
        let reserving = async || reserve([&self.archive], claim, repository, progress.reservation, run.parallel).await;
        if parent.is_none()
            && starting
            && let Err(error) = run.bounded(reserving).await
        {
            return DeploymentError::cleaned(Err(error), releasing(progress.reservation).await);
        }
        let prepare = async |resume: &mut Resume, docker: &Docker, input: &NamedTempFile| {
            if starting || revising {
                record(resume).await?;
            }
            if let Some(affected) = &affected {
                let active = affected.participants(&peers, operator, state, run.parallel).await?;
                active.into_iter().for_each(|(machine, active)| resume.writers.entry(machine).or_default().extend(active));
                record(resume).await?;
                replacement::pause_writers(&peers, &resume.writers, claim).await?;
            }
            if matches!(resume.phase, Phase::Replacing(_)) {
                return Ok(None);
            }
            let source = self.destination(run, archives, state, docker).await?;
            self.require_bucket(&source, input, &resume.phase).await?;
            let Preservation { id, keep_until } = self.preservation();
            let preserved = match resume.preserved(repository, self).await? {
                Some(archive) => archive,
                None => {
                    (keep_until > Timestamp::now()).ok_or_else(|| refused(owner, "give a future --keep-until for the former contents"))?;
                    let (captured, contents, file) = source.capture().await?;
                    claim.admit().await?;
                    let retain_until = archives.policy.lock.map(|period| lock_end(period).max(keep_until));
                    let former = Former { reservation: resume.reservation, contents, retain_until: keep_until };
                    repository.save(Capture { subject: &self.archive.subject, id, captured, is_scheduled: false, description: &former, file: file.path(), retain_until }).await?
                }
            };
            claim.admit().await?;
            repository.reserve(&preserved, resume.reservation).await?;
            Ok::<_, DeploymentError>(Some(preserved))
        };
        let prepared = match incoming {
            Ok(Some((docker, file))) => {
                let prepared = run.bounded(async || Box::pin(prepare(&mut progress, &docker, &file)).await).await;
                prepared.map(|preserved| Some((docker, file, preserved)))
            }
            Ok(None) => Ok(None),
            Err(error) => Err(error),
        };
        let resume = async |paused: &Resume| {
            replacement::resume(&peers, &paused.writers, &blocked, claim).await?;
            releasing(paused.reservation).await
        };
        match prepared {
            Ok(Some((docker, file, preserved))) => {
                if let Some(archive) = preserved {
                    progress.phase = Phase::Replacing(Box::new(archive));
                    record(&progress).await?;
                }
                claim.admit().await?;
                run.bounded(async || self.destination(run, archives, state, &docker).await?.extract(&file, self.bucket.as_ref()).await).await?;
                progress.phase = Phase::Resuming;
                record(&progress).await?;
            }
            Ok(None) => (),
            Err(error) if progress.phase.revisable() => return Err(error),
            Err(error) => {
                progress.phase = Phase::Aborting;
                let cleanup = async {
                    record(&progress).await?;
                    resume(&progress).await?;
                    claim
                        .update(|next| {
                            [&address, &activation].into_iter().for_each(|key| {
                                if let Some(held) = next.records.get_mut(key) {
                                    held.reject(error.to_string());
                                }
                            });
                            Ok(())
                        })
                        .await
                };
                let cleaned = cleanup.await;
                return DeploymentError::cleaned(Err(error), cleaned);
            }
        }
        run.bounded(async || {
            resume(&progress).await?;
            OptionFuture::from(writers.map(async |_| lost_machine::recovered(claim, repository, &BTreeSet::new(), &[owner.clone()].into()).await)).await.transpose().map(drop)
        })
        .await?;
        let output = Outputs::default().with("archive", &self.archive.id)?.with("formerArchive", &self.id)?;
        claim.record(&address, |held| held.complete(output)).await?;
        Ok(claim)
    }

    fn address(&self) -> Result<Address, DeploymentError> { Ok(Address::from(Segment::Backup).child(Segment::Snapshot(Name::try_new(format!("restore-{}", self.id))?)).child(Segment::Backup)) }

    fn revises(&self, former: &Self) -> bool {
        let copies = match (self.intervening_archives.as_slice(), former.intervening_archives.as_slice()) {
            ([], []) => self.keep_until >= former.keep_until,
            ([history @ .., next], prior) if history == prior =>
                self.keep_until == former.keep_until
                    && self.bucket != former.bucket
                    && next.id != self.id
                    && prior.iter().all(|copy| copy.id != next.id)
                    && next.keep_until >= former.preservation().keep_until,
            ([history @ .., next], [prior @ .., previous]) => self.keep_until == former.keep_until && history == prior && next.id == previous.id && next.keep_until >= previous.keep_until,
            _ => false,
        };
        copies
            && self.id == former.id
            && self.backend == former.backend
            && self.environment == former.environment
            && self.store == former.store
            && self.target == former.target
            && self.machine == former.machine
            && self.recovery == former.recovery
            && self.volume == former.volume
            && self.archive == former.archive
            && self.bucket.is_some() == former.bucket.is_some()
    }

    fn activation_address(&self) -> Result<Address, DeploymentError> { Ok(self.address()?.child(Segment::Runtime).child(Segment::Backup)) }

    fn unfinished(&self) -> DeploymentError { refused(self.target.owner(), format!("restore {} is unfinished. Repeat the restore or apply its saved plan", self.id)) }
}

fn resolve<'state>(archives: &Archives<'_>, state: &'state Snapshot, owner: &Address) -> Result<(Data, &'state Name), DeploymentError> {
    let resources = placement(archives.operator.document, archives.named, &state.native())?.resources;
    let volumes = resources.volumes.iter().map(|volume| Address::from(&volume.id));
    let data = super::subjects(&resources.instances, volumes).find(|data| data.owner() == owner).ok_or_else(|| refused(owner, "choose a declared volume or self-hosted bucket"))?;
    data.covered(state).ok_or_else(|| refused(owner, "another resource owns its data or archive history"))?;
    let unapplied = || refused(owner, "apply its current placement before restoring its data");
    let machine = data.machine(state).ok_or_else(unapplied)?;
    let candidates = match &data {
        Data::Bucket { writable: false, .. } => return Err(refused(owner, "it is an existing bucket. Adopt it before restoring data to it")),
        Data::Bucket { instance, name, .. } => {
            let server = resources.instances.iter().find(|server| server.name() == instance).ok_or_else(unapplied)?;
            let engine = state.services.stored(instance)?.ownership()?.engine;
            (state.services.home(owner) == Some((instance, name.as_str())) && server.placed.engine() == Some(engine)).ok_or_else(unapplied)?;
            server.placed.machine().ok_or_else(unapplied)?
        }
        Data::Volume(_) => {
            let volume = resources.volumes.iter().find(|volume| Address::from(&volume.id) == *owner).ok_or_else(unapplied)?;
            let (_, retained) = state.volumes.named(owner)?.ok_or_else(unapplied)?;
            (volume.disk.as_ref() == retained.backing.as_ref().map(|backing| &backing.disk)).ok_or_else(unapplied)?;
            &volume.on
        }
    };
    candidates.machines.iter().any(|allowed| allowed.name() == machine).then_some((data, machine)).ok_or_else(unapplied)
}

// --- [RESERVATIONS]

fn request<T: DeserializeOwned>(state: &Snapshot, tail: &[Segment]) -> Result<Option<(DataRestoration, T)>, DeploymentError> {
    let open = state.records.iter().find_map(|(address, record)| match address.segments() {
        [Segment::Backup, Segment::Snapshot(_), Segment::Backup, rest @ ..] if rest == tail => record.open(),
        _ => None,
    });
    open.map(|open| {
        let plan = serde_path_to_error::deserialize(&open.work)?;
        let receipt = serde_path_to_error::deserialize(open.receipt.as_ref().unwrap_or(&Value::Null))?;
        Ok((plan, receipt))
    })
    .transpose()
}

fn pending(state: &Snapshot) -> Result<Option<(DataRestoration, Resume)>, DeploymentError> { request(state, &[]) }

fn activating(state: &Snapshot) -> Result<Option<(DataRestoration, BTreeSet<Address>)>, DeploymentError> { request(state, &[Segment::Runtime, Segment::Backup]) }

fn unfinished(state: &Snapshot) -> Result<Option<(DataRestoration, Option<Resume>)>, DeploymentError> {
    match pending(state)? {
        Some((plan, progress)) => Ok(Some((plan, Some(progress)))),
        None => Ok(activating(state)?.map(|(plan, _)| (plan, None))),
    }
}

pub(crate) fn ensure_idle(state: &Snapshot) -> Result<(), DeploymentError> { unfinished(state)?.map_or(Ok(()), |(plan, _)| Err(plan.unfinished())) }

pub(in crate::continuity) fn reservation(state: &Snapshot) -> Result<Option<Uuid>, DeploymentError> { Ok(pending(state)?.map(|(_, progress)| progress.reservation)) }

pub(in crate::continuity) fn reserved(state: &Snapshot, owner: &Address, id: Uuid, version: Option<&str>) -> Result<bool, DeploymentError> {
    let waiting = unfinished(state)?.map(|(plan, _)| plan);
    Ok(waiting.into_iter().chain(service_restore::resources(state)?).any(|plan| {
        let source = plan.archive.id == id && (plan.archive.version.is_none() || version.is_none() || plan.archive.version.as_deref() == version);
        plan.owner() == owner && (plan.id == id || source || plan.intervening_archives.iter().any(|copy| copy.id == id))
    }))
}

pub(crate) fn affected(state: &Snapshot) -> Result<BTreeSet<Address>, DeploymentError> { Ok(unfinished(state)?.into_iter().map(|(plan, _)| plan.owner().clone()).collect()) }

// --- [ARCHIVES]

pub(crate) fn former_until(archive: &Archive) -> Option<Timestamp> { Some(archive.read_description::<Former>().ok()?.retain_until) }

pub(in crate::continuity) async fn latest(repository: &Repository, subject: &Subject) -> Result<Option<Archive>, DeploymentError> {
    Ok(repository.latest_matching(subject, |archive| former_until(archive).is_none()).await?)
}

pub(super) async fn select(repository: &Repository, state: &Snapshot, owner: &Address, selected: ArchiveId) -> Result<Archive, DeploymentError> {
    let subject = super::subject(&super::archived_owner(state, owner));
    let missing = || refused(owner, "has no retained archive");
    match selected {
        ArchiveId::Latest => latest(repository, &subject).await?.ok_or_else(missing),
        archive @ ArchiveId::Exact { .. } => archive.find(repository, subject, missing).await,
    }
}

pub(in crate::continuity) fn contents(owner: &Address, held: &Archive) -> Result<(), DeploymentError> {
    let contents = held.read_description::<Former>().map(|former| former.contents).or_else(|_| held.read_description::<Contents>())?;
    matches!((owner.kind(), contents), (Kind::Volume, Contents::Volume) | (Kind::Bucket, Contents::Bucket(_))).ok_or_else(|| refused(owner, "the archive holds another kind of resource"))
}

pub(super) async fn open(repository: &Repository, data: &Data, held: &Archive) -> Result<NamedTempFile, DeploymentError> {
    contents(data.owner(), held)?;
    let file = NamedTempFile::new()?;
    repository.open(held, file.reopen()?).await?;
    Ok(file)
}
