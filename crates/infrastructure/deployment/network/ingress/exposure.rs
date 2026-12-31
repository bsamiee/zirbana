use core::fmt;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana::errors::Subject;
use zirbana::machine::Machine;
use zirbana::reference::{Address, Segment};
use zirbana::route::{Addressed, Ingress, Visibility};
use zirbana_docker::ports::PublishedPort;
use zirbana_reachability::networks::Host;
use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Shutdown, Tls};

use super::LedRoute;
use crate::DeploymentError;
use crate::errors::refused;
use crate::machines::storage::reserved;
use crate::network::connectivity::hosts::Reported;
use crate::operator::Operator;
use crate::state::claimed;
use crate::state::work::routes::{Exposure, Proxy};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, strum::IntoStaticStr, strum::VariantArray)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase", const_into_str)]
pub(crate) enum Entry {
    Private,
    PrivateTls,
    Edge,
    Public,
    Tls,
}

impl Entry {
    const SHUTDOWN: Shutdown = Shutdown { finishes_within: Duration::from_hours(24 * 365), .. };

    pub(super) const VISITORS: [Self; 3] = [Self::Edge, Self::Public, Self::Tls];

    pub(crate) const fn port(self) -> u16 {
        match self {
            Self::Private => 8081,
            Self::PrivateTls => Ingress::PRIVATE_HTTPS_PORT,
            Self::Edge => 8082,
            Self::Public => Ingress::HTTP_PORT,
            Self::Tls => Ingress::HTTPS_PORT,
        }
    }

    pub(crate) const fn point(self) -> EntryPoint<'static> {
        let entry_point = EntryPoint { name: self.into_str(), port: self.port(), removed_headers: &["CF-Connecting-IP", "Forwarded"], shutdown: Self::SHUTDOWN, .. };
        match self {
            Self::Private | Self::Public => entry_point,
            Self::Edge => EntryPoint { appends_peer: false, requires_proxy: true, removed_headers: &["Forwarded"], ..entry_point },
            Self::PrivateTls | Self::Tls => EntryPoint { tls: Tls::Terminated, ..entry_point },
        }
    }

    pub(super) fn opened(self, ingress: Option<&Ingress>) -> EntryPoint<'_> {
        let forwarded_headers = ingress.map_or_default(|ingress| ingress.trusted_proxies.as_slice());
        let redirect = ingress.and_then(|ingress| ingress.certificates.as_ref()).map_or(Tls::Disabled, |_| Tls::Redirect { port: Self::Tls.port() });
        match self {
            Self::Private => EntryPoint { tls: Tls::Redirect { port: Self::PrivateTls.port() }, ..self.point() },
            Self::PrivateTls | Self::Edge => self.point(),
            Self::Public => EntryPoint { tls: redirect, forwarded_headers, ..self.point() },
            Self::Tls => EntryPoint { forwarded_headers, ..self.point() },
        }
    }

    fn publish(self, address: IpAddr) -> Option<PublishedPort> {
        let port = NonZero::new(self.port())?;
        Some(PublishedPort::tcp(port, address, Some(port)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(crate) fn exposure(&self, host: &Host<Address>, machine: &Machine, reported: Reported<'_>, address: impl Fn(Address) -> Option<IpAddr>) -> Option<Exposure> {
        let public = match self.public_ingress().map(|ingress| Proxy::new(ingress, &machine.id).addresses) {
            None => BTreeSet::new(),
            Some(translated) if !translated.is_empty() => translated.into_iter().collect(),
            Some(_) => {
                let reserved = reserved(self.environment, &machine.id).map(address).collect::<Option<BTreeSet<_>>>()?;
                reported.public(machine).unwrap_or_default().into_iter().filter(|address| reserved.iter().all(|other| other.is_ipv4() != address.is_ipv4())).chain(reserved.iter().copied()).collect()
            }
        };
        let has_private = self.view.routes().any(|routed| routed.route.visibility == Visibility::Private);
        Some(Exposure { public, private: host.interfaces.iter().filter(|_| has_private).filter_map(|interface| interface.attachment.address).collect() })
    }
}

impl Exposure {
    pub(super) fn ports(&self, open: &[Entry]) -> impl Iterator<Item = PublishedPort> {
        let families = [Some(Ipv4Addr::UNSPECIFIED.into()), self.public.iter().any(IpAddr::is_ipv6).then_some(Ipv6Addr::UNSPECIFIED.into())];
        let public = open.iter().copied().cartesian_product(families.into_iter().flatten());
        let private = [Entry::Private, Entry::PrivateTls].into_iter().cartesian_product(self.private.iter().copied());
        private.chain(public).filter_map(|(entry, address)| entry.publish(address))
    }

    pub(crate) fn refusal(&self, LedRoute { hostname, route, edge }: LedRoute<'_>) -> Option<DeploymentError> {
        let reason = match (route.visibility, edge) {
            (Visibility::Private, _) if self.private.is_empty() => "is private, and no entrance holds an address in a declared subnet or in the mesh, so nobody could reach it",
            (Visibility::Public, None) if self.public.is_empty() => "is public, and no entrance shows a public address. State the one that leads to an entrance beside its machine in `ingress`",
            (Visibility::Private | Visibility::Public, _) => return None,
        };
        Some(refused(&Segment::Route(hostname.clone()).into(), reason))
    }

    pub(crate) fn refusals<'routes>(&self, routes: impl Iterator<Item = &'routes Addressed>) -> impl Iterator<Item = (Subject, DeploymentError)> {
        routes.filter_map(|routed| Some((claimed(routed.route.target.declared()?).into(), self.refusal(routed.into())?)))
    }
}

impl<'exposure> FromIterator<&'exposure Self> for Exposure {
    fn from_iter<Entrances: IntoIterator<Item = &'exposure Self>>(exposures: Entrances) -> Self {
        exposures.into_iter().fold(Self::default(), |Self { public, private }, exposure| Self { public: &public | &exposure.public, private: &private | &exposure.private })
    }
}

impl fmt::Display for Exposure {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { public, private } = self;
        let ways = [
            (!public.is_empty()).then(|| format!("for everyone at {}", public.iter().format(", "))),
            (!private.is_empty()).then(|| format!("for its private networks at {} on port {}", private.iter().format(", "), Entry::PrivateTls.port())),
        ];
        write!(out, "{}", ways.iter().flatten().format(", "))
    }
}
