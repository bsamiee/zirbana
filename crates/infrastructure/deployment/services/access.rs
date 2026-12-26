use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, stream};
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
use crate::record::{Backing, Credentials, Instance, MountPoint, Ownership, Replica, Retained, ShareCredentials, created};
use crate::state::Snapshot;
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
        let Self { secrets, administrator, credentials, shares, postgres, system_identifier, .. } = self;
        let held = &mut instance.credentials;
        held.administrator = held.administrator.take().or(credentials.administrator).or(administrator);
        held.former_administrator = held.former_administrator.take().or(credentials.former_administrator);
        credentials.logins.into_iter().for_each(|(share, login)| {
            held.logins.entry(share).or_insert(login);
        });
        credentials.overlapping_logins.into_iter().for_each(|(share, login)| {
            held.overlapping_logins.entry(share).or_insert(login);
        });
        credentials.overlapping_keys.into_iter().for_each(|(share, key)| {
            held.overlapping_keys.entry(share).or_insert(key);
        });
        credentials.generations.into_iter().for_each(|(share, generation)| {
            held.generations.entry(share).or_insert(generation);
        });
        secrets.into_iter().for_each(|(secret, value)| {
            instance.secrets.entry(secret).or_insert(value);
        });
        shares.into_iter().for_each(|(share, access)| {
            instance.shares.entry(share).or_insert(access);
        });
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
            (renames.current(&stored.owner) == *owner && stored.engine == engine)
                .then_some(Some(stored))
                .ok_or_else(|| crate::storage::refused(owner, format!("volume {volume} holds the data of another service")))
        }
        None => running(docker, project, owner, engine, unit, volume, observed).await,
    }
}

pub(crate) async fn keep(docker: &Docker, project: &Project, state: &Snapshot, name: &Name, volume: &str) -> Result<(), DeploymentError> {
    let location = format!(".{}.access", project.namespace);
    let service = state.services.stored(name)?;
    let (stored, ownership) = (service.instance, service.ownership()?);
    let mount = state.service_volume(name).filter(|(point, _)| point.replica.owner.kind() == Kind::Volume).map(|(point, held)| (point.replica.owner.clone(), held.backing.clone()));
    let archives = ownership.shares.values().chain(mount.iter().map(|(owner, _)| owner)).filter_map(|owner| Some((owner.clone(), state.archive_owners.get(owner)?.clone()))).collect();
    let (administrator, credentials, shares) = match ownership.engine {
        ServiceEngine::Valkey | ServiceEngine::Redis => (None, stored.credentials.clone(), stored.shares.clone()),
        _ => (stored.credentials.administrator.clone(), Credentials::default(), BTreeMap::new()),
    };
    let access = Access {
        owner: stored.address(name),
        engine: ownership.engine,
        ownership: stored.ownership.clone(),
        mount,
        archives,
        ports: stored.ports.clone(),
        secrets: stored.secrets.clone(),
        administrator,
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
        let owner = renames.current(&access.owner);
        let named = (volume.name != unit).then(|| volume.name.clone());
        let mut instance = Instance { ports: core::mem::take(&mut access.ports), ownership: Some(ownership.clone().renamed(renames)), volume: named, ..Instance::default() };
        (access.engine.to_string() == engine && ownership.engine == access.engine && owner == instance.address(&name))
            .then_some(())
            .ok_or_else(|| crate::storage::refused(&owner, "the surviving volume belongs to another service"))?;
        let sources = ownership.shares.values().chain(access.mount.iter().map(|(address, _)| address));
        let archives = crate::state::renames::archive_owners(sources, core::mem::take(&mut access.archives), renames)?;
        let (owner, path, backing) = match access.mount.take() {
            None => (owner, target.to_owned(), None),
            Some((address, backing)) => (renames.current(&address), "/".to_owned(), backing.renamed(renames)),
        };
        access.restore(&mut instance);
        let point = MountPoint { replica: Replica { owner, machine: Some(machine.clone()), number: None }, path };
        let retained = Retained { volume: volume.name.clone(), created: created(volume), backing };
        Ok(Some((name, instance, point, retained, archives)))
    });
    let entries = reading.buffered(bound.get()).try_filter_map(async |entry| Ok(entry)).try_collect::<Vec<_>>().await?;
    if entries.is_empty() {
        return Ok(None);
    }
    let mut recovered = Box::new(state.clone());
    let instances = state.services.instances.iter().map(|(name, instance)| instance.address(name));
    let mut owners = instances.chain(state.services.owners().cloned()).collect::<BTreeSet<_>>();
    for (name, instance, point, volume, archives) in entries {
        let address = instance.address(&name);
        if let Some(occupied) = core::iter::once(&address).chain(instance.owners()).find(|owner| !owners.insert((*owner).clone())) {
            return Err(crate::storage::refused(occupied, "more than one service holds its data"));
        }
        if let Err(taken) = recovered.volumes.0.try_insert(point, volume)
            && taken.entry.get().volume != taken.value.volume
        {
            return Err(crate::storage::refused(&taken.entry.key().replica.owner, "more than one retained volume holds its data"));
        }
        for (owner, original) in archives {
            if let Err(taken) = recovered.archive_owners.try_insert(owner, original)
                && taken.entry.get() != &taken.value
            {
                return Err(crate::storage::refused(taken.entry.key(), "the service and the deployment disagree on the original archive owner"));
            }
        }
        if let Some(previous) = recovered.services.instances.insert(name.clone(), instance) {
            return Err(crate::storage::refused(&previous.address(&name), "more than one machine holds the service's data"));
        }
    }
    Ok(Some(recovered))
}

async fn running(docker: &Docker, project: &Project, owner: &Address, engine: ServiceEngine, unit: &str, volume: &str, observed: &Observation) -> Result<Option<Access>, DeploymentError> {
    let relevant = |held| name_of(held) == Some(unit) && project.owns(labels(held)) && labelled(labels(held), WorkloadLabel::ServiceEngine).is_some_and(|recorded| recorded == engine.to_string());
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
        _ => None,
    };
    Ok(access.map(|(administrator, secrets)| Access {
        owner: owner.clone(),
        engine,
        ownership: None,
        mount: None,
        archives: BTreeMap::new(),
        ports: BTreeMap::new(),
        secrets,
        administrator: None,
        credentials: Credentials { administrator, ..Credentials::default() },
        shares: BTreeMap::new(),
        postgres: None,
        system_identifier: None,
    }))
}
