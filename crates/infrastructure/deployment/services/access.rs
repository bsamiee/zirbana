use core::num::NonZero;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, FormerAddress, Id, Kind, Renames, Rewrite};
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::projects::Observation;
use zirbana_docker::{Docker, Project};
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_provisioning::outputs::Exposed;
use zirbana_valkey::container::Container;

use super::object_storage;
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::ownership::{Component, ServiceRole, WorkloadLabel, labelled};
use crate::machines::hosts::{self, Reached};
use crate::state::Snapshot;
use crate::state::record::{Credentials, Engine, Instance, Location, Member, MemberRecord, Ownership, ShareCredentials};
use crate::state::release::Replica;
use crate::state::renames::{archive_owners, conflict};
use crate::state::volumes::{AnonymousVolume, MountPoint, NamedVolume, VolumeEntry, VolumeSource, created};
use crate::state::work::Infrastructure;

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Serialize, Deserialize)]
pub(super) struct Access {
    owner: Address,
    ownership: Option<Box<Ownership>>,
    mount: Option<(Id<{ Kind::Volume }>, NamedVolume)>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    archives: BTreeMap<Address, FormerAddress>,
    member: Member,
    #[serde_as(serialize_as = "BTreeMap<_, Exposed>")]
    secrets: BTreeMap<Generated, SecretString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    administrator: Option<String>,
    #[serde(default, skip_serializing_if = "Credentials::is_empty")]
    credentials: Credentials,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    shares: BTreeMap<String, ShareCredentials>,
}

impl Access {
    pub(super) fn restore(self, instance: &mut Instance, location: Location) {
        fn fill<K: Ord, V>(held: &mut BTreeMap<K, V>, mut recovered: BTreeMap<K, V>) {
            recovered.append(held);
            *held = recovered;
        }

        let Self { ownership, member: Member { slot, .. }, secrets, administrator, credentials, shares, .. } = self;
        let server = instance.members.entry(location).or_default();
        server.slot = server.slot.take().or(slot);
        let held = &mut instance.credentials;
        held.administrator = held.administrator.take().or(administrator);
        held.replication = held.replication.take().or(credentials.replication);
        held.router = held.router.take().or(credentials.router);
        fill(&mut held.logins, credentials.logins);
        fill(&mut held.generations, credentials.generations);
        fill(&mut held.data, credentials.data);
        fill(&mut instance.secrets, secrets);
        fill(&mut instance.shares, shares);
        if let (Some(Engine::Postgres(cluster)), Some(Engine::Postgres(recovered))) = (instance.ownership.as_deref_mut().map(|held| &mut held.engine), ownership.map(|held| held.engine)) {
            *cluster = cluster.take().or(recovered);
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn recover(
    docker: &Docker,
    project: &Project,
    (owner, renames): (&Address, &Renames),
    engine: ServiceEngine,
    unit: &str,
    VolumeSource { volume, subpath, .. }: &VolumeSource,
    observed: &Observation,
) -> Result<Option<Access>, DeploymentError> {
    let location = format!(".{}.access", project.namespace);
    match docker.read_volume_file(project, volume, subpath.as_deref(), &location).await? {
        Some(bytes) => {
            let stored: Access = zirbana::decoding::read(bytes.expose_secret())?;
            let is_same = stored.ownership.as_deref().is_some_and(|held| ServiceEngine::from(&held.engine) == engine);
            (renames.current(&stored.owner) == *owner && is_same).then_some(Some(stored)).ok_or_else(|| refused(owner, format!("volume {volume} holds the data of another service")))
        }
        None => running(docker, project, owner, engine, unit, volume, observed).await,
    }
}

pub(crate) async fn keep(docker: &Docker, project: &Project, state: &Snapshot, server: MemberRecord<'_>, volume: &str) -> Result<(), DeploymentError> {
    let location = format!(".{}.access", project.namespace);
    let (name, stored, ownership) = (server.name, server.instance, server.ownership()?);
    let retained = state.member_volume(server);
    let mount = retained.and_then(VolumeEntry::named).map(|(id, recorded)| (id.clone(), recorded.clone()));
    let whole = || VolumeSource::whole(retained.map_or(volume, VolumeEntry::name).to_owned());
    let source = mount.as_ref().map_or_else(whole, |(_, recorded)| recorded.source());
    let mounted = mount.as_ref().map(|(id, _)| Address::from(id));
    let owners = ownership.shares.values().chain(&mounted);
    let archives = owners.filter_map(|owner| state.archive_owners.get(owner).map(|original| (owner.clone(), original.clone()))).collect();
    let Credentials { administrator, replication, router, logins, generations, data, .. } = &stored.credentials;
    let active = || Credentials { replication: replication.clone(), router: router.clone(), logins: logins.clone(), generations: generations.clone(), data: data.clone(), ..Credentials::default() };
    let (credentials, shares) = match ownership.engine {
        Engine::KeyValue(_) => (active(), stored.shares.clone()),
        Engine::Postgres(_) => (active(), BTreeMap::new()),
        Engine::ObjectStorage(_) | Engine::ReverseProxy => Default::default(),
    };
    let access = Access {
        owner: stored.address(name),
        ownership: stored.ownership.clone(),
        mount,
        archives,
        member: server.member.clone(),
        secrets: stored.secrets.clone(),
        administrator: administrator.clone(),
        credentials,
        shares,
    };
    let bytes = serde_json::to_vec(&access)?;
    let mounted = docker.container(&project.container_name(name)).await?.filter(|held| held.is_running() && project.owns(held.labels())).and_then(|held| {
        let attached = held.inspection.mounts?.into_iter().find(|point| point.name.as_ref() == Some(&source.volume))?;
        Some((held.id, attached.destination?))
    });
    if let Some((id, target)) = mounted
        && Box::pin(docker.read_file(&project.namespace, &id, &format!("{target}/{location}"), Limits { .. })).await?.as_ref() == Some(&bytes)
    {
        return Ok(());
    }
    Ok(docker.write_volume_file(project, &source.volume, source.subpath.as_deref(), &location, bytes.into()).await?)
}

pub(crate) async fn surviving(project: &Project, state: &Snapshot, machines: &BTreeMap<Name, Reached>, renames: &Renames, bound: NonZero<usize>) -> Result<Option<Box<Snapshot>>, DeploymentError> {
    let hosts = machines.iter().filter_map(|(machine, host)| Some((machine, host.engine.as_ref()?)));
    let volumes = hosts.flat_map(|(machine, hosts::Engine { docker, observed, .. })| {
        observed.containers.iter().filter_map(move |container| {
            let Component::Service { instance: name, role: ServiceRole::Server } = Component::read(container.labels())? else { return None };
            let unit = Some(container.name.as_str()).filter(|unit| *unit == project.container_name(&name))?;
            let engine = labelled(container.labels(), WorkloadLabel::ServiceEngine)?;
            let mount = container.inspection.mounts.iter().flatten().find(|mount| mount.typ.as_deref() == Some("volume"))?;
            let volume = observed.volumes.iter().find(|volume| Some(&volume.name) == mount.name.as_ref())?;
            let target = mount.destination.as_deref()?;
            let stated = container.inspection.host_config.iter().flat_map(|host| host.mounts.iter().flatten()).find(|stated| stated.target == mount.destination);
            let subpath = stated.and_then(|stated| stated.volume_options.as_ref()?.subpath.clone());
            let source = (volume.name != unit).then(|| VolumeSource { subpath, ..VolumeSource::whole(volume.name.clone()) });
            (project.owns(container.labels()) && !state.services.instances.contains_key(&name)).then_some((machine, docker, name, unit, engine, source, volume, target))
        })
    });
    let reading = stream::iter(volumes).map(async |(machine, docker, name, unit, engine, source, volume, target)| {
        let location = format!("{target}/.{}.access", project.namespace);
        let Some(bytes) = docker.read_file(&project.namespace, unit, &location, Limits { .. }).await? else { return Ok::<_, DeploymentError>(None) };
        let mut access: Access = zirbana::decoding::read(&bytes)?;
        let Some(ownership) = access.ownership.take() else { return Ok(None) };
        (<&str>::from(ServiceEngine::from(&ownership.engine)) == engine).then_some(()).ok_or_else(|| refused(&access.owner, "the surviving volume belongs to another service engine"))?;
        Ok(Some((machine, name, source, volume, target, ownership, access)))
    });
    let entries = reading.buffered(bound.get()).try_filter_map(async |entry| Ok(entry)).try_collect::<Vec<_>>().await?;
    let Some(entries) = NEVec::try_from_vec(entries) else { return Ok(None) };
    let originals = state.archive_owners.values().chain(entries.iter().flat_map(|(.., access)| access.archives.values())).map(|original| original.0.clone()).collect::<BTreeSet<_>>();
    let mut recovered = Box::new(state.clone());
    let instances = state.services.instances.iter().map(|(name, instance)| instance.address(name));
    let mut owners = instances.chain(state.services.owners().cloned()).collect::<BTreeSet<_>>();
    let recovering = renames.apply(|renaming| {
        entries.into_iter().try_for_each(|(machine, name, source, volume, target, ownership, mut access)| {
            let on = Id::<{ Kind::Machine }>::try_from(machine.clone())?;
            let archives = archive_owners(ownership.shares.values(), core::mem::take(&mut access.archives), renaming, |owner| originals.contains(owner));
            let owner = renaming.current(&access.owner);
            let (location, member) = (Location::Machine(on.clone()), Member { ports: core::mem::take(&mut access.member.ports), volume: source, ..Member::default() });
            let mut instance = Instance { ownership: Some(ownership.rewritten(renaming)), members: BTreeMap::from([(location.clone(), member)]), ..Instance::default() };
            (owner == instance.address(&name)).then_some(()).ok_or_else(|| refused(&owner, "the surviving volume belongs to another service"))?;
            let known = recovered.services.instances.get(&name).and_then(Instance::cluster).and_then(|cluster| cluster.system);
            let is_copy = known.is_some() && known == instance.cluster().and_then(|cluster| cluster.system);
            let claim = |address: &Address| owners.insert(address.clone()).then_some(()).ok_or_else(|| refused(address, "more than one service holds its data"));
            core::iter::once(&owner).chain(instance.owners()).filter(|_| !is_copy).try_for_each(claim)?;
            let (owner, is_only) = match access.mount.take() {
                None => {
                    let replica = Replica { owner: owner.clone(), target: Some(ComputeTarget::Machine(on)), number: None };
                    let retained = AnonymousVolume { volume: volume.name.clone(), created: created(volume) };
                    let inserted = recovered.volumes.anonymous.try_insert(MountPoint { replica, path: target.to_owned() }, retained);
                    (owner, inserted.map_or_else(|taken| taken.entry.get().volume == taken.value.volume, |_| true))
                }
                Some((id, recorded)) => {
                    let id = Rewrite::<Infrastructure>::rewritten(id, renaming);
                    let owner = Address::from(&id);
                    let storage = recorded.storage.rewritten(renaming).mounted_on(on, volume);
                    let storage = storage.ok_or_else(|| refused(&owner, "Docker supplied no creation time to identify this volume"))?;
                    let inserted = recovered.volumes.named.try_insert(id, NamedVolume { volume: volume.name.clone(), storage, ..recorded });
                    (owner, inserted.map_or_else(|taken| taken.entry.get().volume == taken.value.volume, |_| true))
                }
            };
            is_only.ok_or_else(|| refused(&owner, "more than one retained volume holds its data"))?;
            access.restore(&mut instance, location);
            archives.into_iter().try_for_each(|(source, original)| match recovered.archive_owners.try_insert(source, original) {
                Err(taken) if taken.entry.get() != &taken.value => Err(refused(taken.entry.key(), "the service and the deployment disagree on the original archive owner")),
                _ => Ok(()),
            })?;
            match recovered.services.instances.entry(name.into()) {
                Entry::Vacant(free) => _ = free.insert(instance),
                Entry::Occupied(mut held) if is_copy => held.get_mut().members.append(&mut instance.members),
                Entry::Occupied(held) => return Err(refused(&held.get().address(held.key()), "more than one machine holds the service's data")),
            }
            Ok(())
        })
    });
    recovering.map_err(conflict)?.0?;
    Ok(Some(recovered))
}

async fn running(docker: &Docker, project: &Project, owner: &Address, engine: ServiceEngine, unit: &str, volume: &str, observed: &Observation) -> Result<Option<Access>, DeploymentError> {
    let relevant =
        |held: &&zirbana_docker::containers::Container| *held.name == *unit && project.owns(held.labels()) && labelled(held.labels(), WorkloadLabel::ServiceEngine) == Some(<&str>::from(engine));
    let container = observed.containers.iter().filter(relevant).find(|held| held.inspection.mounts.iter().flatten().any(|mount| mount.name.as_deref() == Some(volume)));
    let Some(container) = container else { return Ok(None) };
    let login = |(name, password)| (Some(name), BTreeMap::from([(Generated::Password, password)]));
    let access = match Engine::of(engine) {
        Some(Engine::Postgres(_)) => {
            let Some(Component::Service { instance, .. }) = Component::read(container.labels()) else { return Ok(None) };
            Box::pin(zirbana_postgres::docker::Container { docker, project, name: instance.as_ref(), .. }.administrator()).await?.map(login)
        }
        Some(Engine::KeyValue(engine)) => Container { docker, namespace: &project.namespace, name: unit, engine }.administrator().await?.map(login),
        Some(Engine::ObjectStorage(engine)) => Some((None, object_storage::recover(docker, project, engine, unit).await?)),
        Some(Engine::ReverseProxy) | None => None,
    };
    Ok(access.map(|(administrator, secrets)| Access {
        owner: owner.clone(),
        ownership: None,
        mount: None,
        archives: BTreeMap::new(),
        member: Member::default(),
        secrets,
        administrator,
        credentials: Credentials::default(),
        shares: BTreeMap::new(),
    }))
}
