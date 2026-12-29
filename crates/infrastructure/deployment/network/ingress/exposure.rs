use core::fmt;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::num::NonZero;
use std::collections::BTreeSet;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana::reference::{Id, Kind};
use zirbana::route::{Addressed, Ingress, Visibility};
use zirbana::{environment::Environment, errors::Subject};
use zirbana_accounts::Observation;
use zirbana_compute::machines::Machine;
use zirbana_docker::containers::ports::PublishedPort;
use zirbana_placement::{network::private_address, placement::Placement};
use zirbana_reverse_proxy::traefik::startup::EntryPoint;

use super::refused;
use crate::DeploymentError;
use crate::state::claimed;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, strum::IntoStaticStr)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase", const_into_str)]
pub(crate) enum Entry {
    Private,
    Edge,
    Public,
    Tls,
}

impl Entry {
    pub(super) const VISITORS: [EntryPoint<'static>; 3] = [Self::Edge.point(), Self::Public.point(), Self::Tls.point()];

    pub(crate) const fn port(self) -> u16 {
        match self {
            Self::Private => 8081,
            Self::Edge => 8082,
            Self::Public => Ingress::HTTP_PORT,
            Self::Tls => Ingress::HTTPS_PORT,
        }
    }

    pub(crate) const fn point(self) -> EntryPoint<'static> { EntryPoint { name: self.into_str(), port: self.port(), terminates_tls: matches!(self, Self::Tls), .. } }

    fn publish(self, address: IpAddr) -> Option<PublishedPort> {
        let port = NonZero::new(self.port())?;
        Some(PublishedPort::tcp(port, address, Some(port)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Exposure {
    pub machine: Id<{ Kind::Machine }>,
    pub public: BTreeSet<IpAddr>,
    pub private: BTreeSet<IpAddr>,
}

impl Exposure {
    pub(crate) fn new(
        (environment, placement): (&Environment, &Placement),
        machine: &Id<{ Kind::Machine }>,
        (active, mesh): (BTreeSet<IpAddr>, &BTreeSet<IpAddr>),
        (server, connected): (Option<&Observation<Machine>>, &str),
        reserved: Option<BTreeSet<IpAddr>>,
    ) -> Option<Self> {
        let public = match environment.public_ingress(&placement.routes).map(|ingress| ingress.addresses.as_slice()) {
            None => BTreeSet::new(),
            Some([]) => {
                let reserved = reserved?;
                let supplied = server.map_or_else(|| connected.parse().into_iter().collect(), |server| server.observed.public.clone());
                let own = active.iter().copied().chain(supplied).map(|address| address.to_canonical()).filter(IpAddr::is_global);
                own.filter(|address| reserved.iter().all(|other| other.is_ipv4() != address.is_ipv4())).chain(reserved.iter().copied()).collect()
            }
            Some(declared) => declared.iter().copied().collect(),
        };
        let subnets = environment.subnets_for(machine).map(|(_, subnet)| subnet.cidr).collect::<Vec<_>>();
        let has_private = placement.routes.iter().any(|route| route.route.visibility == Visibility::Private);
        let is_joined = |address: &IpAddr| private_address(*address) && (mesh.contains(address) || subnets.iter().any(|subnet| subnet.contains(address)));
        Some(Self { machine: machine.clone(), public, private: active.into_iter().filter(|address| has_private && is_joined(address)).collect() })
    }

    pub(super) fn ports(&self, open: &[Entry]) -> impl Iterator<Item = PublishedPort> {
        let families = [Some(Ipv4Addr::UNSPECIFIED.into()), self.public.iter().any(IpAddr::is_ipv6).then_some(Ipv6Addr::UNSPECIFIED.into())];
        let public = open.iter().copied().cartesian_product(families.into_iter().flatten());
        self.private.iter().map(|&address| (Entry::Private, address)).chain(public).filter_map(|(entry, address)| entry.publish(address))
    }

    pub(super) fn refusal(&self, Addressed { address, route }: &Addressed) -> Option<DeploymentError> {
        let reason = match (route.visibility, &route.edge) {
            (Visibility::Private, _) if self.private.is_empty() => "is private, and its ingress machine holds no address in a declared subnet or in the mesh, so nobody could reach it",
            (Visibility::Public, None) if self.public.is_empty() => "is public, and its ingress machine shows no public address. State the one that leads to it in `ingress.addresses`",
            (Visibility::Private | Visibility::Public, _) => return None,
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
