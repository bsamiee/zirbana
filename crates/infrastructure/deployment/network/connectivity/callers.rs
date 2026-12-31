use core::num::NonZero;
use core::{fmt, iter};
use std::collections::BTreeSet;

use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zirbana::errors::grouped;
use zirbana::machine::Machine;
use zirbana::reference::{Address, ComputeTarget, EnvironmentAddress, Id, Kind, Segment};
use zirbana::route::Addressed;
use zirbana_placement::services::{Hosting, Instance};
use zirbana_reachability::networks::{Reach, Route};
use zirbana_reachability::paths::{Encryption, Path, Server, Trust};

use super::Connectivity;
use super::filesystems::MountPath;
use crate::state::replicas::Member;
use crate::state::work::servers::HostedServer;
use crate::state::work::steps::StepKind;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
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
        route.to.iter().filter(|_| route.reach() != Reach::Machine).try_for_each(|to| write!(out, " at {to}"))?;
        write!(out, " {route}, {encryption}")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Relocation {
    Own,
    Server,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Connectivity<'_> {
    pub(crate) fn relocation(&self, member: &Member, is_reported: impl Fn(&Id<{ Kind::Machine }>) -> bool) -> Option<Relocation> {
        let bound = member.addresses.as_ref().filter(|_| !member.ports.is_empty()).zip(member.on.try_as_machine_ref());
        let callers = self.callers_on(&member.on);
        let is_misled = |(server, path): (&Address, &Path<Address>)| {
            let answering = self.answering_for(server, &is_reported).unwrap_or_default();
            let current = answering.iter().filter_map(|answering| self.hosts.common_paths(&callers, answering).ok()).flatten().flatten().flat_map(|path| path.endpoints);
            let current = grouped::<_, _, BTreeSet<_>>(current.map(|(name, endpoint)| (name, endpoint.socket)));
            let sockets = path.endpoints.iter().filter_map(|(name, endpoint)| Some((name, endpoint.socket.as_ref()?)));
            let mut dialed = sockets.filter(|(_, socket)| !current.is_empty() && socket.address().is_some_and(|address| !address.ip().is_loopback()));
            dialed.any(|(name, given)| current.get(name).is_none_or(|current| !current.is_empty() && !current.contains(given)))
        };
        match bound {
            Some((bound, on)) if !self.addresses(on).is_subset(bound) => Some(Relocation::Own),
            _ => (self.machines(&member.on).into_iter().all(&is_reported) && member.paths.iter().any(is_misled)).then_some(Relocation::Server),
        }
    }

    fn answering_for(&self, server: &Address, is_reported: impl Fn(&Id<{ Kind::Machine }>) -> bool) -> Option<Vec<Server<Address, EnvironmentAddress>>> {
        if let Some(StepKind::Proxy(entrance)) = StepKind::of(server) {
            let entrance = &self.find::<Machine>(entrance)?.id;
            return is_reported(entrance).then(|| vec![self.private_entrance(entrance, Trust::Public, None)]);
        }
        let instance = self.placement.resources.instances.iter().find(|instance| self.services().address(instance.name()) == *server)?;
        let members = if self.state.replication(instance.name()).is_some() { instance.hosting.machines().collect_vec() } else { self.state.writer_of(instance).into_iter().collect() };
        let located = members.iter().all(|member| is_reported(member)).then_some(members)?;
        let answering = located.into_iter().flat_map(|member| {
            let [loaded, _] = self.trusts(instance, member);
            [None, loaded].map(|trust| self.service(instance, member, trust.as_ref()))
        });
        Some(answering.collect())
    }

    pub(crate) fn caller_paths(&self) -> Vec<CallerPath> {
        let placement = self.placement;
        let services = placement.resources.instances.iter().flat_map(|instance| self.service_paths(instance));
        let calls = placement.dependencies.calls().flat_map(|(called, caller)| self.crossing(caller, &self.declared_targets(caller), called, &self.copies(called)));

        let route = |routed: &Addressed| Address::from(Segment::Route(routed.hostname.clone()));
        let private = placement.entrances.iter().map(|entrance| (ComputeTarget::from(entrance.clone()), self.private_entrance(entrance, Trust::Public, None))).collect_vec();
        let entrances = private.iter().map(|(entrance, _)| entrance.clone()).collect::<BTreeSet<_>>();
        let visits = placement.routes.iter().filter_map(|routed| Some((route(routed), routed.route.target.declared()?)));
        let visits = visits.flat_map(|(route, target)| self.crossing(&route, &entrances, target, &self.copies(target)));
        let programs = placement.dependencies.links().iter().map(|link| &link.from).collect::<BTreeSet<_>>();
        let reading = programs.into_iter().flat_map(|program| self.read_routes(program).map(move |routed| (program, route(routed))));
        let reading = reading.flat_map(|(program, route)| self.crossing(program, &self.declared_targets(program), &route, &private));

        let paths = services.chain(calls).chain(visits).chain(reading).chain(self.mount_paths());
        paths.filter(|path| path.encryption != Encryption::Local).collect::<BTreeSet<_>>().into_iter().collect()
    }

    fn service_paths(&self, instance: &Instance<Hosting>) -> Vec<CallerPath> {
        let (server, writer) = (instance.address(), self.state.writer_of(instance));
        let hosted = || self.state.outputs::<HostedServer>(&server.child(Segment::Runtime))?.details.server();
        let Some(answering) = self.answering(instance).ok().or_else(hosted) else { return Vec::new() };
        let planned = if writer.is_some_and(|writer| self.takes_certificate(instance, writer)) { Encryption::Tls } else { Encryption::None };
        let clients = self.clients(instance).into_iter().flat_map(|program| self.declared_targets(&program).into_iter().map(move |place| (program.clone(), place)));
        let standbys = instance.hosting.machines().filter(|member| Some(*member) != writer).map(|member| (server.clone(), member.clone().into()));
        clients.chain(standbys).flat_map(|(caller, place)| self.paths_from(&caller, &place, &server, &answering, planned)).collect()
    }

    fn mount_paths(&self) -> impl Iterator<Item = CallerPath> {
        let mounts = self.environment.shared_filesystems.iter().flat_map(|filesystem| self.mounting(&filesystem.id).into_iter().map(move |client| (&filesystem.id, client)));
        mounts.filter_map(|(filesystem, client)| {
            let (server, MountPath { path, target, .. }) = (Address::from(filesystem), self.mount_path(filesystem, &client).ok()?);
            let (caller, encryption) = (server.child(Segment::Machine(client.name().clone())), path.encryption());
            Some(CallerPath { caller, server, from: (&client).into(), to: target, route: path.route, encryption })
        })
    }

    fn copies(&self, process: &Address) -> Vec<(ComputeTarget, Server<Address, EnvironmentAddress>)> {
        let listening = |on: ComputeTarget| self.machines(&on).into_iter().map(|machine| (on.clone(), self.listening(machine, "copy", NonZero::<u16>::MIN, None))).collect_vec();
        self.declared_targets(process).into_iter().flat_map(listening).collect()
    }

    fn crossing(&self, caller: &Address, places: &BTreeSet<ComputeTarget>, server: &Address, answering: &[(ComputeTarget, Server<Address, EnvironmentAddress>)]) -> Vec<CallerPath> {
        let crossing = places.iter().cartesian_product(answering).filter(|(place, (on, _))| *place != on);
        crossing.flat_map(|(place, (_, answering))| self.paths_from(caller, place, server, answering, Encryption::None)).collect()
    }

    fn paths_from(&self, caller: &Address, place: &ComputeTarget, server: &Address, answering: &Server<Address, EnvironmentAddress>, planned: Encryption) -> Vec<CallerPath> {
        let paths = iter::zip(self.callers_on(place), self.first_paths(place, answering)).map(|(from, path)| {
            let encryption = path.encryption().min(planned);
            CallerPath { caller: caller.clone(), server: server.clone(), from: from.host, to: answering.host.clone(), route: path.route, encryption }
        });
        paths.collect()
    }
}
