use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, ContainerSummary, ContainerUpdateBody, Network, Volume};
use bollard::query_parameters::{RemoveContainerOptions, WaitContainerOptions};
use futures::{TryStreamExt, future};
use hmac_sha256::Hash;
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use uuid::Uuid;
use zirbana_document::host::paths::RESOURCE_PREFIX;

use crate::endpoint::Docker;
use crate::error::{DockerError, Held, Holder};
use crate::project::{Label, Project, belongs, labelled};
use crate::readiness::{ready_at, ready_existing, wait_ready};
use crate::replacement::{Replacement, exposed, owned, prepare, private, renamed, resumed};
use crate::rollout::{Change, begun, container_labels, gone, identified, inspect_container, named, retired, upload, volume_names};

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
        let sources = changed.flat_map(volume_names);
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

fn prefix(primary: &str) -> String { format!("{RESOURCE_PREFIX}{GROUP}{}.", hex::encode(Hash::hash(primary.as_bytes()))) }

fn staged_prefix(address: &str) -> Option<&str> {
    let (group, _) = address.strip_prefix(RESOURCE_PREFIX)?.strip_prefix(GROUP)?.split_once('.')?;
    address.get(..RESOURCE_PREFIX.len() + GROUP.len() + group.len() + 1)
}

pub(crate) fn receipts<'held>(project: &Project, primary: &str, objects: impl IntoIterator<Item = (&'held str, Option<&'held HashMap<String, String>>)>) -> Result<Vec<Receipt<'held>>, DockerError> {
    recorded(project, &prefix(primary), objects)
}

fn recorded<'held>(project: &Project, prefix: &str, objects: impl IntoIterator<Item = (&'held str, Option<&'held HashMap<String, String>>)>) -> Result<Vec<Receipt<'held>>, DockerError> {
    let (staged, active): (Vec<_>, Vec<_>) = objects
        .into_iter()
        .filter_map(|(address, labels)| {
            let expected = project.container_address(labels)?;
            let durable = [Label::Home, Label::Session, Label::Application, Label::Ingress].into_iter().all(|key| labelled(labels, key).is_none());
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
            match unit {
                Change::Probe { name, id, gate } => wait_ready(docker, name, id, gate.as_ref()).await?,
                Change::Update { name: _, id, body } => docker.update_container(id, *body.clone()).await.map_err(DockerError::from)?,
                Change::Start { id, wanted, update } => {
                    if let Some(body) = update {
                        docker.update_container(id, *body.clone()).await.map_err(DockerError::from)?;
                    }
                    upload(docker, id, &wanted.uploads).await?;
                    begun(docker, wanted, id).await?;
                }
                _ => (),
            }
        }
        let anchor = self.units.iter().enumerate().find_map(|(position, change)| match change {
            Change::Recreate { id, wanted, .. } => Some((position, wanted.name.as_str(), id.as_str())),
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
        let result = Box::pin(async {
            let networks = self.reached(docker).await?;
            let mut prepared = Vec::new();
            for (position, change) in self.units.iter().enumerate() {
                let (wanted, previous) = match change {
                    Change::Create(wanted) => (wanted, None),
                    Change::Recreate { id, wanted, .. } => (wanted, Some(id.as_str())),
                    _ => continue,
                };
                let current = owned(docker, wanted, &wanted.name).await?;
                let active = match previous {
                    Some(id) if current.as_ref().map(|held| held.id.as_str()) != Some(id) => Box::pin(Replacement::new(&wanted.name).restored(docker, wanted, id, current)).await?,
                    _ => current,
                };
                let found = active.as_ref().map(|held| held.id.as_str());
                if found != previous {
                    return Err(DockerError::Held(nev![Held { name: wanted.name.clone(), holder: Holder::Container(found.map(str::to_owned)) }]).into());
                }
                if active.as_ref().is_some_and(crate::replacement::Existing::auto_remove) {
                    return Err(DockerError::Unretainable { name: wanted.name.clone() }.into());
                }
                let mounts = active.as_ref().map_or_default(crate::replacement::Existing::mounts);
                let mut candidate = prepare(docker, wanted, mounts).await?;
                for (name, endpoint) in candidate.body.networking_config.iter_mut().flat_map(|config| config.endpoints_config.iter_mut().flat_map(HashMap::iter_mut)) {
                    endpoint.network_id = networks.get(name.as_str()).cloned();
                }
                candidate.body.labels.get_or_insert_default().insert(Label::Cutover.to_string(), format!("{prefix}{token}.{position}.{total}.{}", wanted.started));
                let early = wanted.started
                    && prepared.is_empty()
                    && active.as_ref().is_some_and(|held| held.can_stage(&candidate.body))
                    && candidate.body.host_config.as_ref().is_none_or(|host| {
                        host.port_bindings.as_ref().is_none_or(HashMap::is_empty)
                            && host.publish_all_ports != Some(true)
                            && host.mounts.as_ref().is_none_or(Vec::is_empty)
                            && host.devices.as_ref().is_none_or(Vec::is_empty)
                            && host.device_requests.as_ref().is_none_or(Vec::is_empty)
                    })
                    && candidate
                        .body
                        .networking_config
                        .iter()
                        .flat_map(|config| config.endpoints_config.iter().flat_map(HashMap::values))
                        .all(|endpoint| endpoint.ipam_config.is_none() && endpoint.mac_address.is_none());
                let exposure = early.then(|| private(&mut candidate.body));
                let live = active.is_some_and(|held| held.running);
                self.preserved(docker, &wanted.body).await?;
                let candidate = candidate.create(docker, &stage(Slot::Incoming, position, &wanted.name)).await?;
                upload(docker, &candidate, &wanted.uploads).await?;
                let (warmed, policy) = match exposure {
                    Some((aliases, policy)) => {
                        begun(docker, wanted, &candidate).await?;
                        if !aliases.is_empty() {
                            exposed(docker, &candidate, &aliases).await?;
                            ready_at(docker, wanted, &candidate).await?;
                        }
                        (true, policy)
                    }
                    None => (false, None),
                };
                prepared.push((position, wanted, candidate, previous, live, warmed, policy));
            }
            for &(position, wanted, _, previous, live, _, _) in prepared.iter().rev() {
                if let Some(previous) = previous {
                    let address = stage(if live { Slot::Running } else { Slot::Stopped }, position, &wanted.name);
                    renamed(docker, previous, &address).await?;
                    docker.stop_container(previous, None).await.map_err(DockerError::from)?;
                }
            }
            for (_, wanted, candidate, _, _, warmed, policy) in &prepared {
                if *warmed {
                    ready_at(docker, wanted, candidate).await?;
                    if let Some(restart_policy) = policy {
                        docker.update_container(candidate, ContainerUpdateBody { restart_policy: Some(restart_policy.clone()), ..ContainerUpdateBody::default() }).await.map_err(DockerError::from)?;
                    }
                } else {
                    begun(docker, wanted, candidate).await?;
                }
            }
            for (_, wanted, candidate, ..) in &prepared {
                renamed(docker, candidate, &wanted.name).await?;
            }
            if let Some((position, name, marker)) = anchor {
                renamed(docker, marker, &stage(Slot::Committed, position, name)).await?;
            }
            Ok::<_, NEVec<DockerError>>(prepared.into_iter().filter_map(|(_, _, _, previous, ..)| previous).collect::<Vec<_>>())
        })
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
        let volumes = volume_names(body).unique().filter_map(|name| self.volumes.get(name));
        for expected in volumes {
            let held = docker.inspect_volume(&expected.name).await?;
            let same = held.driver == expected.driver
                && held.created_at == expected.created_at
                && held.labels == expected.labels
                && held.options == expected.options
                && held.mountpoint == expected.mountpoint;
            same.then_some(()).ok_or_else(|| DockerError::Held(nev![Held { name: expected.name.clone(), holder: Holder::Volume }]))?;
        }
        Ok(())
    }

    async fn recovered(&self, docker: &Docker) -> Result<(), NEVec<DockerError>> {
        let containers = docker.project_containers(&self.project).await.map_err(DockerError::from)?;
        settle(docker, &self.project, &prefix(&self.name), &addresses(&containers)).await
    }
}

pub(crate) fn addresses(containers: &[ContainerSummary]) -> BTreeMap<&str, &ContainerSummary> {
    containers.iter().flat_map(|held| held.names.iter().flatten().map(move |name| (name.trim_start_matches('/'), held))).collect()
}

pub(crate) async fn recover_listed(docker: &Docker, project: &Project, listed: &BTreeMap<&str, &ContainerSummary>) -> Result<(), NEVec<DockerError>> {
    let mut failures = Vec::new();
    for prefix in listed.keys().filter_map(|address| staged_prefix(address)).unique() {
        failures.extend(settle(docker, project, prefix, listed).await.err().into_iter().flatten());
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
    let commits = held.iter().filter(|(receipt, _)| receipt.committed()).collect::<Vec<_>>();
    if let [(commit, marker)] = commits.as_slice() {
        let active = held.iter().filter(|(receipt, _)| receipt.active()).collect::<Vec<_>>();
        let placed = active.iter().map(|(receipt, _)| (receipt.position, receipt.unit)).collect::<BTreeMap<_, _>>();
        let published = held.iter().filter(|(receipt, _)| receipt.previous() || receipt.committed()).all(|(receipt, _)| placed.get(&receipt.position) == Some(&receipt.unit));
        let complete = active.iter().all(|(receipt, _)| receipt.batch.is_none_or(|(total, _)| total == active.len()));
        if !published || !complete || commit.token != *marker || placed.len() != active.len() {
            return Err(DockerError::Unanswered { subject: commit.address.to_owned() }.into());
        }
        let verified = future::join_all(active.into_iter().map(async |(receipt, id)| {
            let current = inspect_container(docker, id).await?;
            let active_container = current
                .filter(|container| {
                    container.id.as_deref() == Some(*id) && named(container) == Some(receipt.unit) && project.container_address(container_labels(container)).as_deref() == Some(receipt.unit)
                })
                .ok_or_else(|| DockerError::Unanswered { subject: receipt.unit.to_owned() })?;
            match receipt.batch {
                Some((_, false)) => Ok(()),
                Some((_, true)) | None => ready_existing(docker, &active_container).await,
            }
        }))
        .await;
        NEVec::try_from_vec(verified.into_iter().filter_map(Result::err).flatten().collect()).map_or(Ok(()), Err)?;
        for (_, id) in held.iter().filter(|(receipt, _)| receipt.slot == Slot::Incoming) {
            retired(docker, id).await?;
        }
        remove_predecessors(docker, marker, held.iter().filter(|(receipt, _)| receipt.previous()).map(|(_, id)| *id)).await?;
    } else if commits.is_empty() {
        let initial = held.iter().all(|(receipt, _)| !receipt.previous());
        let started = held.iter().any(|(receipt, _)| receipt.active());
        if initial && started {
            let distinct = held.iter().map(|(receipt, _)| receipt.position).all_unique() && held.iter().map(|(receipt, _)| receipt.unit).all_unique();
            if !distinct {
                return Err(DockerError::Unanswered { subject: prefix.to_owned() }.into());
            }
            let complete = held.iter().filter(|(receipt, _)| receipt.active()).all(|(receipt, _)| receipt.batch.is_some_and(|(total, _)| total == held.len()));
            if complete {
                for (receipt, id) in held.iter().filter(|(receipt, _)| receipt.slot == Slot::Incoming).sorted_by_key(|(receipt, _)| receipt.position) {
                    renamed(docker, id, receipt.unit).await?;
                }
                return Ok(());
            }
        }
        let ordered = held.iter().sorted_by_key(|(receipt, _)| receipt.position).collect::<Vec<_>>();
        for (_, id) in ordered.iter().rev().copied().filter(|(receipt, _)| matches!(receipt.slot, Slot::Active | Slot::Incoming)) {
            retired(docker, id).await?;
        }
        for (receipt, id) in ordered.into_iter().filter(|(receipt, _)| receipt.previous()) {
            if receipt.slot == Slot::Running {
                let address = format!("{prefix}{}.{}.{}.{}", receipt.token, Slot::Restoring, receipt.position, receipt.unit);
                renamed(docker, id, &address).await?;
            }
            if receipt.running() {
                resumed(docker, id).await?;
            }
            renamed(docker, id, receipt.unit).await?;
        }
    } else {
        return Err(DockerError::Unanswered { subject: prefix.to_owned() }.into());
    }
    Ok(())
}

async fn remove_predecessors<'id>(docker: &Docker, marker: &str, previous: impl IntoIterator<Item = &'id str>) -> Result<(), NEVec<DockerError>> {
    let remove = async |id: &str| {
        let options = RemoveContainerOptions { v: true, ..RemoveContainerOptions::default() };
        match docker.remove_container(id, Some(options.clone())).await {
            Err(Error::DockerResponseServerError { status_code: 409, message }) if message.ends_with(" is already in progress") => {
                let ended = docker.wait_container(id, Some(WaitContainerOptions { condition: "removed".to_owned() })).try_for_each(async |_| Ok(())).await;
                gone(ended.or_else(|refusal| match refusal {
                    Error::DockerContainerWaitError { error: _, code: _ } => Ok(()),
                    other => Err(other),
                }))?;
                gone(docker.remove_container(id, Some(options)).await).map(drop)
            }
            removal => gone(removal).map(drop),
        }
    };
    let removals = future::join_all(previous.into_iter().map(&remove)).await;
    NEVec::try_from_vec(removals.into_iter().filter_map(Result::err).collect()).map_or(Ok(()), Err)?;
    Ok(remove(marker).await?)
}
