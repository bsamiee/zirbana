use core::fmt;
use core::net::IpAddr;
use std::collections::BTreeSet;

use itertools::Itertools;
use serde::Serialize;
use zirbana::environment::Environment;
use zirbana::errors::Subject;
use zirbana::reference::{Id, Kind};
use zirbana::route::{Addressed, Visibility};
use zirbana_accounts::Observation;
use zirbana_compute::machines;
use zirbana_mesh_networks::peers::Peer;
use zirbana_placement::network::private_address;
use zirbana_placement::placement::Placement;

use super::gateway::Entry;
use super::refused;
use crate::DeploymentError;
use crate::inventory::{demand, ssh};
use crate::state::claimed;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Exposure {
    pub machine: Id<{ Kind::Machine }>,
    pub public: BTreeSet<IpAddr>,
    pub private: BTreeSet<IpAddr>,
}

impl Exposure {
    pub(crate) fn of(
        (environment, placement): (&Environment, &Placement),
        machine: &Id<{ Kind::Machine }>,
        (host, peers): (&ssh::Observation, &[Observation<Peer>]),
        (server, connected): (Option<&Observation<machines::Machine>>, &str),
        reserved: Option<BTreeSet<IpAddr>>,
    ) -> Option<Self> {
        let (mut seen, _) = demand::evidence([(machine.name(), host)], peers);
        let (active, mesh) = (seen.addresses.remove(machine.name())?, seen.overlay_addresses.remove(machine.name()).unwrap_or_default());
        let public = match environment.public_ingress(&placement.routes).map(|ingress| ingress.addresses.as_slice()) {
            None => BTreeSet::new(),
            Some([]) => {
                let reserved = reserved?;
                let supplied = server.map_or_else(|| connected.parse().into_iter().collect(), |server| server.observed.public.clone());
                let own = active.iter().copied().chain(supplied).map(|address| address.to_canonical()).filter(IpAddr::is_global);
                own.filter(|address| reserved.iter().all(|held| held.is_ipv4() != address.is_ipv4())).chain(reserved.iter().copied()).collect()
            }
            Some(stated) => stated.iter().copied().collect(),
        };
        let subnets = environment.subnets_for(machine).map(|(_, subnet)| subnet.cidr).collect::<Vec<_>>();
        let has_private = placement.routes.iter().any(|route| route.route.visibility == Visibility::Private);
        let is_joined = |address: &IpAddr| private_address(*address) && (mesh.contains(address) || subnets.iter().any(|subnet| subnet.contains(address)));
        Some(Self { machine: machine.clone(), public, private: active.into_iter().filter(|address| has_private && is_joined(address)).collect() })
    }

    pub(super) fn refusal(&self, Addressed { address, route }: &Addressed) -> Option<DeploymentError> {
        let reason = match (route.visibility, &route.edge) {
            (Visibility::Private, _) if self.private.is_empty() => "is private, and its ingress machine holds no address in a declared subnet or in the mesh, so nobody could reach it",
            (Visibility::Public, None) if self.public.is_empty() => "is public, and its ingress machine shows no public address. State the one that leads to it in `ingress.addresses`",
            _ => return None,
        };
        Some(refused(self.machine.name(), format!("the route {} {reason}", address.fqdn)))
    }

    pub(crate) fn refusals(&self, placement: &Placement) -> impl Iterator<Item = (Subject, DeploymentError)> {
        placement.routes.iter().filter_map(|route| Some((claimed(route.route.target.declared()?).into(), self.refusal(route)?)))
    }
}

impl fmt::Display for Exposure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { machine, public, private } = self;
        write!(f, "routes enter at {machine}")?;
        (!public.is_empty()).then(|| write!(f, ", for everyone at {}", public.iter().format(", "))).transpose()?;
        (!private.is_empty()).then(|| write!(f, ", for its private networks at {} on port {}", private.iter().format(", "), Entry::Private.port())).transpose().map(drop)
    }
}
