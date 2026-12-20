use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use bollard::models::{
    ContainerCreateBody, ContainerInspectResponse, ContainerUpdateBody, EndpointSettings, HostConfig, Mount, MountPoint, MountType, MountVolumeOptions, NetworkConnectRequest,
    NetworkDisconnectRequest, RestartPolicy, RestartPolicyNameEnum,
};
use bollard::query_parameters::{InspectImageOptions, RenameContainerOptions};
use futures::future;
use hmac_sha256::Hash;
use nonempty_collections::{NEVec, nev};
use validated::Validated;
use zirbana_plan::folder::OWN;

use crate::container::Wanted;
use crate::rollout::{begun, container_labels, create, discarded, gone, inspect_container, installed, retired, same_revision, upload};
use crate::endpoint::Docker;
use crate::network::conflicting_ports;
use crate::readiness::{ready_at, recorded_gate, wait_ready};
use crate::project::{Label, belongs, labelled};
use crate::error::{DockerError, Held, Holder};
use crate::project::Project;

// --- [MODELS] --------------------------------------------------------------------------

pub(crate) struct Replacement {
    incoming: String,
    running: String,
    stopped: String,
}

impl Replacement {
    pub(crate) fn new(name: &str) -> Self {
        let key = hex::encode(Hash::hash(name.as_bytes()));
        Self { incoming: format!("{OWN}cutover.incoming.{key}"), running: format!("{OWN}cutover.running.{key}"), stopped: format!("{OWN}cutover.stopped.{key}") }
    }

    pub(crate) fn incoming(&self) -> &str { &self.incoming }

    pub(crate) fn previous(&self) -> impl Iterator<Item = &str> { [self.running.as_str(), &self.stopped].into_iter() }

    pub(crate) fn names(&self) -> impl Iterator<Item = &str> { self.previous().chain([self.incoming()]) }

    pub(crate) async fn restored(&self, docker: &Docker, wanted: &Wanted, id: &str, current: Option<Existing>) -> Result<Option<Existing>, NEVec<DockerError>> {
        let (formerly_running, formerly_stopped) = future::join(owned(docker, wanted, &self.running), owned(docker, wanted, &self.stopped)).await;
        let (running, stopped) = Validated::from(formerly_running).map2(Validated::from(formerly_stopped), |left, right| (left, right)).ok()?;
        let Some((prior, was_running)) = self.predecessor(running, stopped)? else { return Ok(current) };
        if prior.id != id {
            return Err(held(&wanted.name, Some(prior.id)).into());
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
                if let Some(staging) = incoming {
                    discarded(docker, &staging.id).await?;
                }
                if let Some(candidate) = canonical.as_ref().filter(|entry| entry.revision) {
                    let result = begun(docker, wanted, &candidate.id).await;
                    return match retain {
                        true => result,
                        false => self.settled(docker, wanted, (id, was_running), &candidate.id, (result, false)).await,
                    };
                }
                if retain && let Some(current) = current_id {
                    return Err(held(&wanted.name, Some(current.to_owned())).into());
                }
                self.restore(docker, wanted, id, current_id, was_running).await?;
                Some((prior, was_running))
            }
            None => {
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
            return match !retain && wanted.body.host_config.as_ref().is_some_and(|host| host.auto_remove == Some(true)) && inspect_container(docker, id).await?.is_none() {
                true => installed(docker, wanted).await,
                false => Err(DockerError::Unanswered { subject: wanted.name.clone() }.into()),
            };
        };
        let mut body = replacement_body(docker, wanted, previous.mounts()).await?;
        let early = wanted.started && can_stage(&body, &previous.inspected);
        if retain && previous.running && !early {
            return Err(DockerError::Unretainable { name: wanted.name.clone() }.into());
        }
        let aliases = early.then(|| private(&mut body));
        let candidate = create(docker, &self.incoming, *body).await?;
        let slot = if was_running { &self.running } else { &self.stopped };
        let ready = async {
            upload(docker, &candidate, &wanted.uploads).await?;
            if let Some((networks, _)) = &aliases {
                begun(docker, wanted, &candidate).await?;
                exposed(docker, &candidate, networks).await?;
                ready_at(docker, wanted, &candidate).await?;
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
                let departed = match previous.auto_remove() {
                    true => retired(docker, &previous.id).await,
                    false => renamed(docker, &previous.id, slot).await,
                };
                if let Err(failure) = departed {
                    let mut failures = nev![failure];
                    failures.extend(discarded(docker, &candidate).await.err());
                    return Err(failures);
                }
                let result = async {
                    if let Some((_, restart_policy)) = aliases {
                        docker.update_container(&candidate, ContainerUpdateBody { restart_policy, ..ContainerUpdateBody::default() }).await.map_err(DockerError::from)?;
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
        if running {
            resumed(docker, previous, &wanted.name, Some(wanted)).await?;
        }
        Ok(renamed(docker, previous, &wanted.name).await?)
    }
}

pub(crate) struct Existing {
    pub(crate) id: String,
    pub(crate) running: bool,
    inspected: ContainerInspectResponse,
    revision: bool,
}

impl Existing {
    pub(crate) fn auto_remove(&self) -> bool { self.inspected.host_config.as_ref().is_some_and(|host| host.auto_remove == Some(true)) }

    pub(crate) fn mounts(&self) -> &[MountPoint] { self.inspected.mounts.as_deref().unwrap_or_default() }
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
    [Label::Project, Label::Name].into_iter().all(|key| labelled(expected, key).is_some() && same(key))
        && labelled(actual, Label::Home).is_none_or(|owner| labelled(expected, Label::Home) == Some(owner))
        && same(Label::Application)
        && same(Label::Ingress)
        && (labelled(expected, Label::Application).is_none() || [Label::Session, Label::Home, Label::Engine].into_iter().all(same))
}

fn held(name: &str, id: Option<String>) -> DockerError { DockerError::Held(nev![Held { name: name.to_owned(), holder: Holder::Container(id) }]) }

pub async fn complete_handover(docker: &Docker, project: &Project, name: &str) -> Result<(), DockerError> {
    let slots = Replacement::new(name);
    let (running, stopped) = future::try_join(inspect_container(docker, &slots.running), inspect_container(docker, &slots.stopped)).await?;
    let prior = match (running, stopped) {
        (Some(prior), None) | (None, Some(prior)) => prior,
        (None, None) => return Ok(()),
        (Some(prior), Some(_)) => return Err(held(name, prior.id)),
    };
    let Some(active) = inspect_container(docker, name).await? else { return Err(held(name, prior.id)) };
    let owner = container_labels(&active);
    let identity = prior.id.clone().filter(|id| Some(id) != active.id.as_ref() && belongs(owner, project) && same_owner(owner, container_labels(&prior)));
    retired(docker, &identity.ok_or_else(|| held(name, prior.id))?).await
}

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
    let bound = previous.network_settings.as_ref().and_then(|settings| settings.ports.as_ref()).or_else(|| current?.port_bindings.as_ref());
    let wanted = desired.and_then(|host| host.port_bindings.as_ref());
    let previous_networks = previous.network_settings.as_ref().and_then(|settings| settings.networks.as_ref());
    let reserved = requested_networks.iter().flat_map(|networks| networks.iter()).any(|(network, next)| {
        let Some(held) = previous_networks.and_then(|networks| networks.get(network)) else { return false };
        let request = next.ipam_config.as_ref();
        let matched = |desired: Option<&str>, current: Option<&str>| desired.is_some_and(|need| !need.is_empty() && Some(need) == current);
        matched(request.and_then(|config| config.ipv4_address.as_deref()), held.ip_address.as_deref())
            || matched(request.and_then(|config| config.ipv6_address.as_deref()), held.global_ipv6_address.as_deref())
            || matched(next.mac_address.as_deref(), held.mac_address.as_deref())
    });
    let inherited_mounts = current.is_some_and(|host| host.volumes_from.iter().flatten().next().is_some() || host.binds.iter().flatten().next().is_some())
        || desired.is_some_and(|host| host.volumes_from.iter().flatten().next().is_some() || host.binds.iter().flatten().next().is_some());
    live && !automatic
        && !exclusive_network
        && !inherited_mounts
        && !device_requests_overlap(current, desired)
        && !reserved
        && !conflicting_ports(wanted, bound)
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
                (Some(left @ [_, ..]), Some(right @ [_, ..])) => left.iter().any(|device| right.contains(device)),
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

fn private(body: &mut ContainerCreateBody) -> (HashMap<String, EndpointSettings>, Option<RestartPolicy>) {
    let endpoints = body.networking_config.iter_mut().filter_map(|config| config.endpoints_config.as_mut()).flat_map(HashMap::iter_mut);
    let aliases = endpoints
        .filter_map(|(name, endpoint)| {
            let aliases = endpoint.aliases.take()?;
            let needed = EndpointSettings { aliases: Some(aliases), ..endpoint.clone() };
            Some((name.clone(), needed))
        })
        .collect();
    let policy = body.host_config.as_mut().and_then(|host| host.restart_policy.replace(RestartPolicy { name: Some(RestartPolicyNameEnum::NO), ..RestartPolicy::default() }));
    (aliases, policy)
}

async fn exposed(docker: &Docker, id: &str, networks: &HashMap<String, EndpointSettings>) -> Result<(), DockerError> {
    for (network, endpoint) in networks {
        docker.disconnect_network(network, NetworkDisconnectRequest { container: id.to_owned(), force: None }).await?;
        docker.connect_network(network, NetworkConnectRequest { container: id.to_owned(), endpoint_config: Some(endpoint.clone()) }).await?;
    }
    Ok(())
}

pub async fn replacement_body(docker: &Docker, wanted: &Wanted, previous: &[MountPoint]) -> Result<Box<ContainerCreateBody>, DockerError> {
    let mut body = Box::new(wanted.body.clone());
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
        let inherited = held.into_iter().filter(|(_, target, _)| !targets.contains(target)).collect::<Vec<_>>();
        if !inherited.is_empty() {
            let image = docker.inspect_image(&wanted.image.name, None::<InspectImageOptions>).await?;
            let configured = image.config.and_then(|config| config.volumes).into_iter().flatten().collect::<BTreeSet<_>>();
            mounts.extend(inherited.into_iter().filter(|(_, target, _)| configured.contains(*target)).map(|(source, target, rw)| Mount {
                typ: Some(MountType::VOLUME),
                source: Some(source.to_owned()),
                target: Some(target.to_owned()),
                read_only: rw.map(|rw| !rw),
                volume_options: Some(MountVolumeOptions { no_copy: Some(true), ..MountVolumeOptions::default() }),
                ..Mount::default()
            }));
        }
    }
    let retained = body.host_config.iter().flat_map(|host| host.mounts.iter().flatten()).filter(|next| previous.iter().any(|held| same_storage(next.typ, next.source.as_deref(), held)));
    let targets = retained.filter_map(|mount| mount.target.as_deref()).map(Path::new);
    let overlapping = targets.flat_map(|target| wanted.uploads.iter().filter(move |upload| Path::new(upload.path).starts_with(target))).next().map(|upload| upload.path);
    overlapping.map_or(Ok(body), |path| Err(DockerError::SharedUpload { name: wanted.name.clone(), path }))
}

pub(crate) async fn renamed(docker: &Docker, id: &str, name: &str) -> Result<(), DockerError> {
    match docker.rename_container(id, RenameContainerOptions { name: name.to_owned() }).await {
        Ok(()) => Ok(()),
        Err(source) => match inspect_container(docker, id).await {
            Ok(Some(held)) if held.id.as_deref() == Some(id) && crate::rollout::named(&held) == Some(name) => Ok(()),
            _ => Err(source.into()),
        },
    }
}

pub(crate) async fn resumed(docker: &Docker, id: &str, name: &str, desired: Option<&Wanted>) -> Result<(), NEVec<DockerError>> {
    let observed = docker.inspect_container(id, None).await.map_err(DockerError::from)?;
    let labels = container_labels(&observed);
    let probe = recorded_gate(name, labels)?
        .or_else(|| desired.filter(|wanted| labelled(wanted.body.labels.as_ref(), Label::Readiness) == labelled(labels, Label::Readiness)).and_then(|wanted| wanted.gate.clone()));
    if probe.is_none() && labelled(labels, Label::Readiness).is_some() {
        return Err(DockerError::Unready { name: name.to_owned(), reason: crate::error::Unready::Unprobed }.into());
    }
    docker.start_container(id, None).await.map_err(DockerError::from)?;
    wait_ready(docker, name, id, probe.as_ref()).await
}
