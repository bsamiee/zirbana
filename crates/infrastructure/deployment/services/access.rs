use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use zirbana::names::Name;
use zirbana::project::{Rename, Renames};
use zirbana::reference::{Address, Kind};
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::{is_running, labels, name_of};
use zirbana_docker::projects::Observation;
use zirbana_docker::{Docker, Project};
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_postgres::installation::Installation;
use zirbana_provisioning::execution::Exposed;

use super::object_storage;
use crate::inventory::Reached;
use crate::record::{Backing, Credentials, Instance, LocalVolume, MountPoint, Ownership, Replica, Retained, ShareCredentials, created};
use crate::state::Snapshot;
use crate::storage::refused;
use crate::{
    DeploymentError,
    ownership::{WorkloadLabel, labelled},
};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Serialize, Deserialize)]
pub(super) struct Access {
    owner: Address,
    engine: ServiceEngine,
    ownership: Option<Box<Ownership>>,
    mount: Option<(Address, Option<Backing>)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    local: Option<LocalVolume>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    archives: BTreeMap<Address, Address>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    ports: BTreeMap<NonZero<u16>, NonZero<u16>>,
    #[serde_as(serialize_as = "BTreeMap<_, Exposed>")]
    secrets: BTreeMap<Generated, SecretString>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    administrator: Option<String>,
    #[serde(default, skip_serializing_if = "Credentials::is_empty")]
    credentials: Credentials,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    shares: BTreeMap<String, ShareCredentials>,
    postgres: Option<Box<Installation>>,
    system_identifier: Option<u64>,
}

impl Access {
    pub(super) fn restore(self, instance: &mut Instance) {
        fn fill<K: Ord, V>(held: &mut BTreeMap<K, V>, mut recovered: BTreeMap<K, V>) {
            recovered.append(held);
            *held = recovered;
        }

        let Self { secrets, administrator, credentials, shares, postgres, system_identifier, .. } = self;
        let held = &mut instance.credentials;
        held.administrator = held.administrator.take().or(administrator);
        fill(&mut held.logins, credentials.logins);
        fill(&mut held.generations, credentials.generations);
        fill(&mut instance.secrets, secrets);
        fill(&mut instance.shares, shares);
        instance.postgres = instance.postgres.take().or(postgres);
        instance.system_identifier = instance.system_identifier.or(system_identifier);
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn recover(
    docker: &Docker,
    project: &Project,
    (owner, renames): (&Address, &Renames),
    engine: ServiceEngine,
    unit: &str,
    volume: &str,
    observed: &Observation,
) -> Result<Option<Access>, DeploymentError> {
    let location = format!(".{}.access", project.namespace);
    match docker.read_volume_file(project, volume, &location).await? {
        Some(bytes) => {
            let stored: Access = zirbana::decoding::read(bytes.expose_secret())?;
            (renames.current(&stored.owner) == *owner && stored.engine == engine).then_some(Some(stored)).ok_or_else(|| refused(owner, format!("volume {volume} holds the data of another service")))
        }
        None => running(docker, project, owner, engine, unit, volume, observed).await,
    }
}

pub(crate) async fn keep(docker: &Docker, project: &Project, state: &Snapshot, name: &Name, volume: &str) -> Result<(), DeploymentError> {
    let location = format!(".{}.access", project.namespace);
    let service = state.services.stored(name)?;
    let (stored, ownership) = (service.instance, service.ownership()?);
    let retained = state.service_volume(name);
    let volume = retained.map_or(volume, |(_, held)| held.volume.as_str());
    let named = retained.filter(|(point, _)| point.replica.owner.kind() == Kind::Volume);
    let mount = named.map(|(point, held)| (point.replica.owner.clone(), held.backing.clone()));
    let owners = ownership.shares.values().chain(mount.iter().map(|(owner, _)| owner));
    let archives = owners.filter_map(|owner| state.archive_owners.get(owner).map(|original| (owner.clone(), original.clone()))).collect();
    let Credentials { administrator, logins, generations, .. } = &stored.credentials;
    let active = || Credentials { logins: logins.clone(), generations: generations.clone(), ..Credentials::default() };
    let (credentials, shares) = match ownership.engine {
        ServiceEngine::Valkey | ServiceEngine::Redis => (active(), stored.shares.clone()),
        ServiceEngine::Postgres => (active(), BTreeMap::new()),
        ServiceEngine::Seaweedfs | ServiceEngine::Rustfs | ServiceEngine::Traefik | ServiceEngine::Zitadel | ServiceEngine::Cloudflared => Default::default(),
    };
    let access = Access {
        owner: stored.address(name),
        engine: ownership.engine,
        ownership: stored.ownership.clone(),
        mount,
        local: named.and_then(|(_, held)| held.local.clone()),
        archives,
        ports: stored.ports.clone(),
        secrets: stored.secrets.clone(),
        administrator: administrator.clone(),
        credentials,
        shares,
        postgres: stored.postgres.clone(),
        system_identifier: stored.system_identifier,
    };
    let bytes = serde_json::to_vec(&access)?;
    let mounted = docker.container(&project.container_name(name)).await?.filter(|held| is_running(held) && project.owns(labels(held))).and_then(|held| {
        let attached = held.mounts?.into_iter().find(|point| point.name.as_deref() == Some(volume))?;
        Some((held.id?, attached.destination?))
    });
    if let Some((id, target)) = mounted
        && Box::pin(docker.read_file(&project.namespace, &id, &format!("{target}/{location}"), Limits { .. })).await?.as_ref() == Some(&bytes)
    {
        return Ok(());
    }
    Ok(docker.write_volume_file(project, volume, &location, bytes.into()).await?)
}

pub(crate) async fn surviving(project: &Project, state: &Snapshot, machines: &BTreeMap<Name, Reached>, renames: &Renames, bound: NonZero<usize>) -> Result<Option<Box<Snapshot>>, DeploymentError> {
    let prefix = project.container_name("");
    let hosts = machines.iter().filter_map(|(machine, host)| Some((machine, host.engine.as_ref()?)));
    let volumes = hosts.flat_map(|(machine, (docker, _, observed))| {
        let prefix = &prefix;
        observed.containers.iter().filter_map(move |container| {
            let unit = name_of(container)?;
            let name = Name::try_new(unit.strip_prefix(prefix)?).ok()?;
            let engine = labelled(labels(container), WorkloadLabel::ServiceEngine)?;
            let mount = container.mounts.iter().flatten().find(|mount| mount.typ.as_deref() == Some("volume"))?;
            let volume = observed.volumes.iter().find(|volume| Some(&volume.name) == mount.name.as_ref())?;
            let target = mount.destination.as_deref()?;
            (project.owns(labels(container)) && !state.services.instances.contains_key(&name)).then_some((machine, docker, name, unit, engine, volume, target))
        })
    });
    let reading = stream::iter(volumes).map(async |(machine, docker, name, unit, engine, volume, target)| {
        let location = format!("{target}/.{}.access", project.namespace);
        let Some(bytes) = docker.read_file(&project.namespace, unit, &location, Limits { .. }).await? else { return Ok::<_, DeploymentError>(None) };
        let mut access: Access = zirbana::decoding::read(&bytes)?;
        let Some(ownership) = access.ownership.take() else { return Ok(None) };
        (<&str>::from(access.engine) == engine && ownership.engine == access.engine).then_some(()).ok_or_else(|| refused(&access.owner, "the surviving volume belongs to another service engine"))?;
        let named = (volume.name != unit).then(|| volume.name.clone());
        Ok(Some((machine, name, named, volume, target, ownership, access)))
    });
    let entries = reading.buffered(bound.get()).try_filter_map(async |entry| Ok(entry)).try_collect::<Vec<_>>().await?;
    let Some(entries) = NEVec::try_from_vec(entries) else { return Ok(None) };
    let originals = state.archive_owners.values().chain(entries.iter().flat_map(|(.., access)| access.archives.values())).cloned().collect::<BTreeSet<_>>();
    let mut recovered = Box::new(state.clone());
    let instances = state.services.instances.iter().map(|(name, instance)| instance.address(name));
    let mut owners = instances.chain(state.services.owners().cloned()).collect::<BTreeSet<_>>();
    entries.into_iter().try_for_each(|(machine, name, named, volume, target, ownership, mut access)| {
        let unrecorded = access.mount.as_ref().filter(|(_, backing)| backing.is_none() && access.local.is_none()).map(|(address, _)| address);
        let sources = ownership.shares.values().chain(unrecorded);
        let archives = crate::state::renames::archive_owners(sources, core::mem::take(&mut access.archives), renames, |owner| originals.contains(owner))?;
        let owner = renames.current(&access.owner);
        let mut instance = Instance { ports: core::mem::take(&mut access.ports), ownership: Some(ownership.renamed(renames)), volume: named, ..Instance::default() };
        (owner == instance.address(&name)).then_some(()).ok_or_else(|| refused(&owner, "the surviving volume belongs to another service"))?;
        core::iter::once(&owner)
            .chain(instance.owners())
            .try_for_each(|address| owners.insert(address.clone()).then_some(()).ok_or_else(|| refused(address, "more than one service holds its data")))?;
        let (owner, path, backing) = match access.mount.take() {
            None => (owner, target.to_owned(), None),
            Some((address, backing)) => (renames.current(&address), "/".to_owned(), backing.renamed(renames)),
        };
        let retained = Retained { volume: volume.name.clone(), created: created(volume), backing, local: access.local.take() };
        access.restore(&mut instance);
        let point = MountPoint { replica: Replica { owner, machine: Some(machine.clone()), number: None }, path };
        match recovered.volumes.0.try_insert(point, retained) {
            Err(taken) if taken.entry.get().volume != taken.value.volume => return Err(refused(&taken.entry.key().replica.owner, "more than one retained volume holds its data")),
            _ => {}
        }
        archives.into_iter().try_for_each(|(source, original)| match recovered.archive_owners.try_insert(source, original) {
            Err(taken) if taken.entry.get() != &taken.value => Err(refused(taken.entry.key(), "the service and the deployment disagree on the original archive owner")),
            _ => Ok(()),
        })?;
        recovered.services.instances.try_insert(name, instance).map(drop).map_err(|taken| refused(&taken.entry.get().address(taken.entry.key()), "more than one machine holds the service's data"))
    })?;
    Ok(Some(recovered))
}

async fn running(docker: &Docker, project: &Project, owner: &Address, engine: ServiceEngine, unit: &str, volume: &str, observed: &Observation) -> Result<Option<Access>, DeploymentError> {
    let relevant = |held| name_of(held) == Some(unit) && project.owns(labels(held)) && labelled(labels(held), WorkloadLabel::ServiceEngine) == Some(<&str>::from(engine));
    let container = observed.containers.iter().filter(|held| relevant(held)).find(|held| held.mounts.iter().flatten().any(|mount| mount.name.as_deref() == Some(volume)));
    let Some(container) = container else { return Ok(None) };
    let login = |(name, password)| (Some(name), BTreeMap::from([(Generated::Password, password)]));
    let access = match engine {
        ServiceEngine::Postgres => {
            let name = unit.trim_start_matches(&project.container_name(""));
            Box::pin(zirbana_postgres::docker::Container { docker, project, name }.administrator()).await?.map(login)
        }
        ServiceEngine::Valkey | ServiceEngine::Redis => zirbana_valkey::container::administrator(docker, &project.namespace, unit).await?.map(login),
        ServiceEngine::Seaweedfs | ServiceEngine::Rustfs => {
            let environment = container.config.as_ref().and_then(|config| config.env.as_deref()).unwrap_or_default();
            Some((None, object_storage::recover(docker, project, engine, unit, environment).await?))
        }
        ServiceEngine::Traefik | ServiceEngine::Zitadel | ServiceEngine::Cloudflared => None,
    };
    Ok(access.map(|(administrator, secrets)| Access {
        owner: owner.clone(),
        engine,
        ownership: None,
        mount: None,
        local: None,
        archives: BTreeMap::new(),
        ports: BTreeMap::new(),
        secrets,
        administrator,
        credentials: Credentials::default(),
        shares: BTreeMap::new(),
        postgres: None,
        system_identifier: None,
    }))
}
