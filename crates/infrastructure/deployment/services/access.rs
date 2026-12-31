use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, FormerAddress, Id, Kind, Renames, Rewrite};
use zirbana_docker::containers::Container;
use zirbana_docker::projects::Observation;
use zirbana_docker::{Project, ProjectClient};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::services;

use super::ServiceTarget;
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::ownership::{Component, ServiceRole, service_engine};
use crate::machines::hosts;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::logins::{Credential, Login, PasswordLogin};
use crate::state::record::{Engine, Instance, Location, Member, MemberRecord};
use crate::state::release::Replica;
use crate::state::renames::{archive_owners, conflict};
use crate::state::volumes::{MountPoint, StoredVolume, VolumeKey, VolumeSource, created};
use crate::state::work::Infrastructure;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Access {
    owner: Address,
    pub(super) instance: Instance,
    mount: Option<(Id<{ Kind::Volume }>, StoredVolume)> = None,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    archives: BTreeMap<Address, FormerAddress> = BTreeMap::new(),
}

impl Access {
    pub(super) fn restore(self, instance: &mut Instance, location: Location) {
        let Instance { administrator, encryption_key, member_logins, mut logins, ownership, members, .. } = self.instance;
        let server = instance.members.entry(location).or_default();
        server.slot = server.slot.take().or_else(|| members.into_values().next()?.slot);
        instance.administrator = instance.administrator.take().or(administrator);
        instance.encryption_key = instance.encryption_key.take().or(encryption_key);
        instance.member_logins = instance.member_logins.take().or(member_logins);
        logins.append(&mut instance.logins);
        instance.logins = logins;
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

pub(crate) async fn keep(docker: &ProjectClient, state: &Snapshot, server: MemberRecord<'_>) -> Result<(), DeploymentError> {
    let (project, location) = (&docker.project, location(&docker.project));
    let (name, stored, ownership) = (server.name, server.instance, server.ownership()?);
    let retained = state.member_volume(server);
    let mount = retained.and_then(|volume| Some((volume.id()?.clone(), volume.stored.clone())));
    let whole = || VolumeSource::whole(retained.map_or_else(|| ServiceTarget { docker, stored: server }.volume(), |volume| volume.name().to_owned()));
    let source = mount.as_ref().map_or_else(whole, |(_, recorded)| recorded.source());
    let mounted = mount.as_ref().map(|(id, _)| Address::from(id));
    let owners = ownership.shares.values().chain(&mounted);
    let archives = owners.filter_map(|owner| state.archive_owners.get(owner).map(|original| (owner.clone(), original.clone()))).collect();
    let instance = Instance { members: BTreeMap::from([(server.machine.into(), server.member.clone())]), ..stored.recoverable() };
    let access = Access { owner: stored.address(name), instance, mount, archives };
    let bytes = serde_json::to_vec(&access)?;
    let mounted = docker.container(&project.container_name(name)).await?.filter(|held| held.is_running() && project.owns(held.labels())).and_then(|held| {
        let attached = held.inspection.mounts?.into_iter().find(|point| point.name.as_ref() == Some(&source.volume))?;
        Some((held.id, attached.destination?))
    });
    if let Some((id, target)) = mounted
        && Box::pin(docker.read_file(&id, &format!("{target}/{location}"))).await?.as_ref() == Some(&bytes)
    {
        return Ok(());
    }
    Ok(docker.write_volume_file(&source.volume, source.subpath.as_deref(), &location, bytes.into()).await?)
}

impl Operator<'_> {
    pub(crate) async fn recover_records(&self, state: &Snapshot, engines: &BTreeMap<&Name, &hosts::Engine>) -> Result<Option<Box<Snapshot>>, DeploymentError> {
        let project = &self.project;
        let volumes = engines.iter().flat_map(|(&machine, hosts::Engine { docker, observed, .. })| {
            observed.containers.iter().filter_map(move |container| {
                let Component::Service { instance: name, role: ServiceRole::Server } = Component::read(container.labels())? else { return None };
                let unit = Some(container.name.as_str()).filter(|unit| *unit == project.container_name(&name))?;
                let engine = service_engine(container.labels())?;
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
            let Some(bytes) = docker.read_file(unit, &location).await? else { return Ok::<_, DeploymentError>(None) };
            let mut access: Access = zirbana::decoding::read(&bytes)?;
            let Some(ownership) = access.instance.ownership.take() else { return Ok(None) };
            (ServiceEngine::from(&ownership.engine) == engine).then_some(()).ok_or_else(|| refused(&access.owner, "the surviving volume belongs to another service engine"))?;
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
                let on = Id::<{ Kind::Machine }>::from(machine.clone());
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
                let (key, recorded) = match access.mount.take() {
                    None => {
                        let replica = Replica { owner, target: Some(ComputeTarget::Machine(on)), number: None };
                        (VolumeKey::from(MountPoint { replica, path: target.to_owned() }), Some(StoredVolume::in_docker(volume.name.clone(), created(volume))))
                    }
                    Some((id, recorded)) => (Rewrite::<Infrastructure>::rewritten(id, renaming).into(), recorded.rewritten(renaming).mounted_on(on, volume)),
                };
                let recorded = recorded.ok_or_else(|| refused(&(&key).into(), "Docker supplied no creation time to identify this volume"))?;
                let is_only = recovered.volumes.stored.try_insert(key.clone(), recorded).map_or_else(|taken| taken.entry.get().volume == taken.value.volume, |_| true);
                is_only.ok_or_else(|| refused(&(&key).into(), "more than one retained volume holds its data"))?;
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
        let is_ours = held.name == unit && docker.project.owns(held.labels()) && service_engine(held.labels()) == Some(source.hosting);
        is_ours && held.volumes().any(|held| held == volume)
    };
    let Some(engine) = observed.containers.iter().find(is_server).and_then(|_| Engine::of(source.hosting)) else { return Ok(None) };
    let administered = |(user, password): (String, SecretString)| Instance { administrator: Some(Login::new(Credential::Password(PasswordLogin { user, password: password.into() }))), .. };
    let recovered = match engine {
        Engine::Postgres(_) => Box::pin(zirbana_postgres::docker::Container { docker, name, .. }.administrator()).await?.map(administered),
        Engine::KeyValue(engine) => zirbana_valkey::container::Container { docker, name: &unit, engine }.administrator().await?.map(administered),
        Engine::ObjectStorage(engine) => {
            let key = zirbana_object_storage::container::Container { docker, name: &unit, engine, .. }.encryption_key().await?;
            Some(Instance { encryption_key: Some(key.into()), .. })
        }
        Engine::ReverseProxy => None,
    };
    Ok(recovered.map(|instance| Access { owner: source.address(), instance, .. }))
}
