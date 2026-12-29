use std::collections::BTreeMap;
use std::path::PathBuf;

use futures::future::OptionFuture;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana::volume::Volume;
use zirbana_docker::{Docker, Project, projects::Observation};
use zirbana_machine::{Machine, commands::Privilege};

use super::{Allocation, Host, Selection, Storage};
use crate::continuity::data::archived_owner;
use crate::host::paths::{Directory, EngineHome, Location};
use crate::record::{LocalVolume, Retained, created};
use crate::state::Snapshot;
use crate::storage::refused;
use crate::{DeploymentError, RecordError, ownership};

// --- [TYPES] ---------------------------------------------------------------------------

struct Store<'host> {
    machine: &'host Machine,
    home: EngineHome<'host>,
}

impl Store<'_> {
    fn path(&self, project: &Project, native: &str) -> PathBuf {
        let key = Uuid::new_v5(&ownership::owner(project), native.as_bytes());
        self.home.path(Location::Directory(Directory::Volumes)).join(key.simple().to_string())
    }

    async fn read(&self, project: &Project, observed: &Observation, owner: &Address) -> Result<Catalog, DeploymentError> {
        let prefix = super::prefix(project);
        let candidates = observed.volumes.iter().filter(|held| matches!(Allocation::parse(&prefix, &held.name), Some((_, Allocation::Number(_)))));
        let paths = candidates.map(|held| (self.path(project, &held.name), held)).collect::<BTreeMap<_, _>>();
        let read = (!paths.is_empty()).then(|| self.machine.read_all(paths.keys().map(PathBuf::as_path), self.home.scope().into()));
        let receipts = OptionFuture::from(read).await.transpose()?.unwrap_or_default();
        let entries = receipts.into_iter().map(|(path, bytes)| {
            let held: Retained = zirbana::decoding::read(&bytes)?;
            let volume = paths.get(&path).filter(|volume| {
                held.volume == volume.name && held.created.is_some() && held.created == created(volume) && held.backing.is_none() && super::matches(project, &held.volume, volume, None)
            });
            let (_, local) = volume.zip(held.local).ok_or_else(|| refused(owner, format!("Docker volume {} no longer matches its machine record", held.volume)))?;
            Ok::<_, DeploymentError>((held.volume, local))
        });
        Ok(Catalog { entries: entries.collect::<Result<_, _>>()? })
    }
}

pub(super) struct Catalog {
    entries: BTreeMap<String, LocalVolume>,
}

impl Catalog {
    pub(super) fn owner(&self, native: &str) -> Option<&Name> { self.entries.get(native).map(|local| local.owner.name()) }

    fn ownership<M>(&self, state: &Snapshot, volume: &Volume<M>, selected: &Selection<'_>, prior: Option<&Retained>) -> Result<LocalVolume, DeploymentError> {
        let owner = Address::from(&volume.id);
        let previous = self.entries.get(&selected.native);
        let acknowledged = prior.and_then(|held| held.local.as_ref());
        let agrees = previous.is_none_or(|held| {
            let current = held.owner == volume.id || volume.options.aliases.contains(&Address::from(&held.owner));
            acknowledged.map_or(current, |known| known == held || (current && known.owner != volume.id))
        });
        agrees.ok_or_else(|| refused(&owner, "the machine and deployment disagree about the owner of this volume"))?;
        let reserved = |original: &Id<{ Kind::Volume }>| {
            let address = Address::from(original);
            state.archive_owners.iter().any(|(current, held)| current != &owner && *held == address)
                || self.entries.iter().any(|(native, held)| native != &selected.native && held.archive.as_ref() == Some(original))
        };
        let known = previous.or(acknowledged);
        let source = match known {
            Some(held) => held.archive.clone().or_else(|| (held.owner != volume.id).then(|| volume.id.clone())),
            None => Some((&selected.original).try_into()?),
        };
        let archive = match source.as_ref().filter(|source| reserved(source)) {
            Some(original) if known.is_some_and(|held| held.owner != *original && held.archive.is_some()) =>
                return Err(refused(&owner, format!("another volume already holds the archives of {original}"))),
            Some(original) => (*original != volume.id && !reserved(&volume.id)).then(|| volume.id.clone()),
            None => source,
        };
        state
            .archive_owners
            .get(&owner)
            .is_none_or(|held| archive.as_ref().is_some_and(|original| Address::from(original) == *held))
            .ok_or_else(|| refused(&owner, "the machine and deployment disagree about the original archive"))?;
        Ok(LocalVolume { owner: volume.id.clone(), archive })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECONCILIATION]

pub(super) async fn open<M>(host: Host<'_>, state: &Snapshot, project: &Project, docker: &Docker, observed: &Observation, volume: &Volume<M>) -> Result<Retained, DeploymentError> {
    let owner = Address::from(&volume.id);
    let (machine, home, name) = match host {
        Host::Local(home) => (&Machine::Local, EngineHome::User(home), None),
        Host::Remote { name, machine, .. } => (machine, EngineHome::System, Some(name)),
    };
    let store = Store { machine, home };
    let prior = state.volumes.named(&owner)?;
    let catalog = store.read(project, observed, &owner).await?;
    let selected = match prior {
        Some((point, held)) => {
            let moved = held.backing.is_some() || point.replica.machine.as_ref() != name;
            RecordError::retained(moved.then(|| format!("moving {owner} to other storage requires a volume transfer")))?;
            let observed = observed.volumes.iter().find(|standing| standing.name == held.volume);
            Selection { original: archived_owner(state, &owner), native: held.volume.clone(), observed }
        }
        None => super::discover(project, observed, state, volume, &Storage::Local(&catalog))?,
    };
    state.volumes.require_exclusive(&owner, &selected.native, None)?;
    let local = catalog.ownership(state, volume, &selected, prior.map(|(_, held)| held))?;
    let standing = docker.volume(&selected.native).await?;
    RecordError::retained(prior.and_then(|(point, held)| held.refusal(point, standing.as_ref())))?;
    super::unchanged(selected.observed, standing.as_ref())?;
    let retained = super::retain(project, docker, selected.native, standing, None, &owner).await?;
    let retained = Retained { local: Some(local), ..retained };
    match catalog.entries.get(&retained.volume) {
        Some(known) if retained.local.as_ref() == Some(known) => {}
        _ => {
            retained.created.ok_or_else(|| refused(&owner, "Docker supplied no creation time to identify this volume"))?;
            machine.write(&store.path(project, &retained.volume), &serde_json::to_vec(&retained)?, 0o600, home.scope().into()).await?;
        }
    }
    Ok(retained)
}

// --- [ACCESS]

pub(crate) async fn review(machine: &Machine, project: &Project, owner: &Address, held: &Retained) -> Result<(), DeploymentError> {
    let receipt = retiring(machine, project, owner, held).await?;
    receipt.is_some().ok_or_else(|| refused(owner, "the machine has no record of this named volume"))
}

pub(crate) async fn retiring(machine: &Machine, project: &Project, owner: &Address, held: &Retained) -> Result<Option<PathBuf>, DeploymentError> {
    let store = Store { machine, home: EngineHome::System };
    let path = store.path(project, &held.volume);
    let Some(bytes) = machine.read(&path, Privilege::Root).await? else { return Ok(None) };
    let receipt: Retained = zirbana::decoding::read(&bytes)?;
    let local = receipt.local.as_ref().filter(|local| Address::from(&local.owner) == *owner);
    (receipt.volume == held.volume && receipt.created == held.created && receipt.backing.is_none() && local.is_some() && held.local.as_ref().is_none_or(|known| Some(known) == local))
        .ok_or_else(|| refused(owner, "the machine no longer records this volume as its own"))?;
    Ok(Some(path))
}

pub(crate) async fn forget(machine: &Machine, project: &Project, owner: &Address, held: &Retained) -> Result<(), DeploymentError> {
    let Some(path) = retiring(machine, project, owner, held).await? else { return Ok(()) };
    Ok(machine.remove(&path, Privilege::Root).await?)
}
