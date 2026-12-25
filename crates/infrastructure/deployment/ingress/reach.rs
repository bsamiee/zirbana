use core::fmt;
use core::net::IpAddr;
use std::collections::BTreeSet;

use itertools::Itertools;
use serde::Serialize;
use zirbana::environment::Environment;
use zirbana::errors::Subject;
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana::route::{Addressed, Visibility};
use zirbana_compute::machines;
use zirbana_placement::placement::Placement;
use zirbana_placement::scheduling::Evidence;

use super::gateway::Entry;
use super::{refused, target};
use crate::DeploymentError;
use crate::state::claimed;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub(crate) struct Seen {
    active: BTreeSet<IpAddr>,
    mesh: BTreeSet<IpAddr>,
    supplied: BTreeSet<IpAddr>,
}

impl Seen {
    pub(crate) fn of(machine: &Name, evidence: &Evidence, server: Option<&machines::Machine>, connected: &str) -> Option<Self> {
        let supplied = server.into_iter().flat_map(|server| server.public.iter().copied()).chain(connected.parse());
        Some(Self { active: evidence.addresses.get(machine)?.clone(), mesh: evidence.overlay_addresses.get(machine).cloned().unwrap_or_default(), supplied: supplied.collect() })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Reach {
    pub machine: Id<{ Kind::Machine }>,
    pub public: BTreeSet<IpAddr>,
    pub private: BTreeSet<IpAddr>,
}

impl Reach {
    pub(crate) fn new(environment: &Environment, placement: &Placement, machine: &Id<{ Kind::Machine }>, Seen { active, mesh, supplied }: &Seen) -> Self {
        let subnets = environment.subnets_for(machine).map(|(_, subnet)| subnet.cidr).collect::<Vec<_>>();
        let is_private = |address: &&IpAddr| mesh.contains(*address) || subnets.iter().any(|subnet| subnet.contains(*address));
        let public = environment.public_ingress(&placement.routes).map(|ingress| match ingress.addresses.as_slice() {
            [] => active.union(supplied).map(IpAddr::to_canonical).filter(IpAddr::is_global).collect(),
            stated => stated.iter().copied().collect(),
        });
        let has_private = placement.routes.iter().any(|route| route.route.visibility == Visibility::Private);
        Self { machine: machine.clone(), public: public.unwrap_or_default(), private: active.iter().filter(|_| has_private).filter(is_private).copied().collect() }
    }

    pub(super) fn refusal(&self, Addressed { address, route }: &Addressed) -> Option<DeploymentError> {
        let reason = match (route.visibility, &route.edge) {
            (Visibility::Private, _) if self.private.is_empty() => "is private, and its ingress machine holds no address in a declared subnet or in the mesh, so nobody could reach it",
            (Visibility::Public, None) if self.public.is_empty() => "is public, and its ingress machine shows no public address. State the one that leads to it in `ingress.addresses`",
            _ => return None,
        };
        Some(refused(self.machine.name(), format!("the route {} {reason}", address.fqdn)))
    }

    pub(crate) fn refusals(&self, placement: &Placement) -> impl Iterator<Item = (Subject, DeploymentError)> { placement.routes.iter().filter_map(|route| Some((claimed(target(route)?).into(), self.refusal(route)?))) }
}

impl fmt::Display for Reach {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { machine, public, private } = self;
        write!(f, "routes enter at {machine}")?;
        (!public.is_empty()).then(|| write!(f, ", for everyone at {}", public.iter().format(", "))).transpose()?;
        (!private.is_empty()).then(|| write!(f, ", for its private networks at {} on port {}", private.iter().format(", "), Entry::Private.port())).transpose().map(drop)
    }
}
