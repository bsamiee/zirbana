use core::iter;
use core::net::IpAddr;
use std::collections::BTreeSet;

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType, MountVolumeOptions, RestartPolicy, RestartPolicyNameEnum};
use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana::container::Container;
use zirbana::errors::{Site, repeated};
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget};
use zirbana_docker::ports::{PublishedPort, publish, requested};
use zirbana_docker::projects::Observation;
use zirbana_docker::{ContainerSpec, Gateway, Label, Owner, Project, ProjectClient, SharedNetwork, containers};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::services::Instance;
use zirbana_postgres::docker::Storage;
use zirbana_service_manager::supervision::{Logs, Stop};

use super::ServiceTarget;
use super::operations::Installing;
use super::traefik::Front;
use crate::DeploymentError;
use crate::containers::Base;
use crate::host::ownership::{Component, NAMESPACE, ServiceRole, WorkloadLabel, labelled, network_alias};
use crate::state::record::MemberRecord;
use crate::state::release::Replica;
use crate::state::volumes::{MountPoint, StoredVolume, VolumeKey, VolumeSource};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) struct ServiceHost<'host> {
    pub(crate) gateway: Gateway,
    pub(crate) storage: Storage = Storage::Durable,
    pub(crate) session: Option<&'host Owner> = None,
    pub(crate) fronts: &'host [Front<'host>] = &[],
    pub(crate) addresses: &'host [IpAddr] = &[],
    pub(crate) unencrypted: &'host BTreeSet<IpAddr> = const { &BTreeSet::new() },
}

impl ServiceHost<'_> {
    pub(super) fn container(
        &self,
        docker: &ProjectClient,
        (instance, server): (&Name, Option<(ServiceEngine, MemberRecord<'_>)>),
        networks: NEVec<String>,
        peers: Vec<SharedNetwork>,
        container: ContainerSpec,
    ) -> Result<ContainerSpec, DeploymentError> {
        let (Self { gateway, storage, session, addresses, unencrypted, .. }, project) = (*self, &docker.project);
        let volume = server.and_then(|(_, held)| held.member.volume.as_ref());
        let body = container.body.0;
        let host = body.host_config.unwrap_or_default();
        let role = if server.is_some() { ServiceRole::Server } else { ServiceRole::Pooler };
        let is_abandoned = storage == Storage::Memory || storage == Storage::Unsynced && role == ServiceRole::Pooler;
        let mounted = |mount: Mount| match volume {
            Some(VolumeSource { volume, subpath, .. }) if mount.typ == Some(MountType::VOLUME) => {
                let options = MountVolumeOptions { subpath: subpath.clone(), ..mount.volume_options.unwrap_or_default() };
                Mount { source: Some(volume.clone()), volume_options: Some(options), ..mount }
            }
            _ => mount,
        };
        let fronts = server.iter().flat_map(|(_, held)| held.member.fronts.values()).collect::<BTreeSet<_>>();
        let bindings = requested(Some(&host)).filter(|binding| binding.port.is_some()).flat_map(|binding| {
            let reached = addresses.iter().filter(|_| binding.port.is_none_or(|port| !fronts.contains(&port)));
            iter::once(binding).chain(reached.map(move |&address| PublishedPort { address: Some(address), ..binding })).collect_vec()
        });
        let tls = server.and_then(|(engine, held)| engine.tls_port().and_then(|port| Some((port, *held.member.ports.get(&port)?))));
        let encrypted = tls.into_iter().cartesian_product(unencrypted).map(|((port, number), &address)| PublishedPort::tcp(port, address, Some(number)));
        let port_bindings = publish(bindings.chain(encrypted).sorted_unstable().dedup());
        let mounts = host.mounts.map(|mounts| mounts.into_iter().map(mounted).collect());
        let (auto_remove, restart_policy) = match (session, storage) {
            (Some(_), _) | (None, Storage::Memory) => (Some(true), None),
            (None, Storage::Unsynced) => (None, Some(RestartPolicy { name: Some(RestartPolicyNameEnum::NO), ..RestartPolicy::default() })),
            (None, Storage::Durable) => (host.auto_remove, host.restart_policy),
        };
        let body = ContainerCreateBody {
            labels: Some(server.map(|(engine, _)| (NAMESPACE.key(WorkloadLabel::ServiceEngine), engine.to_string())).into_iter().collect()),
            stop_timeout: is_abandoned.then_some(1).or(body.stop_timeout).or_else(|| i64::try_from(Stop::GRACE.as_secs()).ok()),
            host_config: Some(HostConfig { mounts, port_bindings: (!port_bindings.is_empty()).then_some(port_bindings), auto_remove, restart_policy, ..host }),
            ..body
        };
        let base = Base {
            component: Component::Service { instance: instance.clone(), role },
            gateway,
            networks,
            alias: Some(network_alias(project, &container.identity)),
            shared: peers,
            logs: Logs::default(),
            memory: server.and_then(|(_, held)| held.instance.memory),
            cpus: server.and_then(|(_, held)| held.instance.cpus),
        };
        let existing_volumes = volume.into_iter().map(|source| source.volume.clone()).collect();
        base.finish(project, ContainerSpec { owner: session.or(project.owner.as_ref()).cloned(), body: body.into(), existing_volumes, ..container })
    }
}

pub(crate) struct ServiceInstance<'record> {
    pub(super) stored: MemberRecord<'record>,
    pub(crate) container: ContainerSpec,
    pub(super) server: Installing,
}

impl ServiceInstance<'_> {
    pub(super) fn address(&self) -> Address { self.stored.instance.address(self.stored.name) }

    pub(super) async fn pending_restart(&self, docker: &ProjectClient, observed: &Observation) -> Result<Option<String>, DeploymentError> {
        let Some((configuration, _)) = &self.server.postgres else { return Ok(None) };
        let server = ServiceTarget { docker, stored: self.stored }.postgres()?;
        Ok(server.needs_restart(&self.container, configuration, observed).await?)
    }

    pub(super) fn mounted(&self) -> Vec<(VolumeKey, StoredVolume)> {
        let MemberRecord { stored, machine, member } = self.stored;
        let replica = Replica { owner: self.address(), target: machine.cloned().map(ComputeTarget::Machine), number: None };
        let keeps_volumes = member.volume.is_none() && stored.instance.keeps_data();
        let mounts = self.container.body.host_config.iter().filter(|_| keeps_volumes).flat_map(|host| host.mounts.iter().flatten());
        let mounts = mounts.filter(|mount| mount.typ == Some(MountType::VOLUME)).filter_map(|mount| Some((mount.target.clone()?, mount.source.clone()?)));
        mounts.map(|(path, volume)| (MountPoint { replica: replica.clone(), path }.into(), StoredVolume::in_docker(volume, None))).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn within<'owner>(session: Option<&'owner Owner>, server: Option<&containers::Container>) -> Option<&'owner Owner> {
    session.filter(|_| server.is_none_or(|held| labelled(held.labels(), Label::Session).is_some()))
}

pub(super) fn check_names<'declared>(project: &Project, declared: &[Container], servers: impl IntoIterator<Item = &'declared Instance>) -> Result<(), PlanError> {
    let declared = declared.iter().map(|container| (container.id.name(), Site::from(&container.id)));
    let servers = servers.into_iter().map(|server| (server.name(), Site::from(server.address())));
    let clashes = repeated(declared.chain(servers), |name| format!("another container is named `{}`", project.container_name(name)));
    NEVec::try_from_vec(clashes).map_or(Ok(()), |refusals| Err(PlanError::Refused(refusals)))
}
