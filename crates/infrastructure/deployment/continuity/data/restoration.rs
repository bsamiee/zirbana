use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use futures::{
    StreamExt, TryStreamExt,
    future::{OptionFuture, join},
    stream,
};
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tempfile::NamedTempFile;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::{Document, Rename, Renames};
use zirbana::provider::Store;
use zirbana::reference::{Address, Kind, Segment};
use zirbana_backup::{Archive, Capture, Repository, RepositoryError, Subject};
use zirbana_object_storage::{BucketError, BucketRestore};
use zirbana_provisioning::execution::Outputs;
use zirbana_provisioning::graph::Action;

use super::{Contents, Data, Source, bucket_error, refused};
use crate::DeploymentError;
use crate::continuity::{Archives, lock_end, lost_machine, replacement, service_restore};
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
    volume: Option<Retained>,
    subject: Subject,
    archive: Uuid,
    version: Option<String>,
    digest: String,
    #[schemars(with = "String")]
    captured: Timestamp,
    #[schemars(with = "String")]
    keep_until: Timestamp,
    bucket: Option<BucketRestore>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    intervening_archives: Vec<Uuid>,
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

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Phase {
    Pausing,
    Preserving,
    Replacing,
    Resuming,
    Aborting,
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
        writeln!(out, "Restore {} on {} from archive {}, captured {}", self.target.owner(), self.machine, super::super::archive_id(self.archive, self.version.as_deref()), self.captured)?;
        match &self.bucket {
            Some(plan) => write!(out, "{plan}")?,
            None => writeln!(out, "Replace the contents of volume {}", self.volume.as_ref().map_or("", |volume| volume.volume.as_str()))?,
        }
        match self.intervening_archives.last() {
            None => writeln!(out, "Pause writers and archive the former contents as {} until {}", self.id, self.keep_until),
            Some(id) => writeln!(out, "Keep writers paused and archive intervening changes as {id}. Former data remains in {}", self.id),
        }
    }
}

impl fmt::Display for DataRestored {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Restored {} from {}. Former data is in archive {}, kept until {}", self.restoration.target.owner(), self.restoration.archive, self.former_archive, self.restoration.keep_until)?;
        self.restoration.intervening_archives.iter().try_for_each(|id| writeln!(out, "Intervening changes are in archive {id}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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
        let pending = match pending(&state)? {
            Some((plan, progress)) => Some((plan, progress.phase)),
            None => activating(&state)?.map(|(plan, _)| (plan, Phase::Resuming)),
        };
        match pending {
            Some((plan, phase)) if plan.target.owner() == owner && selected.matches(plan.archive, plan.version.as_deref()) => match phase {
                Phase::Preserving | Phase::Replacing => plan.reconsider(run, &archives, &state, Some(phase), keep_until).await,
                _ => Ok(plan),
            },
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
    pins: &BTreeMap<Address, lost_machine::PinnedArchive>,
) -> Result<Vec<DataRestoration>, DeploymentError> {
    stream::iter(pins).map(async |(owner, pin)| plan_resource(run, archives, state, owner, ArchiveId::Latest, Some(keep_until), Some(pin)).await).buffered(run.parallel.get()).try_collect().await
}

pub(in crate::continuity) async fn reconsider(run: &Run, archives: &Archives<'_>, state: &Snapshot, plans: &mut [DataRestoration], keep_until: Option<Timestamp>) -> Result<(), DeploymentError> {
    let pending = pending(state)?;
    for plan in plans {
        let phase = pending.as_ref().filter(|(held, _)| held.id == plan.id).map(|(_, progress)| progress.phase);
        if phase != Some(Phase::Resuming) && state.record(&plan.address()?).is_none_or(|record| record.standing.is_none()) {
            *plan = plan.reconsider(run, archives, state, phase, keep_until).await?;
        }
    }
    Ok(())
}

pub(in crate::continuity) fn revises(updated: &[DataRestoration], prior: &[DataRestoration]) -> bool {
    updated.len() == prior.len() && updated.iter().zip(prior).all(|(next, held)| next == held || next.revises(held))
}

async fn plan_resource(
    run: &Run,
    archives: &Archives<'_>,
    state: &Snapshot,
    owner: &Address,
    selected: ArchiveId,
    keep_until: Option<Timestamp>,
    pin: Option<&lost_machine::PinnedArchive>,
) -> Result<DataRestoration, DeploymentError> {
    let (operator, named) = (&archives.operator, archives.named);
    let target = resolve(archives, state, owner)?;
    let machine = target.machine(state).ok_or_else(|| refused(owner, "apply the resource before restoring its data"))?.clone();
    let now = Timestamp::now();
    let duration = archives.policy.schedule.map(|policy| policy.keep);
    let keep_until =
        keep_until.or_else(|| duration.map(lock_end)).filter(|until| *until > now).ok_or_else(|| refused(owner, "state a future time with --keep-until, or declare a backup schedule with keep"))?;
    let repository = archives.repository().await?;
    crate::continuity::check_lock(repository, archives.policy).await?;
    let held = match pin.filter(|pin| selected.matches(pin.id, pin.version.as_deref())) {
        Some(pin) => pin.open(repository).await?,
        None => select(repository, state, owner, selected).await?,
    };
    let (docker, opened) = join(operator.docker(Some(&machine), state), open(repository, &target, &held)).await;
    let (docker, (_, file)) = crate::errors::both(docker, opened)?;
    let (volume, bucket) = match target.open(run, &docker, &operator.project, state).await? {
        Source::Volume { identity, .. } => (Some(identity), None),
        source @ Source::Bucket { .. } => (None, source.bucket_plan(&file).await?),
    };
    Ok(DataRestoration {
        id: Uuid::now_v7(),
        backend: operator.document.backend.clone(),
        environment: named.id.name().clone(),
        store: archives.store.clone().into(),
        target,
        machine,
        volume,
        subject: held.subject,
        archive: held.id,
        version: held.version,
        digest: held.sha256,
        captured: held.captured,
        keep_until,
        bucket,
        intervening_archives: Vec::new(),
    })
}

impl DataRestoration {
    pub(crate) const fn owner(&self) -> &Address { self.target.owner() }

    pub(crate) const fn machine(&self) -> &Name { &self.machine }

    pub(crate) const fn former_archive(&self) -> Uuid { self.id }

    pub(in crate::continuity) async fn source(&self, repository: &Repository) -> Result<Archive, DeploymentError> {
        let held = repository.find_version(&self.subject, self.archive, self.version.as_deref()).await?.ok_or_else(|| RepositoryError::Missing { subject: self.subject.clone(), id: self.archive })?;
        ((&held.sha256, held.captured, &held.version) == (&self.digest, self.captured, &self.version)).then_some(held).ok_or_else(|| refused(self.owner(), "the reviewed archive changed"))
    }

    pub(in crate::continuity) async fn reserve(&self, repository: &Repository, request: Uuid) -> Result<(), DeploymentError> {
        repository.reserve_subject(&self.subject, request).await?;
        Ok(repository.reserve(&self.source(repository).await?, request).await?)
    }

    pub(in crate::continuity) async fn release(&self, repository: &Repository, request: Uuid) -> Result<(), DeploymentError> { Ok(repository.release(&self.subject, request).await?) }

    async fn incoming(&self, repository: &Repository) -> Result<NamedTempFile, DeploymentError> { open(repository, &self.target, &self.source(repository).await?).await.map(|(_, file)| file) }

    async fn reconsider(&self, run: &Run, archives: &Archives<'_>, state: &Snapshot, phase: Option<Phase>, keep_until: Option<Timestamp>) -> Result<Self, DeploymentError> {
        let operator = &archives.operator;
        let repository = archives.repository().await?;
        let replacing = phase == Some(Phase::Replacing);
        let id = self.intervening_archives.last().copied().unwrap_or(self.id);
        let preserved = phase.is_some() && repository.find(&self.subject, id).await?.is_some();
        let mut revised = self.clone();
        if !preserved && self.keep_until <= Timestamp::now() {
            revised.keep_until = keep_until
                .or_else(|| archives.policy.schedule.map(|policy| lock_end(policy.keep)))
                .filter(|until| *until > Timestamp::now())
                .ok_or_else(|| refused(self.owner(), "give a future --keep-until for the former contents"))?;
        }
        let Some(reviewed) = &self.bucket else { return Ok(revised) };
        let (docker, file) = join(operator.docker(Some(&self.machine), state), self.incoming(repository)).await;
        let (docker, file) = crate::errors::both(docker, file)?;
        let bucket = self.target.open(run, &docker, &operator.project, state).await?.bucket_plan(&file).await?;
        let covered = match bucket.as_ref() {
            Some(remaining) if replacing => match reviewed.covers(remaining) {
                Ok(()) => true,
                Err(BucketError::Changed(_)) => false,
                Err(error) => return Err(bucket_error(error)),
            },
            _ => bucket == self.bucket,
        };
        if !covered {
            revised.bucket = bucket;
            if preserved {
                revised.intervening_archives.push(Uuid::now_v7());
            }
        }
        Ok(revised)
    }

    pub(crate) async fn apply(self, run: &Run, document: &Document, host: &Host) -> Result<DataRestored, DeploymentError> {
        let archives = Archives::open(run, document, &self.environment, host).await?;
        let owner = self.target.owner();
        (self.backend == document.backend && self.store == archives.store.clone().into())
            .then_some(())
            .ok_or_else(|| refused(owner, "the backup store changed after review. Plan the restore again"))?;
        archives
            .operator
            .reviewed(run, zirbana_state::Scope::everything(), format_args!("backup restore {} {owner}", self.environment), async |review| {
                let state = review.state();
                crate::rotation::ensure_idle(&state, &self.environment)?;
                lost_machine::ready(&state, archives.named)?;
                service_restore::ensure_idle(&state)?;
                let activation = self.activation_address()?;
                let writers = match activating(&state)? {
                    Some((plan, writers)) if plan == self || self.revises(&plan) => Some(writers),
                    Some((plan, _)) => return Err(plan.unfinished()),
                    None if lost_machine::resource_archive(&state, owner)?.is_some() => {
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
                OptionFuture::from(starting).await.transpose()?;
                Ok(DataRestored { restoration: self.clone(), former_archive: self.id })
            })
            .await
    }

    pub(in crate::continuity) fn require_placement(&self, archives: &Archives<'_>, state: &Snapshot) -> Result<(), DeploymentError> {
        let owner = self.owner();
        let target = resolve(archives, state, owner)?;
        (target == self.target && target.machine(state) == Some(&self.machine) && super::subject(&super::archived_owner(state, owner)) == self.subject)
            .ok_or_else(|| refused(owner, "its placement or ownership changed after review"))
    }

    pub(in crate::continuity) async fn restore_in_claim<'held>(&self, run: &Run, archives: &Archives<'_>, state: &Snapshot, execution: Execution<'held>) -> Result<&'held Claim, DeploymentError> {
        let owner = self.target.owner();
        let address = self.address()?;
        let work = serde_json::to_value(self)?;
        let pending = pending(state)?;
        let starting = pending.is_none();
        let revising = match (pending.as_ref(), state.record(&address).and_then(|record| record.standing.as_ref())) {
            (_, Some(done)) if done.work == work =>
                return match execution {
                    Execution::Standalone { review, writers: None } => Ok(review.claim),
                    continuing => continuing.accept().await,
                },
            (_, Some(_)) => return Err(refused(owner, "a different restore already completed under this ID")),
            (Some((previous, progress)), None) if matches!(progress.phase, Phase::Replacing | Phase::Preserving) && self.revises(previous) => true,
            (Some((plan, _)), None) if plan != self => return Err(plan.unfinished()),
            (None, None) if self.keep_until <= Timestamp::now() || !self.intervening_archives.is_empty() => return Err(refused(owner, "the restore plan expired. Plan the restore again")),
            _ => false,
        };
        self.require_placement(archives, state)?;
        let operator = &archives.operator;
        let (claim, writers, parent) = match &execution {
            Execution::Standalone { review, writers } => (review.claim, *writers, None),
            Execution::Integrated { claim, parent } => (*claim, None, Some(*parent)),
        };
        let docker = claim.fenced(operator.docker(Some(&self.machine), state).await?);
        let source = self.target.open(run, &docker, &operator.project, state).await?;
        let current = match (&source, &self.volume) {
            (Source::Volume { identity, .. }, Some(volume)) => identity == volume,
            (Source::Bucket { .. }, None) => true,
            _ => false,
        };
        current.then_some(()).ok_or_else(|| refused(owner, "its volume changed after review"))?;
        let repository = archives.repository().await?;
        let standalone = parent.is_none();
        let phase = if standalone { Phase::Pausing } else { Phase::Preserving };
        let mut progress = pending.map_or_else(|| Resume { reservation: Uuid::now_v7(), writers: BTreeMap::new(), phase }, |(_, progress)| progress);
        if revising {
            progress.phase = Phase::Preserving;
        }
        let activation = self.activation_address()?;
        let opening = (!matches!(progress.phase, Phase::Aborting | Phase::Resuming)).then(|| {
            run.bounded(async || {
                crate::continuity::check_lock(repository, archives.policy).await?;
                self.incoming(repository).await
            })
        });
        let incoming = OptionFuture::from(opening).await.transpose()?;
        let same_bucket = async |file: &NamedTempFile| (source.bucket_plan(file).await? == self.bucket).ok_or_else(|| refused(owner, "the bucket changed after review. Plan the restore again"));
        if standalone
            && state.renaming()
            && let Some(file) = &incoming
            && progress.phase == Phase::Pausing
        {
            same_bucket(file).await?;
        }
        let record = async |resume: &Resume| {
            let receipt = serde_json::to_value(resume)?;
            let activating = writers.map(serde_json::to_value).transpose()?;
            claim
                .update(|next| {
                    if let Some(parent) = parent {
                        service_restore::accepted(next, parent, self)?;
                    }
                    let mut save = |key: &Address, action, evidence| {
                        let record = next.records.entry(key.clone()).or_default();
                        if revising && let Some(open) = record.latest.as_mut().filter(|request| request.action == action && request.outcome.is_none()) {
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
        let (peers, blocked) = match parent {
            None => {
                let dependencies = placement(operator.document, archives.named, &state.native())?.dependencies;
                let blocked = replacement::writers(state, &dependencies)?.into_keys().chain(writers.into_iter().flatten().cloned()).collect::<BTreeSet<_>>();
                let affected = replacement::Writers::for_data(state, &dependencies, &BTreeSet::from([owner.clone()]), [self.machine.clone()].into());
                let peers = replacement::runtime(operator, state, claim, run.parallel, &affected.machines).await?;
                if incoming.is_some() {
                    for (machine, active) in affected.participants(&peers, operator, state, run.parallel).await? {
                        progress.writers.entry(machine).or_default().extend(active);
                    }
                }
                (peers, blocked)
            }
            Some(_) => (BTreeMap::new(), BTreeSet::new()),
        };
        execution.accept().await?;
        OptionFuture::from((standalone && starting).then(async || match self.reserve(repository, progress.reservation).await {
            Ok(()) => Ok(()),
            Err(error) => DeploymentError::cleaned(Err(error), self.release(repository, progress.reservation).await),
        }))
        .await
        .transpose()?;
        let prepare = async |resume: &Resume, input: &NamedTempFile| {
            record(resume).await?;
            replacement::pause_writers(&peers, &resume.writers, claim).await?;
            same_bucket(input).await?;
            let id = self.intervening_archives.last().copied().unwrap_or(self.id);
            let former = repository.find(&self.subject, id).await?;
            let capturing = async {
                let (captured, contents, file) = source.capture().await?;
                claim.admit().await?;
                let retain_until = archives.policy.lock.map(|period| lock_end(period).max(self.keep_until));
                Ok::<_, DeploymentError>(
                    repository
                        .save(Capture { subject: &self.subject, id, captured, is_scheduled: false, description: &Former { contents, retain_until: self.keep_until }, file: file.path(), retain_until })
                        .await?,
                )
            };
            let preserved = match former {
                None => capturing.await?,
                Some(archive) if former_until(&archive) == Some(self.keep_until) => archive,
                Some(_) => return Err(refused(owner, "the destination for the former contents holds a different archive")),
            };
            Ok(repository.reserve(&preserved, resume.reservation).await?)
        };
        if matches!(progress.phase, Phase::Pausing | Phase::Preserving | Phase::Aborting) {
            let outcome = match &incoming {
                Some(file) => run.bounded(async || Box::pin(prepare(&progress, file)).await).await,
                None => Err(refused(owner, "resuming cleanup of the refused restore")),
            };
            if let Err(error) = outcome {
                if progress.phase == Phase::Preserving {
                    return Err(error);
                }
                progress.phase = Phase::Aborting;
                let cleanup = async {
                    record(&progress).await?;
                    replacement::resume(&peers, &progress.writers, &blocked, claim).await?;
                    self.release(repository, progress.reservation).await?;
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
            progress.phase = Phase::Replacing;
            record(&progress).await?;
        } else if progress.phase == Phase::Replacing {
            record(&progress).await?;
            replacement::pause_writers(&peers, &progress.writers, claim).await?;
        }
        if let Some(file) = &incoming
            && progress.phase == Phase::Replacing
        {
            claim.admit().await?;
            run.bounded(async || source.extract(file, self.bucket.as_ref()).await).await?;
            progress.phase = Phase::Resuming;
            record(&progress).await?;
        }
        replacement::resume(&peers, &progress.writers, &blocked, claim).await?;
        self.release(repository, progress.reservation).await?;
        OptionFuture::from(writers.map(async |_| lost_machine::recovered(claim, repository, &BTreeSet::new(), &[owner.clone()].into()).await)).await.transpose()?;
        let output = Outputs::default().with("archive", &self.archive)?.with("formerArchive", &self.id)?;
        claim.record(&address, |held| held.complete(output)).await?;
        Ok(claim)
    }

    fn address(&self) -> Result<Address, DeploymentError> { Ok(Address::from(Segment::Backup).child(Segment::Snapshot(Name::try_new(format!("restore-{}", self.id))?)).child(Segment::Backup)) }

    fn revises(&self, former: &Self) -> bool {
        self != former
            && self.bucket.is_some() == former.bucket.is_some()
            && self.keep_until >= former.keep_until
            && self.intervening_archives.strip_prefix(former.intervening_archives.as_slice()).is_some_and(|extra| matches!(extra, [] | [_]))
            && *self == Self { keep_until: self.keep_until, bucket: self.bucket.clone(), intervening_archives: self.intervening_archives.clone(), ..former.clone() }
    }

    fn activation_address(&self) -> Result<Address, DeploymentError> { Ok(self.address()?.child(Segment::Runtime).child(Segment::Backup)) }

    fn unfinished(&self) -> DeploymentError { refused(self.target.owner(), format!("restore {} is unfinished. Repeat the restore or apply its saved plan", self.id)) }
}

fn resolve(archives: &Archives<'_>, state: &Snapshot, owner: &Address) -> Result<Data, DeploymentError> {
    let instances = placement(archives.operator.document, archives.named, &state.native())?.resources.instances;
    let target = super::subjects(&instances, archives.named.volumes.iter().map(|volume| (&volume.id).into())).find(|data| data.owner() == owner);
    match target {
        Some(data) if !data.covered(state) => Err(refused(owner, "another resource owns its data or archive history")),
        Some(Data::Bucket { writable: false, .. }) => Err(refused(owner, "it is an existing bucket. Adopt it before restoring data to it")),
        Some(target) => Ok(target),
        None => Err(refused(owner, "choose a declared volume or self-hosted bucket")),
    }
}

fn pending(state: &Snapshot) -> Result<Option<(DataRestoration, Resume)>, DeploymentError> {
    let open = state.records.iter().filter(|(address, _)| matches!(address.segments(), [Segment::Backup, Segment::Snapshot(_), Segment::Backup])).find_map(|(_, record)| record.open());
    open.map(|open| {
        let plan = serde_path_to_error::deserialize(&open.work)?;
        let progress = serde_path_to_error::deserialize(open.receipt.as_ref().unwrap_or(&Value::Null))?;
        Ok((plan, progress))
    })
    .transpose()
}

fn activating(state: &Snapshot) -> Result<Option<(DataRestoration, BTreeSet<Address>)>, DeploymentError> {
    let open = state
        .records
        .iter()
        .filter(|(address, _)| matches!(address.segments(), [Segment::Backup, Segment::Snapshot(_), Segment::Backup, Segment::Runtime, Segment::Backup]))
        .find_map(|(_, record)| record.open());
    open.map(|open| {
        let plan = serde_path_to_error::deserialize(&open.work)?;
        let writers = serde_path_to_error::deserialize(open.receipt.as_ref().unwrap_or(&Value::Null))?;
        Ok((plan, writers))
    })
    .transpose()
}

pub(crate) fn ensure_idle(state: &Snapshot) -> Result<(), DeploymentError> {
    pending(state)?.map(|(plan, _)| plan).or(activating(state)?.map(|(plan, _)| plan)).map_or(Ok(()), |plan| Err(plan.unfinished()))
}

pub(in crate::continuity) fn reservation(state: &Snapshot) -> Result<Option<Uuid>, DeploymentError> { Ok(pending(state)?.map(|(_, progress)| progress.reservation)) }

pub(in crate::continuity) fn reserved(state: &Snapshot, owner: &Address, id: Uuid, version: Option<&str>) -> Result<bool, DeploymentError> {
    let waiting = pending(state)?.map(|(plan, _)| plan);
    let activating = activating(state)?.map(|(plan, _)| plan);
    Ok(waiting.into_iter().chain(activating).chain(service_restore::resources(state)?).any(|plan| {
        plan.owner() == owner && (plan.id == id || plan.intervening_archives.contains(&id) || (plan.archive == id && version.is_none_or(|version| plan.version.as_deref() == Some(version))))
    }))
}

pub(crate) fn affected(state: &Snapshot) -> Result<BTreeSet<Address>, DeploymentError> {
    let pending = pending(state)?.map(|(plan, _)| plan.owner().clone());
    let active = activating(state)?.map(|(plan, _)| plan.owner().clone());
    Ok(pending.into_iter().chain(active).collect())
}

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

pub(super) async fn open(repository: &Repository, data: &Data, held: &Archive) -> Result<(Contents, NamedTempFile), DeploymentError> {
    let contents = held.read_description::<Former>().map(|former| former.contents).or_else(|_| held.read_description::<Contents>())?;
    matches!((data, contents), (Data::Volume(_), Contents::Volume) | (Data::Bucket { .. }, Contents::Bucket(_)))
        .then_some(())
        .ok_or_else(|| refused(data.owner(), "the archive holds another kind of resource"))?;
    let file = NamedTempFile::new()?;
    repository.open(held, file.reopen()?).await?;
    Ok((contents, file))
}
