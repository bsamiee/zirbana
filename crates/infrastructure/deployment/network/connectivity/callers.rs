use core::net::IpAddr;
use core::num::NonZero;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use schemars::JsonSchema;
use serde::Serialize;
use zirbana::errors::grouped;
use zirbana::filesystem::Server as FileServer;
use zirbana::reference::{Address, ComputeTarget, EnvironmentAddress, Id, Kind, Segment};
use zirbana_placement::services::{Hosting, Instance};
use zirbana_reachability::networks::Link;
use zirbana_reachability::paths::{Audience, Encryption, Route, Server, Socket};

use super::Connectivity;
use super::filesystems::MountPath;
use crate::network::ingress::Entry;
use crate::state::replicas::Member;
use crate::state::work::servers::HostedServer;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CallerPath<H = Address> {
    pub caller: Address,
    pub server: Address,
    pub from: Address,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<H>,
    pub route: Route<H>,
    pub encryption: Encryption,
}

impl<H> CallerPath<H> {
    pub(crate) fn needs_mesh(&self) -> bool { self.encryption == Encryption::None && self.to.is_some() }
}

impl<H: fmt::Display> fmt::Display for CallerPath<H> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { caller, server, from, to, route, encryption } = self;
        write!(out, "{caller} on {from} reaches {server}")?;
        to.iter().try_for_each(|to| write!(out, " on {to}"))?;
        match route {
            Route::Link(Link { carrier, to, .. }) => write!(out, " at {to} {carrier}")?,
            Route::Bridge | Route::Loopback | Route::Own { .. } | Route::Internet { .. } => write!(out, " {route}")?,
        }
        write!(out, ", {encryption}")
    }
}

#[derive(Debug, Default)]
pub(crate) struct CurrentAddresses {
    machines: BTreeMap<ComputeTarget, BTreeSet<IpAddr>>,
    servers: BTreeMap<ComputeTarget, BTreeMap<Address, BTreeMap<String, BTreeSet<Socket>>>>,
}

impl CurrentAddresses {
    pub(crate) fn differ_for(&self, member: &Member) -> bool { self.is_unbound(member) || self.is_misled(member) }

    pub(crate) fn is_unbound(&self, member: &Member) -> bool {
        let current = self.machines.get(&member.on).filter(|_| !member.ports.is_empty());
        member.addresses.as_ref().zip(current).is_some_and(|(bound, current)| !current.is_subset(bound))
    }

    pub(crate) fn is_misled(&self, member: &Member) -> bool {
        let known = self.servers.get(&member.on);
        let mut compared = member.paths.iter().filter_map(|(server, path)| Some((path, known?.get(server).filter(|current| !current.is_empty())?)));
        compared.any(|(path, current)| {
            let sockets = path.endpoints.iter().filter_map(|(name, endpoint)| Some((name, endpoint.socket.as_ref()?)));
            let mut dialed = sockets.filter(|(_, socket)| socket.address().is_some_and(|address| !address.ip().is_loopback()));
            dialed.any(|(name, given)| current.get(name).is_none_or(|current| !current.is_empty() && !current.contains(given)))
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Connectivity<'_> {
    pub(crate) fn current_addresses<'member>(&self, members: impl IntoIterator<Item = &'member Member>, is_reported: impl Fn(&Id<{ Kind::Machine }>) -> bool) -> CurrentAddresses {
        let members = members.into_iter().collect_vec();
        let machines = members.iter().filter_map(|member| Some((member.on.clone(), self.addresses(member.on.try_as_machine_ref()?))));
        let called = members.iter().flat_map(|member| member.paths.keys().map(move |server| (&member.on, server))).collect::<BTreeSet<_>>();
        let located = called.into_iter().filter(|(on, _)| self.machines(on).into_iter().all(&is_reported));
        let servers = located.map(|(on, server)| (on.clone(), [(server.clone(), self.sockets(on, server, &is_reported))]));
        CurrentAddresses { machines: machines.collect(), servers: grouped(servers) }
    }

    fn sockets(&self, on: &ComputeTarget, server: &Address, is_reported: &impl Fn(&Id<{ Kind::Machine }>) -> bool) -> BTreeMap<String, BTreeSet<Socket>> {
        let answering = self.answering_for(server, is_reported).unwrap_or_default();
        let paths = answering.iter().filter_map(|answering| self.common_paths(&self.position(on), answering).ok()).flatten().flatten();
        grouped(paths.flat_map(|path| path.endpoints).map(|(name, endpoint)| (name, endpoint.socket)))
    }

    fn answering_for(&self, server: &Address, is_reported: &impl Fn(&Id<{ Kind::Machine }>) -> bool) -> Option<Vec<Server<Address, EnvironmentAddress>>> {
        if let [Segment::Machine(entrance), Segment::Ingress] = server.segments() {
            let entrance = Id::<{ Kind::Machine }>::try_from(entrance.clone()).ok().filter(is_reported)?;
            return Some(vec![self.private_entrance(&entrance, NonZero::new(Entry::PrivateTls.port())?)]);
        }
        let instance = self.placement.resources.instances.iter().find(|instance| self.services().address(instance.name()) == *server)?;
        let members = if self.state.replication(instance.name()).is_some() { instance.hosting.machines().collect_vec() } else { self.state.writer_of(instance).into_iter().collect() };
        let located = members.iter().all(|member| is_reported(member)).then_some(members)?;
        let answering = located.into_iter().flat_map(|member| [None, self.loaded_trust(instance, member)].map(|trust| self.service(instance, member, trust.as_ref())));
        Some(answering.collect())
    }

    pub(crate) fn caller_paths(&self) -> Vec<CallerPath> {
        let services = self.placement.resources.instances.iter().flat_map(|instance| self.service_paths(instance));
        let calls = self.placement.dependencies.calls().flat_map(|(called, caller)| self.copy_paths(caller, &self.declared_targets(caller), called));
        let entrances = self.placement.entrances.iter().cloned().map(ComputeTarget::from).collect::<BTreeSet<_>>();
        let visits = self.placement.routes.iter().filter_map(|routed| Some((Address::from(Segment::Route(routed.hostname.clone())), routed.route.target.declared()?)));
        let visits = visits.flat_map(|(route, target)| self.copy_paths(&route, &entrances, target));
        services.chain(calls).chain(visits).chain(self.entrance_paths()).chain(self.mount_paths()).filter(|path| path.encryption != Encryption::Local).collect::<BTreeSet<_>>().into_iter().collect()
    }

    fn service_paths(&self, instance: &Instance<Hosting>) -> Vec<CallerPath> {
        let server = instance.address();
        let clients = self.clients(instance).into_iter().flat_map(|program| self.declared_targets(&program).into_iter().map(move |place| (program.clone(), place)));
        match self.state.writer_of(instance) {
            Some(writer) => {
                let standbys = instance.hosting.machines().filter(|member| *member != writer).map(|member| (server.clone(), member.clone().into()));
                let planned = if self.takes_certificate(instance, writer) { Encryption::Tls } else { Encryption::None };
                let answering = self.service(instance, writer, self.loaded_trust(instance, writer).as_ref());
                clients.chain(standbys).flat_map(|(caller, place)| self.paths_from((&caller, &place), (&server, &answering), planned)).collect()
            }
            None => {
                let hosted = self.state.outputs::<HostedServer>(&server.child(Segment::Runtime)).and_then(|hosted| hosted.details.server());
                hosted.map_or_default(|answering| clients.flat_map(|(caller, place)| self.paths_from((&caller, &place), (&server, &answering), Encryption::None)).collect())
            }
        }
    }

    fn mount_paths(&self) -> impl Iterator<Item = CallerPath> {
        let mounts = self.environment.shared_filesystems.iter().flat_map(|filesystem| self.mounting(&filesystem.id).into_iter().map(move |client| (filesystem, client)));
        mounts.filter_map(|(filesystem, client)| {
            let (server, MountPath { path, target, .. }) = (Address::from(&filesystem.id), self.mount_path(&filesystem.id, &client).ok()?);
            let serving = if let Some(FileServer::Machine(on)) = self.environment.filesystem_server(&filesystem.id) { Some(on.into()) } else { target };
            let (caller, encryption) = (server.child(Segment::Machine(client.name().clone())), path.encryption());
            Some(CallerPath { caller, server, from: (&client).into(), to: serving, route: path.route, encryption })
        })
    }

    fn copy_paths(&self, caller: &Address, places: &BTreeSet<ComputeTarget>, called: &Address) -> Vec<CallerPath> {
        let copies = self.declared_targets(called);
        let crossing = places.iter().cartesian_product(&copies).filter(|(place, on)| place != on);
        let answering = crossing.flat_map(|(place, on)| self.machines(on).into_iter().map(move |machine| (place, machine)));
        let paths = answering.flat_map(|(place, machine)| {
            let copy = self.reachable(machine, "copy", NonZero::<u16>::MIN, Audience::Callers);
            self.paths_from((caller, place), (called, &copy), Encryption::None)
        });
        paths.collect()
    }

    pub(super) fn paths_from(&self, (caller, place): (&Address, &ComputeTarget), (server, answering): (&Address, &Server<Address, EnvironmentAddress>), planned: Encryption) -> Vec<CallerPath> {
        let position = self.position(place);
        let paths = self.common_paths(&position, answering).ok().and_then(|paths| paths.into_iter().next());
        let paths = iter::zip(position, paths.into_iter().flatten()).map(|((from, _), path)| {
            let encryption = path.encryption().min(planned);
            CallerPath { caller: caller.clone(), server: server.clone(), from, to: answering.host.clone(), route: path.route, encryption }
        });
        paths.collect()
    }
}
