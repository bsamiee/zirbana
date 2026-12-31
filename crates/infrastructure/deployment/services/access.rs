use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use nonempty_collections::NEVec;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, FormerAddress, Id, Kind, Renames, Rewrite};
use zirbana_docker::containers::{Container, exec::Limits};
use zirbana_docker::projects::Observation;
use zirbana_docker::{Project, ProjectClient};
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_placement::services;

use crate::DeploymentError;
use crate::errors::refused;
use crate::host::ownership::{Component, ServiceRole, WorkloadLabel, labelled};
use crate::machines::hosts::{self, Reached};
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::record::{Credentials, Engine, Instance, Location, Member, MemberRecord};
use crate::state::release::Replica;
use crate::state::renames::{archive_owners, conflict};
use crate::state::volumes::{AnonymousVolume, MountPoint, NamedVolume, VolumeEntry, VolumeSource, created};
use crate::state::work::Infrastructure;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
pub(super) struct Access {
    owner: Address,
    instance: Instance,
    mount: Option<(Id<{ Kind::Volume }>, NamedVolume)> = None,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    archives: BTreeMap<Address, FormerAddress> = BTreeMap::new(),
}

impl Access {
    pub(super) fn restore(self, instance: &mut Instance, location: Location) {
        fn fill<K: Ord, V>(held: &mut BTreeMap<K, V>, mut recovered: BTreeMap<K, V>) {
            recovered.append(held);
            *held = recovered;
        }

        let Instance { ownership, secrets, credentials, shares, members, .. } = self.instance;
        let server = instance.members.entry(location).or_default();
        server.slot = server.slot.take().or_else(|| members.into_values().next()?.slot);
        let held = &mut instance.credentials;
        held.administrator = held.administrator.take().or(credentials.administrator);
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
    docker: &ProjectClient,
    source: &services::Instance,
    renames: &Renames,
    VolumeSource { volume, subpath, .. }: &VolumeSource,
    observed: &Observation,
) -> Result<Option<Access>, DeploymentError> {
    match docker.read_volume_file(volume, subpath.as_deref(), &location(&docker.project)).await? {
        Some(bytes) => {
            let stored: Access = zirbana::decoding::read(bytes.expose_secret())?;
            let (owner, is_same) = (source.address(), stored.instance.engine().is_some_and(|held| ServiceEngine::from(held) == source.hosting));
            (renames.current(&stored.owner) == owner && is_same).then_some(Some(stored)).ok_or_else(|| refused(&owner, format!("volume {volume} holds the data of another service")))
        }
        None => running(docker, source, volume, observed).await,
    }
}

pub(crate) async fn keep(docker: &ProjectClient, state: &Snapshot, server: MemberRecord<'_>, volume: &str) -> Result<(), DeploymentError> {
    let (project, location) = (&docker.project, location(&docker.project));
    let (name, stored, ownership) = (server.name, server.instance, server.ownership()?);
    let retained = state.member_volume(server);
    let mount = retained.and_then(VolumeEntry::named).map(|(id, recorded)| (id.clone(), recorded.clone()));
    let whole = || VolumeSource::whole(retained.map_or(volume, VolumeEntry::name).to_owned());
    let source = mount.as_ref().map_or_else(whole, |(_, recorded)| recorded.source());
    let mounted = mount.as_ref().map(|(id, _)| Address::from(id));
    let owners = ownership.shares.values().chain(&mounted);
    let archives = owners.filter_map(|owner| state.archive_owners.get(owner).map(|original| (owner.clone(), original.clone()))).collect();
    let Credentials { administrator, replication, router, logins, generations, data, .. } = stored.credentials.clone();
    let credentials = match ownership.engine {
        Engine::KeyValue(_) | Engine::Postgres(_) => Credentials { administrator, replication, router, logins, generations, data, .. },
        Engine::ObjectStorage(_) | Engine::ReverseProxy => Credentials { administrator, .. },
    };
    let instance = Instance {
        secrets: stored.secrets.clone(),
        shares: if matches!(ownership.engine, Engine::KeyValue(_)) { stored.shares.clone() } else { BTreeMap::new() },
        credentials,
        ownership: stored.ownership.clone(),
        members: BTreeMap::from([(server.machine.into(), server.member.clone())]),
        ..
    };
    let access = Access { owner: stored.address(name), instance, mount, archives };
    let bytes = serde_json::to_vec(&access)?;
    let mounted = docker.container(&project.container_name(name)).await?.filter(|held| held.is_running() && project.owns(held.labels())).and_then(|held| {
        let attached = held.inspection.mounts?.into_iter().find(|point| point.name.as_ref() == Some(&source.volume))?;
        Some((held.id, attached.destination?))
    });
    if let Some((id, target)) = mounted
        && Box::pin(docker.read_file(&id, &format!("{target}/{location}"), Limits { .. })).await?.as_ref() == Some(&bytes)
    {
        return Ok(());
    }
    Ok(docker.write_volume_file(&source.volume, source.subpath.as_deref(), &location, bytes.into()).await?)
}

impl Operator<'_> {
    pub(crate) async fn recover_records(&self, state: &Snapshot, machines: &BTreeMap<Name, Reached>) -> Result<Option<Box<Snapshot>>, DeploymentError> {
        let project = &self.project;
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
            let location = format!("{target}/{}", location(project));
            let Some(bytes) = docker.read_file(unit, &location, Limits { .. }).await? else { return Ok::<_, DeploymentError>(None) };
            let mut access: Access = zirbana::decoding::read(&bytes)?;
            let Some(ownership) = access.instance.ownership.take() else { return Ok(None) };
            (<&str>::from(ServiceEngine::from(&ownership.engine)) == engine).then_some(()).ok_or_else(|| refused(&access.owner, "the surviving volume belongs to another service engine"))?;
            Ok(Some((machine, name, source, volume, target, ownership, access)))
        });
        let entries = reading.buffered(self.run.parallel.get()).try_filter_map(async |entry| Ok(entry)).try_collect::<Vec<_>>().await?;
        let Some(entries) = NEVec::try_from_vec(entries) else { return Ok(None) };
        let originals = state.archive_owners.values().chain(entries.iter().flat_map(|(.., access)| access.archives.values())).map(|original| original.0.clone()).collect::<BTreeSet<_>>();
        let mut recovered = Box::new(state.clone());
        let instances = state.services.instances.iter().map(|(name, instance)| instance.address(name));
        let mut owners = instances.chain(state.services.owners().cloned()).collect::<BTreeSet<_>>();
        let recovering = self.renames().apply(|renaming| {
            entries.into_iter().try_for_each(|(machine, name, source, volume, target, ownership, mut access)| {
                let on = Id::<{ Kind::Machine }>::try_from(machine.clone())?;
                let archives = archive_owners(ownership.shares.values(), core::mem::take(&mut access.archives), renaming, |owner| originals.contains(owner));
                let owner = renaming.current(&access.owner);
                let Member { ports, slot, .. } = access.instance.members.into_values().next().unwrap_or_default();
                let members = BTreeMap::from([(Location::Machine(on.clone()), Member { ports, volume: source, slot, .. })]);
                let mut instance = Instance { ownership: Some(ownership.rewritten(renaming)), members, ..access.instance };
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
                        let recorded = recorded.rewritten(renaming).mounted_on(on, volume);
                        let recorded = recorded.ok_or_else(|| refused(&owner, "Docker supplied no creation time to identify this volume"))?;
                        let inserted = recovered.volumes.named.try_insert(id, recorded);
                        (owner, inserted.map_or_else(|taken| taken.entry.get().volume == taken.value.volume, |_| true))
                    }
                };
                is_only.ok_or_else(|| refused(&owner, "more than one retained volume holds its data"))?;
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
}

fn location(project: &Project) -> String { format!(".{}.access", project.namespace) }

async fn running(docker: &ProjectClient, source: &services::Instance, volume: &str, observed: &Observation) -> Result<Option<Access>, DeploymentError> {
    let (name, unit) = (source.name().as_ref(), docker.project.container_name(source.name()));
    let is_server = |held: &&Container| {
        let is_ours = held.name == unit && docker.project.owns(held.labels()) && labelled(held.labels(), WorkloadLabel::ServiceEngine) == Some(<&str>::from(source.hosting));
        is_ours && held.volumes().any(|held| held == volume)
    };
    let Some(engine) = observed.containers.iter().find(is_server).and_then(|_| Engine::of(source.hosting)) else { return Ok(None) };
    let login = |(name, password)| (Some(name), BTreeMap::from([(Generated::Password, password)]));
    let recovered = match engine {
        Engine::Postgres(_) => Box::pin(zirbana_postgres::docker::Container { docker, name, .. }.administrator()).await?.map(login),
        Engine::KeyValue(engine) => zirbana_valkey::container::Container { docker, name: &unit, engine }.administrator().await?.map(login),
        Engine::ObjectStorage(engine) => {
            let key = zirbana_object_storage::container::Container { docker, name: &unit, engine, .. }.encryption_key().await?;
            Some((None, BTreeMap::from([(Generated::KeyEncryptionKey, key)])))
        }
        Engine::ReverseProxy => None,
    };
    let instance = |(administrator, secrets)| Instance { secrets, credentials: Credentials { administrator, .. }, .. };
    Ok(recovered.map(|recovered| Access { owner: source.address(), instance: instance(recovered), .. }))
}
