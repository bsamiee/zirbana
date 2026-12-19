use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerCreateBody, ContainerSummary, Network, Volume};
use hmac_sha256::Hash;
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use zirbana_document::{Id, Kind};
use zirbana_plan::OWN;

use crate::convergence::{Change, begun, create, gone, identified, installed, retired, upload};
use crate::endpoint::Docker;
use crate::probe::ready_for;
use crate::project::{Label, Project, belongs, labelled, name};
use crate::replacement::{Replacement, owned, renamed, replacement_body, resumed};
use crate::{DockerError, Held, Holder};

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
            let logical = labelled(labels, Label::Name)?.parse::<Id<{ Kind::Container }>>().ok()?;
            let expected = name(project, logical.name());
            let durable = [Label::Home, Label::Session, Label::Application].into_iter().all(|key| labelled(labels, key).is_none());
            if !durable {
                return None;
            }
            if let Some(staged) = address.strip_prefix(prefix) {
                let (token, rest) = staged.split_once('.')?;
                let (slot, rest) = rest.split_once('.')?;
                let (position, unit) = rest.split_once('.')?;
                let slot = slot.parse::<Slot>().ok().filter(|slot| *slot != Slot::Active)?;
                (expected == unit).then_some(Receipt { address, unit, token, position: position.parse().ok()?, slot })
            } else {
                let (token, position) = labelled(labels, Label::Cutover)?.strip_prefix(prefix)?.split_once('.')?;
                (expected == address).then_some(Receipt { address, unit: address, token, position: position.parse().ok()?, slot: Slot::Active })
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
        let Some((anchor, primary, token)) = anchor else {
            for change in &self.units {
                if let Change::Create(wanted) = change {
                    installed(docker, wanted).await?;
                }
            }
            return Ok(());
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
                if active.as_ref().is_some_and(|held| held.auto_remove) {
                    return Err(DockerError::Unretainable { name: wanted.name.clone() }.into());
                }
                let mut body = match &active {
                    Some(held) => replacement_body(docker, wanted, &held.mounts).await?,
                    None => Box::new(wanted.body.clone()),
                };
                for (name, endpoint) in body.networking_config.iter_mut().flat_map(|config| config.endpoints_config.iter_mut().flat_map(HashMap::iter_mut)) {
                    endpoint.network_id = networks.get(name.as_str()).cloned();
                }
                body.labels.get_or_insert_default().insert(Label::Cutover.to_string(), format!("{prefix}{token}.{position}"));
                let live = active.is_some_and(|held| held.running);
                let candidate = create(docker, &stage(Slot::Incoming, position, &wanted.name), wanted, Some(body)).await?;
                upload(docker, &candidate, &wanted.uploads).await?;
                self.preserved(docker, &wanted.body).await?;
                prepared.push((position, wanted, candidate, previous, live));
            }
            for &(position, wanted, _, previous, live) in prepared.iter().rev() {
                if let Some(previous) = previous {
                    let address = stage(if live { Slot::Running } else { Slot::Stopped }, position, &wanted.name);
                    renamed(docker, previous, &address).await?;
                    docker.stop_container(&address, None).await.map_err(DockerError::from)?;
                }
            }
            for (_, wanted, candidate, _, _) in &prepared {
                begun(docker, wanted, candidate).await?;
            }
            for (_, wanted, candidate, _, _) in &prepared {
                renamed(docker, candidate, &wanted.name).await?;
            }
            renamed(docker, token, &stage(Slot::Committed, anchor, primary)).await?;
            Ok::<_, NEVec<DockerError>>(())
        }
        .await;
        let settled = self.recovered(docker).await;
        match (result, settled) {
            (Ok(()), settled) => settled,
            (Err(failure), Ok(())) => Err(failure),
            (Err(mut failures), Err(settling)) => {
                failures.extend(settling);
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
    if let Some((_, marker)) = held.iter().find(|(receipt, _)| receipt.committed()) {
        for (receipt, id) in &held {
            match receipt.slot {
                Slot::Running | Slot::Stopped | Slot::Restoring => drop(gone(docker.remove_container(id, None).await)?),
                Slot::Incoming => retired(docker, id).await?,
                Slot::Active | Slot::Committed => (),
            }
        }
        gone(docker.remove_container(marker, None).await)?;
    } else {
        let ordered = held.iter().sorted_by_key(|(receipt, _)| receipt.position).collect::<Vec<_>>();
        for (_, id) in ordered.iter().rev().copied().filter(|(receipt, _)| matches!(receipt.slot, Slot::Active | Slot::Incoming)) {
            retired(docker, id).await?;
        }
        for (receipt, id) in ordered.into_iter().filter(|(receipt, _)| receipt.previous()) {
            if receipt.slot == Slot::Running {
                docker.stop_container(receipt.address, None).await.map_err(DockerError::from)?;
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
