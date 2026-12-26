use std::collections::{BTreeMap, BTreeSet};

use futures::{
    StreamExt, TryStreamExt,
    future::{OptionFuture, join},
    stream,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_with::serde_as;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::machine::Reach;
use zirbana::names::Name;
use zirbana::project::{Document, Rename, Renames};
use zirbana::provider::Store;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana_accounts::Recorded;
use zirbana_backup::{Archive, Repository, RepositoryError, Subject};
use zirbana_placement::catalog::interface;
use zirbana_provisioning::execution::Outputs;
use zirbana_provisioning::graph::Action;

use super::{Database, Source, data, databases, service_restore};
use crate::DeploymentError;
use crate::host::{Host, Run};
use crate::machines::servers;
use crate::operator::Operator;
use crate::plan::placement;
use crate::requests::{Phase, Progress};
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Lost {
    previous: Recorded,
    store: Option<Store>,
    #[serde_as(as = "Vec<(_, _)>")]
    databases: BTreeMap<Database, PinnedArchive>,
    resources: BTreeMap<Address, PinnedArchive>,
}

impl Lost {
    pub(crate) fn renamed(self, renames: &Renames) -> Result<Self, zirbana_state::StateFailure> {
        let resources = crate::state::renames::remap(self.resources, |owner, pin| Ok((owner.renamed(renames), pin.renamed(renames))))?;
        Ok(Self { databases: self.databases.renamed(renames), resources, ..self })
    }
}

#[derive(Default)]
pub(super) struct Pins {
    pub(super) databases: BTreeMap<Database, PinnedArchive>,
    pub(super) resources: BTreeMap<Address, PinnedArchive>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct PinnedArchive {
    subject: Subject,
    pub(super) id: Uuid,
    pub(super) version: Option<String>,
    digest: String,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(super) owners: BTreeSet<Address>,
}

impl Rename for PinnedArchive {
    fn renamed(self, renames: &Renames) -> Self { Self { owners: self.owners.renamed(renames), ..self } }
}

impl PinnedArchive {
    fn new(archive: Archive, owners: BTreeSet<Address>) -> Self { Self { subject: archive.subject, id: archive.id, version: archive.version, digest: archive.sha256, owners } }

    pub(super) async fn open(&self, repository: &Repository) -> Result<Archive, DeploymentError> {
        let found = repository.find_version(&self.subject, self.id, self.version.as_deref()).await?;
        let archive = found.ok_or_else(|| RepositoryError::Missing { subject: self.subject.clone(), id: self.id })?;
        ((&archive.sha256, &archive.version) == (&self.digest, &self.version)).then_some(archive).ok_or_else(|| refused(self.id, "the archive changed since the machine was replaced"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Lost {
    const fn empty(&self) -> bool { self.databases.is_empty() && self.resources.is_empty() }

    fn points(&self) -> impl Iterator<Item = &PinnedArchive> { self.databases.values().chain(self.resources.values()) }

    fn require_store(&self, named: &Environment) -> Result<(), DeploymentError> {
        (self.empty() || self.store.as_ref() == named.backup.as_ref().map(|policy| &policy.store)).ok_or_else(|| refused(&named.id, "restore from the archive store used to replace its machine"))
    }

    async fn select(&mut self, run: &Run, repository: &Repository, state: &Snapshot, databases: BTreeMap<Database, BTreeSet<Address>>, resources: BTreeSet<Address>) -> Result<(), DeploymentError> {
        let missing = |subject: &Subject| refused(subject, "has no retained archive for replacement of its lost machine");
        let reading = stream::iter(databases).map(async |(database, owners)| {
            let subject = database.subject();
            let found = repository.latest(&subject).await?.ok_or_else(|| missing(&subject))?;
            found.read_description::<Source>()?.portable()?;
            Ok::<_, DeploymentError>((database, PinnedArchive::new(found, owners)))
        });
        let copying = stream::iter(resources).map(async |owner| {
            let subject = data::subject(&data::archived_owner(state, &owner));
            let found = data::latest(repository, &subject).await?.ok_or_else(|| missing(&subject))?;
            Ok::<_, DeploymentError>((owner, PinnedArchive::new(found, BTreeSet::new())))
        });
        let (selected, data) = join(reading.buffered(run.parallel.get()).try_collect::<Vec<_>>(), copying.buffered(run.parallel.get()).try_collect::<Vec<_>>()).await;
        let (selected, data) = crate::errors::both(selected, data)?;
        self.databases.extend(selected);
        self.resources.extend(data);
        Ok(())
    }
}

fn sources(
    document: &Document,
    named: &Environment,
    state: &Snapshot,
    machine: &Name,
    owners: &BTreeMap<&Name, &Address>,
) -> Result<(BTreeMap<Database, BTreeSet<Address>>, BTreeSet<Address>), DeploymentError> {
    let instances = placement(document, named, &state.native())?.resources.instances;
    let shares = owners
        .keys()
        .filter_map(|name| state.services.instances.get(*name)?.ownership.as_ref())
        .filter(|held| interface(held.category).keeps_data)
        .flat_map(|held| held.shares.values())
        .collect::<BTreeSet<_>>();
    let declared = databases(&instances).filter(|(database, share)| owners.contains_key(&database.instance) && shares.contains(&share.owner) && !share.is_read());
    let groups = zirbana::errors::grouped::<_, _, BTreeSet<_>>(declared.map(|(database, share)| (database, [share.owner.clone()])));
    let covered = owners.values().copied().collect::<BTreeSet<_>>();
    let unassigned = state
        .volumes
        .0
        .iter()
        .filter_map(|(point, held)| {
            let replica = &point.replica;
            (replica.machine.as_ref() == Some(machine) && held.backing.is_none() && !covered.contains(&replica.owner)).then_some(&replica.owner)
        })
        .collect::<BTreeSet<_>>();
    let subjects = data::subjects(&instances, named.volumes.iter().map(|volume| (&volume.id).into())).filter(|data| data.covered(state));
    let resources = subjects
        .filter(|data| match data {
            data::Data::Volume(owner) => unassigned.contains(owner),
            data::Data::Bucket { owner, instance, writable, .. } => *writable && owners.contains_key(instance) && shares.contains(owner),
        })
        .map(|data| data.owner().clone())
        .collect::<BTreeSet<_>>();
    let represented = groups.values().flatten().chain(&resources).collect::<BTreeSet<_>>();
    DeploymentError::all(
        unassigned.into_iter().chain(shares).filter(|owner| !represented.contains(owner)).map(|owner| refused(owner, "its data on the lost machine has no current, writable archive subject")),
    )?;
    Ok((groups, resources))
}

pub(crate) async fn prepare(run: &Run, document: &Document, environment: &Name, host: &Host, machine: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host).access(run).await?;
    let declared = named
        .machines
        .iter()
        .find(|held| held.id == *machine)
        .filter(|held| matches!((&held.origin, held.reach()), (Origin::Create, Reach::Created(_))))
        .ok_or_else(|| refused(machine, "can replace a supplier machine only when its definition can order a replacement"))?;
    let scope = zirbana_state::Scope::everything();
    operator
        .claimed(run, scope, format_args!("recover {environment} {machine}"), async |claim| {
            let state = claim.state();
            crate::rotation::ensure_idle(&state, environment)?;
            service_restore::ensure_idle(&state)?;
            data::ensure_idle(&state)?;
            let machine_address = Address::from(machine);
            let recorded = address(machine.name());
            let held = state.held(&machine_address)?;
            let record = state.record(&recorded);
            let underway = record.and_then(|record| record.standing.as_ref());
            if underway.is_some() && held.is_none() {
                return Ok(());
            }
            let held = held.filter(|held| held.owner.is_some()).ok_or_else(|| refused(machine, "has no recorded supplier machine that the environment owns"))?;
            let account = operator.accounts.compute(&declared.capacity, None).await?;
            if servers::standing(account.machines(), &held).await?.is_some() {
                return underway.map(|_| ()).ok_or_else(|| refused(machine, "its recorded server still exists at the supplier"));
            }
            if state.record(&machine_address).is_some_and(|allocation| allocation.open().is_some() || !allocation.left.is_empty()) {
                return Err(refused(machine, "resolve its unfinished supplier operations before replacing it"));
            }
            let owners = state
                .services
                .instances
                .keys()
                .filter_map(|name| {
                    let (point, volume) = state.service_volume(name)?;
                    (point.replica.machine.as_ref() == Some(machine.name()) && volume.backing.is_none()).then_some((name, &point.replica.owner))
                })
                .collect::<BTreeMap<_, _>>();
            let pending = record.and_then(|record| record.open());
            let mut losses = match pending.or(underway) {
                Some(request) => serde_path_to_error::deserialize::<_, Lost>(&request.work)?,
                None => Lost { previous: held.clone(), store: None, databases: BTreeMap::new(), resources: BTreeMap::new() },
            };
            losses.require_store(named)?;
            (pending.is_none() || held == losses.previous).ok_or_else(|| refused(machine, "its supplier identity changed during recovery"))?;
            losses.previous = held;
            let (mut databases, mut resources) = sources(document, named, &state, machine.name(), &owners)?;
            databases.retain(|database, _| !losses.databases.contains_key(database));
            resources.retain(|owner| !losses.resources.contains_key(owner));
            let select = !databases.is_empty() || !resources.is_empty();
            if select && pending.is_some() {
                return Err(refused(machine, "the data requiring recovery changed while its archive reservations were pending"));
            }
            let selecting = (select || !losses.empty()).then_some(async {
                let policy = named.backup.as_ref().ok_or_else(|| refused(machine, "its lost data needs an archive destination"))?;
                let repository = super::repository(&document.backend, environment, &policy.store, &operator.accounts).await?;
                losses.store = Some(policy.store.clone());
                losses.select(run, &repository, &state, databases, resources).await?;
                Ok::<_, DeploymentError>(repository)
            });
            let repository = OptionFuture::from(selecting).await.transpose()?;
            let mut recovery = record.cloned().unwrap_or_default();
            let request = recovery.intend(&recorded, Action::Run, serde_json::to_value(&losses)?, Value::Null, None)?;
            if let Some(repository) = &repository {
                let reserving = stream::iter(losses.points()).map(async |point| {
                    let archive = point.open(repository).await?;
                    claim.admit().await?;
                    repository.reserve_subject(&point.subject, request).await?;
                    repository.reserve(&archive, request).await?;
                    Ok::<_, DeploymentError>(())
                });
                let failures = reserving.buffer_unordered(run.parallel.get()).filter_map(async |result| result.err()).collect::<Vec<_>>().await;
                if let Err(error) = DeploymentError::all(failures) {
                    let releasing = async {
                        let released = stream::iter(losses.points()).map(|point| repository.release(&point.subject, request));
                        DeploymentError::all(released.buffer_unordered(run.parallel.get()).filter_map(async |result| result.err().map(DeploymentError::from)).collect::<Vec<_>>().await)
                    };
                    let cleaned = OptionFuture::from(pending.is_none().then_some(releasing)).await.transpose().map(drop);
                    return DeploymentError::cleaned(Err(error), cleaned);
                }
            }
            claim.record(&recorded, |entry| *entry = recovery).await?;
            if let Some(repository) = &repository
                && let Some(previous) = underway
            {
                for point in serde_path_to_error::deserialize::<_, Lost>(&previous.work)?.points() {
                    claim.admit().await?;
                    repository.release(&point.subject, previous.id).await?;
                }
            }
            claim
                .update(|next| {
                    next.volumes.0.retain(|point, volume| point.replica.machine.as_ref() != Some(machine.name()) || volume.backing.is_some());
                    next.hosts.remove(machine.name());
                    next.records.retain(|address, _| !machine_address.contains(address));
                    next.services.instances.iter_mut().filter(|(name, _)| owners.contains_key(*name)).for_each(|(_, instance)| {
                        instance.system_identifier = None;
                        instance.postgres = None;
                        instance.volume = None;
                    });
                    next.records.entry(recorded).or_default().complete(Outputs::default());
                    Ok::<_, DeploymentError>(())
                })
                .await?;
            run.progressed(Progress::Change { address: machine_address, phase: Phase::Completed });
            Ok(())
        })
        .await
}

fn refused(subject: impl core::fmt::Display, reason: impl Into<String>) -> DeploymentError { DeploymentError::Destination { name: subject.to_string(), reason: reason.into() } }

fn address(machine: &Name) -> Address { Address::from(Segment::Backup).child(Segment::Machine(machine.clone())) }

fn lost(state: &Snapshot) -> impl Iterator<Item = Result<(&Address, Uuid, Lost), DeploymentError>> {
    state.records.iter().filter_map(|(address, held)| {
        let [Segment::Backup, Segment::Machine(_)] = address.segments() else { return None };
        let active = held.open().or(held.standing.as_ref())?;
        Some(serde_path_to_error::deserialize(&active.work).map(|losses| (address, active.id, losses)).map_err(DeploymentError::from))
    })
}

pub(crate) fn ready(state: &Snapshot, named: &Environment) -> Result<(), DeploymentError> {
    lost(state).try_for_each(|entry| {
        let (address, _, losses) = entry?;
        match address.segments() {
            [_, machine] if state.record(address).is_some_and(|record| record.open().is_some()) =>
                Err(refused(address, format!("finish reserving its archives with `apply {} --recover-machine {machine}`", named.id.name()))),
            _ => losses.require_store(named),
        }
    })
}

pub(crate) fn completed(state: &mut Snapshot) -> Result<(), DeploymentError> {
    let mut completed = Vec::new();
    for lost in lost(state) {
        let (address, _, losses) = lost?;
        if losses.empty()
            && let [Segment::Backup, machine @ Segment::Machine(_)] = address.segments()
            && state.held(&machine.clone().into())?.is_some_and(|current| current != losses.previous)
        {
            completed.push(address.clone());
        }
    }
    completed.iter().for_each(|address| {
        state.records.remove(address);
    });
    Ok(())
}

pub(super) fn pins(state: &Snapshot) -> Result<Pins, DeploymentError> {
    let mut pins = Pins::default();
    for losses in lost(state) {
        let (_, _, losses) = losses?;
        pins.databases.extend(losses.databases);
        pins.resources.extend(losses.resources);
    }
    Ok(pins)
}

pub(super) fn reservations(state: &Snapshot) -> Result<BTreeSet<Uuid>, DeploymentError> { lost(state).map(|entry| entry.map(|(_, request, _)| request)).collect() }

pub(crate) fn databases_awaiting(state: &Snapshot) -> Result<BTreeSet<Database>, DeploymentError> {
    let databases = pins(state)?.databases;
    let logins = databases
        .values()
        .flat_map(|pin| &pin.owners)
        .filter(|owner| owner.kind() == Kind::Database)
        .filter_map(|owner| state.services.home(owner))
        .map(|(instance, name)| Database { instance: instance.clone(), name: name.to_owned() });
    Ok(databases.keys().cloned().chain(logins).collect())
}

pub(super) fn resource_archive(state: &Snapshot, resource: &Address) -> Result<Option<PinnedArchive>, DeploymentError> { Ok(pins(state)?.resources.remove(resource)) }

pub(crate) fn awaiting(state: &Snapshot) -> Result<BTreeSet<Address>, DeploymentError> {
    let Pins { databases, resources } = pins(state)?;
    Ok(resources.into_keys().chain(databases.into_values().flat_map(|pin| pin.owners)).collect())
}

pub(super) async fn recovered(claim: &Claim, repository: &Repository, databases: &BTreeSet<Database>, resources: &BTreeSet<Address>) -> Result<(), DeploymentError> {
    let state = claim.state();
    let mut remaining = BTreeMap::new();
    for lost in lost(&state) {
        let (address, request, mut held) = lost?;
        let restored = held.databases.extract_if(.., |database, _| databases.contains(database)).map(|(_, point)| point);
        let data = held.resources.extract_if(.., |owner, _| resources.contains(owner)).map(|(_, point)| point);
        let points = restored.chain(data).collect::<Vec<_>>();
        if !points.is_empty() {
            if state.record(address).is_some_and(|record| record.open().is_some()) {
                return Err(refused(address, "finish replacing the lost machine before restoring its data"));
            }
            for point in points {
                claim.admit().await?;
                repository.release(&point.subject, request).await?;
            }
            remaining.insert(address.clone(), held);
        }
    }
    claim
        .update(|next| {
            for (address, held) in remaining {
                if held.empty() {
                    next.records.remove(&address);
                } else if let Some(current) = next.records.get_mut(&address).and_then(|record| record.standing.as_mut()) {
                    current.work = serde_json::to_value(held)?;
                }
            }
            Ok(())
        })
        .await
}
