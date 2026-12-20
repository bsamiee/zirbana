use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerCreateBody, ContainerSummary, Network, Volume};
use futures::future;
use hmac_sha256::Hash;
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use uuid::Uuid;
use zirbana_plan::folder::OWN;

use crate::rollout::{Change, begun, container_labels, create, gone, identified, inspect_container, named, retired, upload};
use crate::endpoint::Docker;
use crate::readiness::{ready_existing, ready_for};
use crate::project::{Label, Project, belongs, labelled};
use crate::replacement::{Replacement, owned, renamed, replacement_body, resumed};
use crate::error::{DockerError, Held, Holder};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq)]
pub struct ReplacementGroup {
    project: Project,
    name: String,
    units: NEVec<Change>,
    networks: BTreeMap<String, Option<String>>,
    volumes: BTreeMap<String, Volume>,
}

impl ReplacementGroup {
    pub(crate) fn new(project: &Project, name: &str, units: NEVec<Change>, networks: &BTreeMap<&str, &Network>, volumes: &[Volume]) -> Self {
        let changed = units.iter().filter_map(|change| match change {
            Change::Create(wanted) | Change::Recreate { wanted, .. } => Some(&wanted.body),
            _ => None,
        });
        let bridges = changed.clone().flat_map(|body| body.networking_config.iter().flat_map(|config| config.endpoints_config.iter().flat_map(HashMap::keys)));
        let networks = bridges.map(|bridge| (bridge.clone(), networks.get(bridge.as_str()).and_then(|network| network.id.clone()))).collect();
        let sources = changed.flat_map(|body| body.host_config.iter().flat_map(|host| host.mounts.iter().flatten()).filter_map(|mount| mount.source.as_deref()));
        let sources = sources.collect::<BTreeSet<_>>();
        let volumes = volumes.iter().filter(|volume| sources.contains(volume.name.as_str())).map(|volume| (volume.name.clone(), volume.clone())).collect();
        Self { project: project.clone(), name: name.to_owned(), units, networks, volumes }
    }

    #[must_use]
    pub fn name(&self) -> &str { &self.name }

    #[must_use]
    pub fn units(&self) -> &[Change] { self.units.as_ref() }
}

#[derive(Clone, Copy, PartialEq, Eq, derive_more::Display, derive_more::FromStr)]
#[display(rename_all = "lowercase")]
#[from_str(rename_all = "lowercase")]
enum Slot {
    Incoming,
    Running,
    Stopped,
    Restoring,
    Committed,
    Active,
}

pub(crate) struct Receipt<'held> {
    pub(crate) address: &'held str,
    pub(crate) unit: &'held str,
    token: &'held str,
    position: usize,
    slot: Slot,
    batch: Option<(usize, bool)>,
}

impl Receipt<'_> {
    pub(crate) const fn previous(&self) -> bool { matches!(self.slot, Slot::Running | Slot::Stopped | Slot::Restoring) }

    pub(crate) fn active(&self) -> bool { self.slot == Slot::Active }

    pub(crate) fn committed(&self) -> bool { self.slot == Slot::Committed }

    pub(crate) const fn running(&self) -> bool { matches!(self.slot, Slot::Running | Slot::Restoring) }
}

// --- [OBSERVATION] ---------------------------------------------------------------------

const GROUP: &str = "cutover.group.";

fn prefix(primary: &str) -> String { format!("{OWN}{GROUP}{}.", hex::encode(Hash::hash(primary.as_bytes()))) }

fn staged_prefix(address: &str) -> Option<&str> {
    let (group, _) = address.strip_prefix(OWN)?.strip_prefix(GROUP)?.split_once('.')?;
    address.get(..OWN.len() + GROUP.len() + group.len() + 1)
}

pub(crate) fn receipts<'held>(project: &Project, primary: &str, objects: impl IntoIterator<Item = (&'held str, Option<&'held HashMap<String, String>>)>) -> Result<Vec<Receipt<'held>>, DockerError> {
    recorded(project, &prefix(primary), objects)
}

fn recorded<'held>(project: &Project, prefix: &str, objects: impl IntoIterator<Item = (&'held str, Option<&'held HashMap<String, String>>)>) -> Result<Vec<Receipt<'held>>, DockerError> {
    let (staged, active): (Vec<_>, Vec<_>) = objects
        .into_iter()
        .filter_map(|(address, labels)| {
            let expected = project.container_address(labels)?;
            let durable = [Label::Home, Label::Session, Label::Application].into_iter().all(|key| labelled(labels, key).is_none());
            if !durable {
                return None;
            }
            if let Some(staged) = address.strip_prefix(prefix) {
                let (token, rest) = staged.split_once('.')?;
                let (slot, rest) = rest.split_once('.')?;
                let (position, unit) = rest.split_once('.')?;
                let slot = slot.parse::<Slot>().ok().filter(|slot| *slot != Slot::Active)?;
                (expected == unit).then_some(Receipt { address, unit, token, position: position.parse().ok()?, slot, batch: None })
            } else {
                let (token, suffix) = labelled(labels, Label::Cutover)?.strip_prefix(prefix)?.split_once('.')?;
                let (position, batch) = match suffix.split_once('.') {
                    Some((position, batch)) => {
                        let (total, started) = batch.split_once('.')?;
                        (position, Some((total.parse().ok()?, started.parse().ok()?)))
                    }
                    None => (suffix, None),
                };
                (expected == address).then_some(Receipt { address, unit: address, token, position: position.parse().ok()?, slot: Slot::Active, batch })
            }
        })
        .partition(|receipt| !receipt.active());
    match staged.first().map(|receipt| receipt.token) {
        Some(token) if staged.iter().all(|receipt| receipt.token == token) => Ok(staged.into_iter().chain(active.into_iter().filter(|receipt| receipt.token == token)).collect()),
        None => Ok(Vec::new()),
        Some(held) => Err(DockerError::Held(nev![Held { name: prefix.to_owned(), holder: Holder::Container(Some(held.to_owned())) }])),
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ReplacementGroup {
    pub(crate) async fn applied(&self, docker: &Docker) -> Result<(), NEVec<DockerError>> {
        self.recovered(docker).await?;
        for unit in &self.units {
            if let Change::Probe { name, id, gate } = unit {
                ready_for(docker, name, id, gate).await?;
            }
        }
        let anchor = self.units.iter().enumerate().find_map(|(position, change)| match change {
            Change::Recreate { id, wanted } => Some((position, wanted.name.as_str(), id.as_str())),
            _ => None,
        });
        let total = self.units.iter().filter(|change| matches!(change, Change::Create(_) | Change::Recreate { .. })).count();
        if total == 0 {
            return Ok(());
        }
        let transaction;
        let token = match anchor {
            Some((_, _, id)) => id,
            None => {
                transaction = Uuid::new_v4().simple().to_string();
                &transaction
            }
        };
        let prefix = prefix(&self.name);
        let stage = |slot: Slot, position: usize, unit: &str| format!("{prefix}{token}.{slot}.{position}.{unit}");
        let result = async {
            let networks = self.reached(docker).await?;
            let mut prepared = Vec::new();
            for (position, change) in self.units.iter().enumerate() {
                let (wanted, previous) = match change {
                    Change::Create(wanted) => (wanted, None),
                    Change::Recreate { id, wanted } => (wanted, Some(id.as_str())),
                    _ => continue,
                };
                let current = owned(docker, wanted, &wanted.name).await?;
                let active = match previous {
                    Some(id) if current.as_ref().map(|held| held.id.as_str()) != Some(id) => Replacement::new(&wanted.name).restored(docker, wanted, id, current).await?,
                    _ => current,
                };
                let found = active.as_ref().map(|held| held.id.as_str());
                if found != previous {
                    return Err(DockerError::Held(nev![Held { name: wanted.name.clone(), holder: Holder::Container(found.map(str::to_owned)) }]).into());
                }
                if active.as_ref().is_some_and(crate::replacement::Existing::auto_remove) {
                    return Err(DockerError::Unretainable { name: wanted.name.clone() }.into());
                }
                let mut body = match &active {
                    Some(held) => replacement_body(docker, wanted, held.mounts()).await?,
                    None => Box::new(wanted.body.clone()),
                };
                for (name, endpoint) in body.networking_config.iter_mut().flat_map(|config| config.endpoints_config.iter_mut().flat_map(HashMap::iter_mut)) {
                    endpoint.network_id = networks.get(name.as_str()).cloned();
                }
                body.labels.get_or_insert_default().insert(Label::Cutover.to_string(), format!("{prefix}{token}.{position}.{total}.{}", wanted.started));
                let live = active.is_some_and(|held| held.running);
                self.preserved(docker, &wanted.body).await?;
                let candidate = create(docker, &stage(Slot::Incoming, position, &wanted.name), *body).await?;
                upload(docker, &candidate, &wanted.uploads).await?;
                prepared.push((position, wanted, candidate, previous, live));
            }
            for &(position, wanted, _, previous, live) in prepared.iter().rev() {
                if let Some(previous) = previous {
                    let address = stage(if live { Slot::Running } else { Slot::Stopped }, position, &wanted.name);
                    renamed(docker, previous, &address).await?;
                    docker.stop_container(previous, None).await.map_err(DockerError::from)?;
                }
            }
            for (_, wanted, candidate, _, _) in &prepared {
                begun(docker, wanted, candidate).await?;
            }
            for (_, wanted, candidate, _, _) in &prepared {
                renamed(docker, candidate, &wanted.name).await?;
            }
            if let Some((position, name, marker)) = anchor {
                renamed(docker, marker, &stage(Slot::Committed, position, name)).await?;
            }
            Ok::<_, NEVec<DockerError>>(prepared.into_iter().filter_map(|(_, _, _, previous, _)| previous).collect::<Vec<_>>())
        }
        .await;
        match (result, anchor) {
            (Ok(previous), Some((_, _, marker))) => remove_predecessors(docker, marker, previous.into_iter().filter(|id| *id != marker)).await,
            (Ok(_), None) => Ok(()),
            (Err(mut failures), _) => {
                failures.extend(self.recovered(docker).await.err().into_iter().flatten());
                Err(failures)
            }
        }
    }

    async fn reached(&self, docker: &Docker) -> Result<BTreeMap<&str, String>, DockerError> {
        let mut networks = BTreeMap::new();
        for (name, expected) in &self.networks {
            let held = docker.inspect_network(name, None).await?;
            let id = held.id.ok_or_else(|| DockerError::Unanswered { subject: name.clone() })?;
            let owned = belongs(held.labels.as_ref(), &self.project) && expected.as_ref().is_none_or(|expected| expected == &id);
            owned.then_some(()).ok_or_else(|| DockerError::Held(nev![Held { name: name.clone(), holder: Holder::Network(Some(id.clone())) }]))?;
            networks.insert(name.as_str(), id);
        }
        Ok(networks)
    }

    async fn preserved(&self, docker: &Docker, body: &ContainerCreateBody) -> Result<(), DockerError> {
        let mounts = body.host_config.iter().flat_map(|host| host.mounts.iter().flatten()).filter_map(|mount| mount.source.as_ref());
        let volumes = mounts.filter_map(|name| self.volumes.get(name)).collect::<Vec<_>>();
        for expected in volumes {
            let held = docker.inspect_volume(&expected.name).await?;
            let same = held.driver == expected.driver && held.created_at == expected.created_at && held.labels == expected.labels;
            same.then_some(()).ok_or_else(|| DockerError::Held(nev![Held { name: expected.name.clone(), holder: Holder::Volume }]))?;
        }
        Ok(())
    }

    async fn recovered(&self, docker: &Docker) -> Result<(), NEVec<DockerError>> {
        let containers = docker.project_containers(&self.project).await.map_err(DockerError::from)?;
        settle(docker, &self.project, &prefix(&self.name), &addresses(&containers)).await
    }
}

fn addresses(containers: &[ContainerSummary]) -> BTreeMap<&str, &ContainerSummary> {
    containers.iter().flat_map(|held| held.names.iter().flatten().map(move |name| (name.trim_start_matches('/'), held))).collect()
}

pub async fn recover_groups(docker: &Docker, project: &Project) -> Result<(), NEVec<DockerError>> {
    let containers = docker.project_containers(project).await.map_err(DockerError::from)?;
    let listed = addresses(&containers);
    let mut failures = Vec::new();
    for prefix in listed.keys().filter_map(|address| staged_prefix(address)).unique() {
        failures.extend(settle(docker, project, prefix, &listed).await.err().into_iter().flatten());
    }
    NEVec::try_from_vec(failures).map_or(Ok(()), Err)
}

async fn settle(docker: &Docker, project: &Project, prefix: &str, listed: &BTreeMap<&str, &ContainerSummary>) -> Result<(), NEVec<DockerError>> {
    let observed = recorded(project, prefix, listed.iter().map(|(&address, held)| (address, held.labels.as_ref())))?;
    let held = observed
        .into_iter()
        .map(|receipt| {
            let id = listed.get(receipt.address).ok_or_else(|| DockerError::Unanswered { subject: receipt.address.to_owned() }).and_then(|held| identified(held))?;
            Ok::<_, DockerError>((receipt, id))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if let Some((commit, marker)) = held.iter().find(|(receipt, _)| receipt.committed()) {
        let active = held.iter().filter(|(receipt, _)| receipt.active()).collect::<Vec<_>>();
        let placed = active.iter().map(|(receipt, _)| receipt.position).collect::<BTreeSet<_>>();
        let published = held.iter().filter(|(receipt, _)| receipt.previous() || receipt.committed()).all(|(receipt, _)| placed.contains(&receipt.position));
        let complete = active.iter().all(|(receipt, _)| receipt.batch.is_none_or(|(total, _)| total == active.len()));
        if !published || !complete || !placed.contains(&commit.position) || placed.len() != active.len() {
            return Err(DockerError::Unanswered { subject: commit.address.to_owned() }.into());
        }
        let verified = future::join_all(active.into_iter().map(async |(receipt, id)| {
            let observed = inspect_container(docker, id).await?;
            let observed = observed
                .filter(|container| container.id.as_deref() == Some(*id) && named(container) == Some(receipt.unit) && belongs(container_labels(container), project))
                .ok_or_else(|| DockerError::Unanswered { subject: receipt.unit.to_owned() })?;
            match receipt.batch {
                Some((_, false)) => Ok(()),
                Some((_, true)) | None => ready_existing(docker, &observed).await,
            }
        }))
        .await;
        NEVec::try_from_vec(verified.into_iter().filter_map(Result::err).flatten().collect()).map_or(Ok(()), Err)?;
        for (_, id) in held.iter().filter(|(receipt, _)| receipt.slot == Slot::Incoming) {
            retired(docker, id).await?;
        }
        remove_predecessors(docker, marker, held.iter().filter(|(receipt, _)| receipt.previous()).map(|(_, id)| *id)).await?;
    } else {
        let ordered = held.iter().sorted_by_key(|(receipt, _)| receipt.position).collect::<Vec<_>>();
        for (_, id) in ordered.iter().rev().copied().filter(|(receipt, _)| matches!(receipt.slot, Slot::Active | Slot::Incoming)) {
            retired(docker, id).await?;
        }
        for (receipt, id) in ordered.into_iter().filter(|(receipt, _)| receipt.previous()) {
            if receipt.slot == Slot::Running {
                docker.stop_container(id, None).await.map_err(DockerError::from)?;
                let address = format!("{prefix}{}.{}.{}.{}", receipt.token, Slot::Restoring, receipt.position, receipt.unit);
                renamed(docker, id, &address).await?;
            }
            if receipt.running() {
                resumed(docker, id, receipt.unit, None).await?;
            }
            renamed(docker, id, receipt.unit).await?;
        }
    }
    Ok(())
}


async fn remove_predecessors<'id>(docker: &Docker, marker: &str, previous: impl IntoIterator<Item = &'id str>) -> Result<(), NEVec<DockerError>> {
    let removals = future::join_all(previous.into_iter().map(async |id| gone(docker.remove_container(id, None).await).map(drop))).await;
    NEVec::try_from_vec(removals.into_iter().filter_map(Result::err).collect()).map_or(Ok(()), Err)?;
    Ok(gone(docker.remove_container(marker, None).await).map(drop)?)
}
