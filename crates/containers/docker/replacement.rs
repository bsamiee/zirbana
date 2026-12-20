use core::fmt;
use core::net::IpAddr;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use bollard::models::{
    ContainerCreateBody, ContainerInspectResponse, ContainerSummary, ContainerUpdateBody, EndpointSettings, HostConfig, Mount, MountPoint, MountType, MountVolumeOptions, NetworkConnectRequest,
    NetworkDisconnectRequest, RestartPolicy, RestartPolicyNameEnum,
};
use bollard::query_parameters::{InspectImageOptions, RenameContainerOptions};
use futures::future;
use hmac_sha256::Hash;
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use uuid::Uuid;
use validated::Validated;
use zirbana_document::host::paths::RESOURCE_PREFIX;

use crate::container::Wanted;
use crate::endpoint::Docker;
use crate::error::{DockerError, Held, Holder};
use crate::network::conflicting_ports;
use crate::project::{Label, Project, belongs, labelled, owns_scope};
use crate::readiness::{ready_at, ready_existing};
use crate::rollout::{begun, container_labels, create_with_volumes, discarded, gone, identified, inspect_container, installed, physical, retired, same_revision, upload};

// --- [MODELS] --------------------------------------------------------------------------

pub(crate) struct Replacement {
    incoming: String,
    running: String,
    stopped: String,
}

impl Replacement {
    pub(crate) fn new(name: &str) -> Self {
        let key = hex::encode(Hash::hash(name.as_bytes()));
        Self { incoming: format!("{RESOURCE_PREFIX}cutover.incoming.{key}"), running: format!("{RESOURCE_PREFIX}cutover.running.{key}"), stopped: format!("{RESOURCE_PREFIX}cutover.stopped.{key}") }
    }

    pub(crate) fn incoming(&self) -> &str { &self.incoming }

    pub(crate) fn previous(&self) -> impl Iterator<Item = &str> { [self.running.as_str(), &self.stopped].into_iter() }

    pub(crate) fn names(&self) -> impl Iterator<Item = &str> { self.previous().chain([self.incoming()]) }

    fn receipt(&self, previous: &str, retained: bool, started: bool) -> String { format!("{}.{previous}.{retained}.{started}", self.incoming) }

    fn cutover(&self, receipt: &str, previous: &str) -> Option<(bool, Option<bool>)> {
        let (physical, rest) = receipt.strip_prefix(&self.incoming)?.strip_prefix('.')?.split_once('.')?;
        (physical == previous).then_some(())?;
        match rest.split_once('.') {
            Some((retained, started)) => Some((retained.parse().ok()?, Some(started.parse().ok()?))),
            None => Some((rest.parse().ok()?, None)),
        }
    }

    fn candidate(&self, previous: &str, observed: &Existing) -> bool {
        let labels = container_labels(&observed.inspected);
        match labelled(labels, Label::Cutover) {
            Some(receipt) => self.cutover(receipt, previous).is_some(),
            None => observed.revision,
        }
    }

    pub(crate) async fn restored(&self, docker: &Docker, wanted: &Wanted, id: &str, current: Option<Existing>) -> Result<Option<Existing>, NEVec<DockerError>> {
        let (formerly_running, formerly_stopped) = future::join(owned(docker, wanted, &self.running), owned(docker, wanted, &self.stopped)).await;
        let (running, stopped) = Validated::from(formerly_running).map2(Validated::from(formerly_stopped), |left, right| (left, right)).ok()?;
        let Some((prior, was_running)) = self.predecessor(running, stopped)? else { return Ok(current) };
        if prior.id != id {
            let slot = if was_running { &self.running } else { &self.stopped };
            return Err(held(slot, Some(prior.id)).into());
        }
        if let Some(active) = &current
            && !self.candidate(id, active)
        {
            return Err(held(&wanted.name, Some(active.id.clone())).into());
        }
        self.restore(docker, wanted, id, current.as_ref().map(|entry| entry.id.as_str()), was_running).await?;
        Ok(Some(Existing { running: was_running, ..prior }))
    }

    pub(crate) async fn replaced(&self, docker: &Docker, wanted: &Wanted, id: &str, retain: bool) -> Result<(), NEVec<DockerError>> {
        let (named, preparation, formerly_running, formerly_stopped) =
            future::join4(owned(docker, wanted, &wanted.name), owned(docker, wanted, &self.incoming), owned(docker, wanted, &self.running), owned(docker, wanted, &self.stopped)).await;
        let (canonical, incoming, running, stopped) = Validated::from(named)
            .map4(Validated::from(preparation), Validated::from(formerly_running), Validated::from(formerly_stopped), |live, candidate, left, right| (live, candidate, left, right))
            .ok()?;
        let predecessor = self.predecessor(running, stopped)?;
        let current_id = canonical.as_ref().map(|entry| entry.id.as_str());
        let active = match predecessor {
            Some((prior, was_running)) => {
                if prior.id != id {
                    let slot = if was_running { &self.running } else { &self.stopped };
                    return Err(held(slot, Some(prior.id)).into());
                }
                if let Some(active) = &canonical
                    && !self.candidate(id, active)
                {
                    return Err(held(&wanted.name, Some(active.id.clone())).into());
                }
                let retained = canonical
                    .as_ref()
                    .and_then(|entry| labelled(container_labels(&entry.inspected), Label::Cutover))
                    .and_then(|receipt| self.cutover(receipt, id))
                    .is_some_and(|(kept, _)| kept);
                if let Some(candidate) = canonical.as_ref().filter(|entry| entry.revision) {
                    if let Some(staging) = incoming {
                        discarded(docker, &staging.id).await?;
                    }
                    let result = begun(docker, wanted, &candidate.id).await;
                    return self.settled(docker, wanted, (id, was_running), &candidate.id, (result, retain || retained)).await;
                }
                if (retain || retained)
                    && let Some(current) = current_id
                {
                    return Err(held(&wanted.name, Some(current.to_owned())).into());
                }
                if let Some(staging) = incoming {
                    discarded(docker, &staging.id).await?;
                }
                self.restore(docker, wanted, id, current_id, was_running).await?;
                Some((prior, was_running))
            }
            None => {
                if let Some(candidate) = canonical.as_ref().filter(|entry| entry.id != id && entry.revision && self.candidate(id, entry))
                    && labelled(container_labels(&candidate.inspected), Label::Cutover).is_some()
                {
                    if let Some(staging) = incoming {
                        discarded(docker, &staging.id).await?;
                    }
                    return begun(docker, wanted, &candidate.id).await;
                }
                if current_id.is_some_and(|observed| observed != id) {
                    return Err(held(&wanted.name, current_id.map(str::to_owned)).into());
                }
                if let Some(staging) = incoming {
                    discarded(docker, &staging.id).await?;
                }
                canonical.map(|entry| {
                    let was_running = entry.running;
                    (entry, was_running)
                })
            }
        };
        let Some((previous, was_running)) = active else {
            return if !retain && wanted.body.host_config.as_ref().is_some_and(|host| host.auto_remove == Some(true)) && inspect_container(docker, id).await?.is_none() {
                installed(docker, wanted).await
            } else {
                Err(DockerError::Unanswered { subject: wanted.name.clone() }.into())
            };
        };
        let mut prepared = prepare(docker, wanted, previous.mounts()).await?;
        prepared.body.labels.get_or_insert_default().insert(Label::Cutover.to_string(), self.receipt(&previous.id, retain, wanted.started));
        let early = wanted.started && can_stage(&prepared.body, &previous.inspected);
        if retain && (previous.auto_remove() || previous.running && !early) {
            return Err(DockerError::Unretainable { name: wanted.name.clone() }.into());
        }
        let aliases = early.then(|| private(&mut prepared.body));
        let candidate = prepared.create(docker, &self.incoming).await?;
        let slot = if was_running { &self.running } else { &self.stopped };
        let ready = async {
            upload(docker, &candidate, &wanted.uploads).await?;
            if let Some((networks, _)) = &aliases {
                begun(docker, wanted, &candidate).await?;
                if !networks.is_empty() {
                    exposed(docker, &candidate, networks).await?;
                    ready_at(docker, wanted, &candidate).await?;
                }
            }
            Ok::<_, NEVec<DockerError>>(())
        }
        .await;
        match ready {
            Err(mut failures) => {
                failures.extend(discarded(docker, &candidate).await.err());
                Err(failures)
            }
            Ok(()) => {
                let departed = if previous.auto_remove() { retired(docker, &previous.id).await } else { renamed(docker, &previous.id, slot).await };
                if let Err(failure) = departed {
                    let mut failures = nev![failure];
                    failures.extend(discarded(docker, &candidate).await.err());
                    return Err(failures);
                }
                let result = async {
                    if let Some((_, restart_policy)) = aliases {
                        if restart_policy.is_some() {
                            docker.update_container(&candidate, ContainerUpdateBody { restart_policy, ..ContainerUpdateBody::default() }).await.map_err(DockerError::from)?;
                        }
                        renamed(docker, &candidate, &wanted.name).await?;
                        return Ok(());
                    }
                    if !previous.auto_remove() {
                        gone(docker.stop_container(&previous.id, None).await)?;
                    }
                    renamed(docker, &candidate, &wanted.name).await?;
                    begun(docker, wanted, &candidate).await
                }
                .await;
                match (previous.auto_remove(), result) {
                    (true, Err(mut failures)) => {
                        failures.extend(discarded(docker, &candidate).await.err());
                        Err(failures)
                    }
                    (true, Ok(())) => Ok(()),
                    (false, result) => self.settled(docker, wanted, (&previous.id, was_running), &candidate, (result, retain)).await,
                }
            }
        }
    }

    fn predecessor(&self, running: Option<Existing>, stopped: Option<Existing>) -> Result<Option<(Existing, bool)>, DockerError> {
        match (running, stopped) {
            (Some(prior), None) => Ok(Some((prior, true))),
            (None, Some(prior)) => Ok(Some((prior, false))),
            (None, None) => Ok(None),
            (Some(prior), Some(_)) => Err(held(&self.running, Some(prior.id))),
        }
    }

    async fn settled(
        &self,
        docker: &Docker,
        wanted: &Wanted,
        (previous, running): (&str, bool),
        candidate: &str,
        (result, retain): (Result<(), NEVec<DockerError>>, bool),
    ) -> Result<(), NEVec<DockerError>> {
        match (result, retain) {
            (Ok(()), true) => Ok(()),
            (Ok(()), false) => Ok(retired(docker, previous).await?),
            (Err(mut failures), _) => {
                if let Err(restoring) = self.restore(docker, wanted, previous, Some(candidate), running).await {
                    failures.extend(restoring);
                }
                Err(failures)
            }
        }
    }

    async fn restore(&self, docker: &Docker, wanted: &Wanted, previous: &str, candidate: Option<&str>, running: bool) -> Result<(), NEVec<DockerError>> {
        if let Some(candidate) = candidate {
            retired(docker, candidate).await?;
        }
        renamed(docker, previous, &wanted.name).await?;
        if running { resumed(docker, previous).await } else { Ok(()) }
    }
}

pub(crate) struct Existing {
    pub(crate) id: String,
    pub(crate) running: bool,
    inspected: ContainerInspectResponse,
    revision: bool,
}

pub struct Candidate {
    pub body: ContainerCreateBody,
    inherited: Vec<(String, String)>,
}

impl fmt::Debug for Candidate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Candidate").field("image", &self.body.image).field("inherited", &self.inherited).finish_non_exhaustive()
    }
}

impl Candidate {
    pub async fn create(self, docker: &Docker, name: &str) -> Result<String, NEVec<DockerError>> {
        let Self { body, inherited } = self;
        create_with_volumes(docker, name, body, |mount| {
            mount.volume_options.as_ref().is_some_and(|options| options.no_copy == Some(true))
                && inherited.iter().any(|(source, target)| mount.source.as_ref() == Some(source) && mount.target.as_ref() == Some(target))
        })
        .await
    }
}

impl Existing {
    pub(crate) fn auto_remove(&self) -> bool { self.inspected.host_config.as_ref().is_some_and(|host| host.auto_remove == Some(true)) }

    pub(crate) fn mounts(&self) -> &[MountPoint] { self.inspected.mounts.as_deref().unwrap_or_default() }

    pub(crate) fn can_stage(&self, body: &ContainerCreateBody) -> bool { can_stage(body, &self.inspected) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn owned(docker: &Docker, wanted: &Wanted, name: &str) -> Result<Option<Existing>, DockerError> {
    inspect_container(docker, name)
        .await?
        .map(|container| {
            let actual = container_labels(&container);
            let expected = wanted.body.labels.as_ref();
            if !same_owner(expected, actual) {
                return Err(held(name, container.id));
            }
            let revision = same_revision(wanted, &container);
            let id = container.id.clone().ok_or_else(|| DockerError::Unanswered { subject: name.to_owned() })?;
            let running = container.state.as_ref().is_some_and(|state| state.running == Some(true) || state.restarting == Some(true));
            Ok(Existing { id, running, inspected: container, revision })
        })
        .transpose()
}

pub(crate) fn same_owner(expected: Option<&HashMap<String, String>>, actual: Option<&HashMap<String, String>>) -> bool {
    let same = |key| labelled(actual, key) == labelled(expected, key);
    owns_scope(expected, actual)
        && labelled(expected, Label::Name).is_some()
        && same(Label::Name)
        && same(Label::Application)
        && same(Label::Ingress)
        && (labelled(expected, Label::Application).is_none() || [Label::Session, Label::Home, Label::Engine].into_iter().all(same))
}

fn held(name: &str, id: Option<String>) -> DockerError { DockerError::Held(nev![Held { name: name.to_owned(), holder: Holder::Container(id) }]) }

async fn handover_predecessor(docker: &Docker, slots: &Replacement) -> Result<Option<(ContainerInspectResponse, bool)>, DockerError> {
    let (running, stopped) = future::join(inspect_container(docker, &slots.running), inspect_container(docker, &slots.stopped)).await;
    match (running?, stopped?) {
        (Some(prior), None) => Ok(Some((prior, true))),
        (None, Some(prior)) => Ok(Some((prior, false))),
        (None, None) => Ok(None),
        (Some(prior), Some(_)) => Err(held(&slots.running, prior.id)),
    }
}

fn handover_candidate<'observed>(slots: &Replacement, project: &Project, previous: &ContainerInspectResponse, observed: &'observed ContainerInspectResponse, legacy: bool) -> Option<&'observed str> {
    let previous_id = previous.id.as_deref()?;
    let observed_id = observed.id.as_deref()?;
    let owner = container_labels(observed);
    let retained = labelled(owner, Label::Cutover).map_or(legacy, |receipt| slots.cutover(receipt, previous_id).is_some_and(|(kept, _)| kept));
    (retained && previous_id != observed_id && belongs(owner, project) && same_owner(owner, container_labels(previous))).then_some(observed_id)
}

pub async fn complete_handover(docker: &Docker, project: &Project, name: &str) -> Result<(), DockerError> {
    let slots = Replacement::new(name);
    let Some((prior, _)) = handover_predecessor(docker, &slots).await? else { return Ok(()) };
    let active = inspect_container(docker, name).await?;
    if active.as_ref().and_then(|active| handover_candidate(&slots, project, &prior, active, true)).is_none() {
        return Err(held(name, active.and_then(|entry| entry.id).or(prior.id)));
    }
    retired(docker, physical(&prior, name)?).await
}

pub async fn rollback_handover(docker: &Docker, project: &Project, name: &str) -> Result<(), NEVec<DockerError>> {
    let slots = Replacement::new(name);
    let (prior, active, pending) = future::join3(handover_predecessor(docker, &slots), inspect_container(docker, name), inspect_container(docker, slots.incoming())).await;
    let (prior, active, pending) = Validated::from(prior).map3(Validated::from(active), Validated::from(pending), |prior, active, pending| (prior, active, pending)).ok()?;
    let Some((prior, was_running)) = prior else {
        let cleanup = active.as_ref().zip(pending.as_ref()).and_then(|(previous, staged)| handover_candidate(&slots, project, previous, staged, false));
        return match cleanup {
            Some(candidate) => Ok(retired(docker, candidate).await?),
            None => Ok(()),
        };
    };
    let (observed, canonical) = match (active, pending) {
        (Some(active), None) => (active, true),
        (None, Some(pending)) => (pending, false),
        (Some(active), Some(_)) => return Err(held(name, active.id).into()),
        (None, None) => return Err(held(name, prior.id).into()),
    };
    let candidate = handover_candidate(&slots, project, &prior, &observed, false).ok_or_else(|| held(if canonical { name } else { slots.incoming() }, observed.id.clone()))?;
    let previous = physical(&prior, name)?;
    if canonical {
        renamed(docker, candidate, slots.incoming()).await?;
    }
    if was_running {
        resumed(docker, previous).await?;
    }
    renamed(docker, previous, name).await?;
    Ok(retired(docker, candidate).await?)
}

#[must_use]
pub fn can_stage(candidate: &ContainerCreateBody, previous: &ContainerInspectResponse) -> bool {
    let desired = candidate.host_config.as_ref();
    let requested = candidate.networking_config.as_ref().and_then(|config| config.endpoints_config.as_ref());
    can_run_with(previous, desired, requested, |mounts| {
        desired
            .iter()
            .flat_map(|host| host.mounts.iter().flatten())
            .all(|next| mounts.iter().all(|held| next.read_only == Some(true) && held.rw == Some(false) || !same_storage(next.typ, next.source.as_deref(), held)))
    })
}

#[must_use]
pub fn can_overlap(previous: &ContainerInspectResponse, candidate: &ContainerInspectResponse) -> bool {
    let requested = candidate.network_settings.as_ref().and_then(|config| config.networks.as_ref());
    can_run_with(previous, candidate.host_config.as_ref(), requested, |mounts| {
        candidate.mounts.as_ref().is_some_and(|next| {
            next.iter().all(|next| {
                let typ = next.typ.as_deref().and_then(|typ| typ.parse::<MountType>().ok());
                let source = if typ == Some(MountType::VOLUME) { next.name.as_deref() } else { next.source.as_deref() };
                mounts.iter().all(|held| next.rw == Some(false) && held.rw == Some(false) || !same_storage(typ, source, held))
            })
        })
    })
}

fn can_run_with(
    previous: &ContainerInspectResponse,
    desired: Option<&HostConfig>,
    requested_networks: Option<&HashMap<String, EndpointSettings>>,
    disjoint_storage: impl FnOnce(&[MountPoint]) -> bool,
) -> bool {
    let live = previous.state.as_ref().is_some_and(|state| state.running == Some(true) && state.restarting != Some(true) && state.paused != Some(true));
    let current = previous.host_config.as_ref();
    let automatic = current.is_some_and(|host| host.auto_remove == Some(true)) || desired.is_some_and(|host| host.auto_remove == Some(true));
    let host_network = |host: &HostConfig| host.network_mode.as_deref().is_some_and(|mode| mode == "host" || mode.starts_with("container:"));
    let exclusive_network = current.is_some_and(host_network) || desired.is_some_and(host_network);
    let bound = previous.network_settings.as_ref().and_then(|settings| settings.ports.as_ref());
    let wanted = desired.and_then(|host| host.port_bindings.as_ref());
    let previous_networks = previous.network_settings.as_ref().and_then(|settings| settings.networks.as_ref());
    let reserved = requested_networks.iter().flat_map(|networks| networks.iter()).any(|(network, next)| {
        let Some(held) = previous_networks.and_then(|networks| networks.get(network)) else { return false };
        let request = next.ipam_config.as_ref();
        let matched = |requested: Option<&str>, active: Option<&str>, ip: bool| {
            requested.is_some_and(|need| {
                !need.is_empty()
                    && active.is_some_and(|existing| {
                        if ip {
                            need.parse::<IpAddr>().ok().zip(existing.parse::<IpAddr>().ok()).map_or_else(|| need == existing, |(left, right)| left == right)
                        } else {
                            need.eq_ignore_ascii_case(existing)
                        }
                    })
            })
        };
        matched(request.and_then(|config| config.ipv4_address.as_deref()), held.ip_address.as_deref(), true)
            || matched(request.and_then(|config| config.ipv6_address.as_deref()), held.global_ipv6_address.as_deref(), true)
            || matched(next.mac_address.as_deref(), held.mac_address.as_deref(), false)
    });
    let inherited_mounts = current.is_some_and(|host| host.volumes_from.iter().flatten().next().is_some() || host.binds.iter().flatten().next().is_some())
        || desired.is_some_and(|host| host.volumes_from.iter().flatten().next().is_some() || host.binds.iter().flatten().next().is_some());
    live && !automatic
        && !exclusive_network
        && !inherited_mounts
        && !device_requests_overlap(current, desired)
        && !reserved
        && !conflicting_ports(wanted, bound)
        && !conflicting_ports(wanted, current.and_then(|host| host.port_bindings.as_ref()))
        && previous.mounts.as_deref().is_some_and(disjoint_storage)
}

fn device_requests_overlap(current: Option<&HostConfig>, desired: Option<&HostConfig>) -> bool {
    let (Some(current), Some(desired)) = (current, desired) else { return false };
    let requests = |host: &HostConfig| host.device_requests.as_ref().is_some_and(|devices| !devices.is_empty());
    let mapped = |host: &HostConfig| host.devices.as_ref().is_some_and(|devices| !devices.is_empty());
    (mapped(current) && (mapped(desired) || requests(desired)))
        || (mapped(desired) && requests(current))
        || current.device_requests.iter().flatten().any(|left| {
            desired.device_requests.iter().flatten().any(|right| match (left.device_ids.as_deref(), right.device_ids.as_deref()) {
                (Some(left @ [_, ..]), Some(right @ [_, ..])) => {
                    let uuid = |device: &str| {
                        let device = device.strip_prefix("nvidia.com/gpu=").unwrap_or(device);
                        Uuid::parse_str(device.strip_prefix("GPU-")?).ok()
                    };
                    let left = left.iter().map(|device| uuid(device)).collect::<Option<BTreeSet<_>>>();
                    let right = right.iter().map(|device| uuid(device)).collect::<Option<BTreeSet<_>>>();
                    left.zip(right).is_none_or(|(left, right)| !left.is_disjoint(&right))
                }
                _ => true,
            })
        })
}

fn same_storage(kind: Option<MountType>, source: Option<&str>, held: &MountPoint) -> bool {
    let Some(source) = source else { return false };
    match kind {
        Some(MountType::VOLUME) => held.name.as_deref() == Some(source),
        Some(MountType::BIND) => held.source.as_ref().is_some_and(|held| Path::new(source).starts_with(held) || Path::new(held).starts_with(source)),
        _ => false,
    }
}

pub(crate) fn private(body: &mut ContainerCreateBody) -> (BTreeMap<String, EndpointSettings>, Option<RestartPolicy>) {
    let endpoints = body.networking_config.iter_mut().filter_map(|config| config.endpoints_config.as_mut()).flat_map(HashMap::iter_mut);
    let aliases = endpoints
        .filter_map(|(name, endpoint)| {
            let aliases = endpoint.aliases.take().filter(|aliases| !aliases.is_empty())?;
            let needed = EndpointSettings { aliases: Some(aliases), ..endpoint.clone() };
            Some((name.clone(), needed))
        })
        .collect();
    let policy = body.host_config.as_mut().and_then(|host| host.restart_policy.replace(RestartPolicy { name: Some(RestartPolicyNameEnum::NO), ..RestartPolicy::default() }));
    (aliases, policy)
}

pub(crate) async fn exposed(docker: &Docker, id: &str, networks: &BTreeMap<String, EndpointSettings>) -> Result<(), DockerError> {
    for (network, endpoint) in networks {
        docker.disconnect_network(network, NetworkDisconnectRequest { container: id.to_owned(), force: None }).await?;
        docker.connect_network(network, NetworkConnectRequest { container: id.to_owned(), endpoint_config: Some(endpoint.clone()) }).await?;
    }
    Ok(())
}

pub async fn prepare(docker: &Docker, wanted: &Wanted, previous: &[MountPoint]) -> Result<Candidate, DockerError> {
    let mut body = wanted.body.clone();
    let mut inherited = Vec::new();
    let held = previous.iter().filter(|mount| mount.typ.as_deref() == Some("volume")).filter_map(|mount| Some((mount.name.as_deref()?, mount.destination.as_deref()?, mount.rw)));
    let held = held.collect::<Vec<_>>();
    if !held.is_empty() {
        let mounts = body.host_config.get_or_insert_default().mounts.get_or_insert_default();
        let sources = held.iter().map(|(source, _, _)| *source).collect::<BTreeSet<_>>();
        mounts
            .iter_mut()
            .filter(|mount| mount.typ == Some(MountType::VOLUME) && mount.source.as_deref().is_some_and(|source| sources.contains(source)))
            .for_each(|mount| mount.volume_options.get_or_insert_default().no_copy = Some(true));
        let targets = mounts.iter().filter_map(|mount| mount.target.as_deref()).collect::<BTreeSet<_>>();
        let missing = held.into_iter().filter(|(_, target, _)| !targets.contains(target)).collect::<Vec<_>>();
        if !missing.is_empty() {
            let image = docker.inspect_image(&wanted.image.name, Some(InspectImageOptions { manifests: true, ..InspectImageOptions::default() })).await?;
            let configured = image.config.and_then(|config| config.volumes).into_iter().flatten().collect::<BTreeSet<_>>();
            mounts.extend(missing.into_iter().filter(|(_, target, _)| configured.contains(*target)).map(|(source, target, rw)| {
                inherited.push((source.to_owned(), target.to_owned()));
                Mount {
                    typ: Some(MountType::VOLUME),
                    source: Some(source.to_owned()),
                    target: Some(target.to_owned()),
                    read_only: rw.map(|rw| !rw),
                    volume_options: Some(MountVolumeOptions { no_copy: Some(true), ..MountVolumeOptions::default() }),
                    ..Mount::default()
                }
            }));
        }
    }
    let retained = body.host_config.iter().flat_map(|host| host.mounts.iter().flatten()).filter(|next| previous.iter().any(|attachment| same_storage(next.typ, next.source.as_deref(), attachment)));
    let targets = retained.filter_map(|mount| mount.target.as_deref()).map(Path::new);
    let overlapping = targets.flat_map(|target| wanted.uploads.iter().filter(move |upload| Path::new(upload.path).starts_with(target))).next().map(|upload| upload.path);
    overlapping.map_or(Ok(Candidate { body, inherited }), |path| Err(DockerError::SharedUpload { name: wanted.name.clone(), path }))
}

pub async fn renamed(docker: &Docker, id: &str, name: &str) -> Result<(), DockerError> {
    match docker.rename_container(id, RenameContainerOptions { name: name.to_owned() }).await {
        Ok(()) => Ok(()),
        Err(source) => match inspect_container(docker, id).await {
            Ok(Some(held)) if held.id.as_deref() == Some(id) && crate::rollout::named(&held) == Some(name) => Ok(()),
            _ => Err(source.into()),
        },
    }
}

pub(crate) async fn resumed(docker: &Docker, id: &str) -> Result<(), NEVec<DockerError>> {
    docker.start_container(id, None).await.map_err(DockerError::from)?;
    let observed = docker.inspect_container(id, None).await.map_err(DockerError::from)?;
    ready_existing(docker, &observed).await
}

pub async fn recover_project(docker: &Docker, project: &Project) -> Result<(), NEVec<DockerError>> {
    let containers = docker.project_containers(project).await.map_err(DockerError::from)?;
    let listed = crate::group::addresses(&containers);
    let grouped = crate::group::recover_listed(docker, project, &listed);
    let single = async {
        let expected = |labels| {
            let name = labelled(labels, Label::Name)?;
            if name.starts_with(RESOURCE_PREFIX) { Some(name.to_owned()) } else { project.container_address(labels) }
        };
        let mut failures = Vec::new();
        let candidates = listed
            .iter()
            .filter_map(|(&address, held)| {
                let name = expected(held.labels.as_ref())?;
                let stage = Replacement::new(&name);
                stage.names().any(|slot| slot == address).then_some(name)
            })
            .unique();
        for name in candidates {
            failures.extend(recover_single(docker, &listed, &name).await.err().into_iter().flatten());
        }
        NEVec::try_from_vec(failures).map_or(Ok(()), Err)
    };
    let (grouped, single) = future::join(Box::pin(grouped), single).await;
    let failures = grouped.err().into_iter().flatten().chain(single.err().into_iter().flatten()).collect();
    NEVec::try_from_vec(failures).map_or(Ok(()), Err)
}

async fn recover_single(docker: &Docker, listed: &BTreeMap<&str, &ContainerSummary>, name: &str) -> Result<(), NEVec<DockerError>> {
    let stage = Replacement::new(name);
    let incoming = listed.get(stage.incoming()).copied();
    let previous = match (listed.get(stage.running.as_str()), listed.get(stage.stopped.as_str())) {
        (Some(running), Some(_)) => return Err(held(&stage.running, running.id.clone()).into()),
        (Some(running), None) => Some((*running, true)),
        (None, Some(stopped)) => Some((*stopped, false)),
        (None, None) => None,
    };
    let old = previous.map(|(held, was_running)| identified(held).map(|id| (held, id, was_running))).transpose()?;
    let candidate = match (old, listed.get(name).copied()) {
        (Some((predecessor, prior, _)), Some(active)) => {
            let cutover = labelled(active.labels.as_ref(), Label::Cutover)
                .filter(|_| same_owner(predecessor.labels.as_ref(), active.labels.as_ref()))
                .and_then(|receipt| stage.cutover(receipt, prior));
            let (retain, started) = cutover.ok_or_else(|| held(name, active.id.clone()))?;
            Some((active, retain, started))
        }
        _ => None,
    };
    match (incoming, old) {
        (Some(incoming), Some((old, ..))) if !same_owner(old.labels.as_ref(), incoming.labels.as_ref()) => return Err(held(stage.incoming(), incoming.id.clone()).into()),
        (Some(incoming), _) => retired(docker, identified(incoming)?).await?,
        (None, _) => (),
    }
    match old {
        None => Ok(()),
        Some((_, prior, was_running)) => match candidate {
            Some((_, true, _)) => Ok(()),
            Some((running, false, started)) => {
                let id = identified(running)?;
                let confirmed = match (inspect_container(docker, id).await?, started) {
                    (Some(_), Some(false)) => Ok(()),
                    (Some(observed), _) => ready_existing(docker, &observed).await,
                    (None, _) => Err(DockerError::Unanswered { subject: id.to_owned() }.into()),
                };
                match confirmed {
                    Ok(()) => Ok(retired(docker, prior).await?),
                    Err(mut failures) => {
                        let restored = async {
                            retired(docker, id).await?;
                            renamed(docker, prior, name).await?;
                            if was_running {
                                resumed(docker, prior).await?;
                            }
                            Ok::<_, NEVec<DockerError>>(())
                        }
                        .await;
                        failures.extend(restored.err().into_iter().flatten());
                        Err(failures)
                    }
                }
            }
            None => {
                renamed(docker, prior, name).await?;
                if was_running { resumed(docker, prior).await } else { Ok(()) }
            }
        },
    }
}
