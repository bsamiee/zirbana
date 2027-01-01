use core::fmt;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana::machine::Machine;
use zirbana::reference::{Address, Segment};
use zirbana::route::{self, Addressed, Ingress, Visibility};
use zirbana_docker::ports::PublishedPort;
use zirbana_reachability::networks::Host;
use zirbana_reachability::rules::INTERNET;
use zirbana_reverse_proxy::traefik::startup::{AliasHeaders, EntryPoint, Shutdown, Tls, TrustedHeaders};
use zirbana_reverse_proxy::traefik::{Http, Revision, Route};

use super::LedRoute;
use crate::DeploymentError;
use crate::errors::refused;
use crate::machines::storage::reserved;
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
    pub(super) const VISITORS: [&str; 3] = [Self::Edge.into_str(), Self::Public.into_str(), Self::Tls.into_str()];

    pub(crate) const fn point(self) -> EntryPoint<'static> {
        const SHUTDOWN: Shutdown = Shutdown { finishes_within: Duration::from_hours(24 * 365), .. };
        let public = EntryPoint { name: self.into_str(), port: Ingress::HTTP_PORT, removed_headers: &["CF-Connecting-IP", "Forwarded"], shutdown: SHUTDOWN, .. };
        match self {
            Self::Private => EntryPoint { port: 8081, tls: Tls::Redirect { port: Ingress::PRIVATE_HTTPS_PORT }, ..public },
            Self::PrivateTls => EntryPoint { port: Ingress::PRIVATE_HTTPS_PORT, tls: Tls::Terminated, ..public },
            Self::Edge => EntryPoint { port: 8082, appends_peer: false, requires_proxy: true, removed_headers: &["Forwarded"], ..public },
            Self::Public => public,
            Self::Tls => EntryPoint { port: Ingress::HTTPS_PORT, tls: Tls::Terminated, ..public },
        }
    }

    pub(crate) const fn port(self) -> u16 { self.point().port }

    pub(super) fn opened(self, ingress: Option<&Ingress>) -> EntryPoint<'_> {
        let forwarded_headers = ingress.map_or_default(|ingress| ingress.trusted_proxies.as_slice());
        let redirect = ingress.and_then(|ingress| ingress.certificates.as_ref()).map_or(Tls::Disabled, |_| Tls::Redirect { port: Self::Tls.port() });
        match self {
            Self::Private | Self::PrivateTls | Self::Edge => self.point(),
            Self::Public => EntryPoint { tls: redirect, forwarded_headers, ..self.point() },
            Self::Tls => EntryPoint { forwarded_headers, ..self.point() },
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(crate) fn exposure(&self, host: &Host<Address>, machine: &Machine, address: impl Fn(Address) -> Option<IpAddr>) -> Option<Exposure> {
        let public = match self.public_ingress().map(|ingress| Proxy::new(ingress, &machine.id).addresses) {
            None => BTreeSet::new(),
            Some(translated) if !translated.is_empty() => translated.into_iter().collect(),
            Some(_) => {
                let reserved = reserved(self.environment, &machine.id).map(address).collect::<Option<BTreeSet<_>>>()?;
                host.public.iter().filter(|address| reserved.iter().all(|other| other.is_ipv4() != address.is_ipv4())).chain(&reserved).copied().collect()
            }
        };
        let has_private = self.view.routes().any(|routed| routed.route.visibility() == Visibility::Private);
        Some(Exposure { public, private: host.interfaces.iter().filter(|_| has_private).filter_map(|interface| interface.attachment.address).collect() })
    }
}

impl Exposure {
    pub(crate) fn refusal(&self, LedRoute { hostname, exposure, .. }: LedRoute<'_>) -> Option<DeploymentError> {
        let reason = match exposure {
            route::Exposure::Private if self.private.is_empty() => "is private, and no entrance holds an address in a declared subnet or in the mesh, so nobody could reach it",
            route::Exposure::Public if self.public.is_empty() => "is public, and no entrance shows a public address. State the one that leads to an entrance beside its machine in `ingress`",
            route::Exposure::Private | route::Exposure::Public | route::Exposure::Tunnel(_) => return None,
        };
        Some(refused(&Segment::Route(hostname.clone()).into(), reason))
    }

    pub(crate) fn refusals<'routes>(&self, ingress: Option<&Ingress>, routes: impl Iterator<Item = &'routes Addressed>) -> impl Iterator<Item = (Address, DeploymentError)> {
        let has_gateway = ingress.is_some_and(|ingress| ingress.gateways().next().is_some());
        let own = routes.filter(move |routed| !(has_gateway && routed.route.visibility() == Visibility::Public));
        own.filter_map(|routed| Some((claimed(routed.route.target.declared()?), self.refusal(routed.into())?)))
    }

    pub(super) fn ports(&self, open: &[Entry]) -> impl Iterator<Item = PublishedPort> {
        let families = [Some(Ipv4Addr::UNSPECIFIED.into()), self.public.iter().any(IpAddr::is_ipv6).then_some(Ipv6Addr::UNSPECIFIED.into())];
        let public = open.iter().copied().cartesian_product(families.into_iter().flatten());
        let private = [Entry::Private, Entry::PrivateTls].into_iter().cartesian_product(self.private.iter().copied());
        private.chain(public).filter_map(|(entry, address)| NonZero::new(entry.port()).map(|port| PublishedPort::tcp(port, address, Some(port))))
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

pub(crate) fn front(port: NonZero<u16>) -> String { format!("front_{port}") }

pub(crate) const fn entry_point(front: &str, port: NonZero<u16>) -> EntryPoint<'_> {
    EntryPoint {
        name: front,
        port: port.get(),
        forwarded_headers: &INTERNET,
        trusted_headers: TrustedHeaders::Every,
        appends_peer: false,
        alias_headers: AliasHeaders::Keep,
        removed_headers: &[],
        sanitizes_path: false,
        read_timeout: None,
        ..
    }
}

pub(super) fn front_route(port: NonZero<u16>, revisions: BTreeMap<String, Revision>) -> Route { Route { entry_point: entry_point(&front(port), port).into(), http: Some(Http { .. }), revisions } }
