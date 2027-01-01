use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::{fmt, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use schemars::JsonSchema;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};

use crate::networks::{Attachment, Carrier, Interface, Reach, Route, Topology};
use crate::rules::Source;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CALLERS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Namespace {
    Host,
    Container,
    Pod { range: IpNet },
}

#[derive(Debug, Clone)]
pub struct Caller<H, P> {
    pub host: H,
    pub namespace: Namespace,
    pub project: P,
}

// --- [SERVERS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Binding<P: Ord> {
    Loopback,
    Bridge { projects: BTreeSet<P> },
    Address { address: Attachment, admits: Option<BTreeSet<IpNet>> },
    Internet { admits: Option<BTreeSet<IpNet>> },
}

impl<H, P: Ord> From<&Interface<H>> for Binding<P> {
    fn from(interface: &Interface<H>) -> Self { Self::Address { address: interface.attachment, admits: None } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Trust {
    Public,
    Authority(String),
    Server(String),
    Unverified,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Transport {
    Plain,
    Tls(Trust),
}

impl Transport {
    pub fn authority(&self) -> Option<&str> {
        match self {
            Self::Tls(Trust::Authority(certificates) | Trust::Server(certificates)) => Some(certificates),
            Self::Tls(Trust::Public | Trust::Unverified) | Self::Plain => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Login<'login> {
    pub user: &'login str,
    pub password: &'login SecretString,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    pub transport: Transport = Transport::Plain,
    pub host: Option<url::Host<String>> = None,
    pub port: Option<NonZero<u16>> = None,
    pub server_name: Option<url::Host<String>> = None,
}

impl Endpoint {
    pub fn socket(&self) -> Option<(&url::Host<String>, NonZero<u16>)> { self.host.as_ref().zip(self.port) }
    pub fn address(&self) -> Option<SocketAddr> { Some(SocketAddr::new(ip_address(self.host.as_ref()?)?, self.port?.get())) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listener<P: Ord> {
    pub binding: Binding<P>,
    pub endpoints: BTreeMap<String, Endpoint>,
}

impl<P: Ord> Listener<P> {
    pub fn new(binding: Binding<P>, ports: BTreeMap<String, Endpoint>) -> Self {
        let bound = match binding {
            Binding::Loopback => Some(url::Host::Ipv4(Ipv4Addr::LOCALHOST)),
            Binding::Address { address: Attachment { address: Some(address), .. }, .. } => Some(ip_host(address)),
            Binding::Address { .. } | Binding::Bridge { .. } | Binding::Internet { .. } => None,
        };
        let endpoint = |port: Endpoint| match &bound {
            Some(address) => Endpoint { host: Some(address.clone()), server_name: port.host, ..port },
            None => port,
        };
        Self { binding, endpoints: ports.into_iter().map(|(name, port)| (name, endpoint(port))).collect() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Server<H, P: Ord> {
    pub host: Option<H>,
    pub listeners: Vec<Listener<P>>,
}

impl<H, P: Ord> Server<H, P> {
    pub fn listening(host: Option<H>, bindings: impl IntoIterator<Item = Binding<P>>, ports: &BTreeMap<String, Endpoint>) -> Self {
        Self { host, listeners: bindings.into_iter().map(|binding| Listener::new(binding, ports.clone())).collect() }
    }
}

// --- [PATHS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum Encryption {
    #[display("within the machine")]
    Local,
    #[display("encrypted by the mesh")]
    Mesh,
    #[display("encrypted with TLS")]
    Tls,
    #[display("encrypted with a certificate nobody can verify")]
    Unverified,
    #[display("without encryption")]
    None,
}

impl Encryption {
    fn is_protected(self) -> bool { self <= Self::Tls }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Path<H> {
    pub route: Route<H>,
    pub is_admitted: bool,
    pub endpoints: BTreeMap<String, Endpoint>,
}

impl<H> Path<H> {
    pub fn encryption(&self) -> Encryption {
        let transported = self.endpoints.values().map(|endpoint| match endpoint.transport {
            Transport::Plain => Encryption::None,
            Transport::Tls(Trust::Unverified) => Encryption::Unverified,
            Transport::Tls(Trust::Public | Trust::Authority(_) | Trust::Server(_)) => Encryption::Tls,
        });
        match self.route.reach() {
            Reach::Machine => Encryption::Local,
            Reach::Mesh => Encryption::Mesh,
            Reach::Private | Reach::Internet => transported.max().unwrap_or(Encryption::None),
        }
    }

    pub fn openings(&self) -> impl Iterator<Item = (SocketAddr, Source)> {
        let ports = self.endpoints.values().filter_map(|endpoint| endpoint.port);
        self.route.opening().into_iter().cartesian_product(ports).map(|((address, source), port)| (SocketAddr::new(address, port.get()), source))
    }

    pub fn sockets(&self) -> impl Iterator<Item = SocketAddr> {
        let endpoints = self.endpoints.values().filter(|_| self.route.reach() != Reach::Machine);
        endpoints.filter_map(Endpoint::address)
    }

    pub fn can_replace(&self, preferred: &Self) -> bool { self.encryption().is_protected() || !preferred.encryption().is_protected() }
}

impl<H: fmt::Display> fmt::Display for Path<H> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.endpoints.iter().filter_map(|(name, endpoint)| Some((name, endpoint.socket()?))).try_for_each(|(name, (host, port))| write!(out, "{name} at {host}:{port} "))?;
        write!(out, "{}", self.route)?;
        match self.encryption() {
            Encryption::Local => Ok(()),
            encryption @ (Encryption::Mesh | Encryption::Tls | Encryption::Unverified | Encryption::None) => write!(out, ", {encryption}"),
        }
    }
}

// --- [FAILURES]

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("no network connects {} with {server}", .callers.iter().format(" and "))]
pub struct Unreachable {
    pub callers: NEVec<String>,
    pub server: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{socket} did not answer: {reason}")]
pub struct Unanswered {
    pub socket: SocketAddr,
    pub reason: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [HOSTS]

pub fn unbracketed(host: &url::Host<String>) -> String { host.to_string().trim_matches(['[', ']']).to_owned() }

pub const fn ip_address(host: &url::Host<String>) -> Option<IpAddr> {
    match *host {
        url::Host::Ipv4(address) => Some(IpAddr::V4(address)),
        url::Host::Ipv6(address) => Some(IpAddr::V6(address)),
        url::Host::Domain(_) => None,
    }
}

pub const fn ip_host(address: IpAddr) -> url::Host<String> {
    match address {
        IpAddr::V4(address) => url::Host::Ipv4(address),
        IpAddr::V6(address) => url::Host::Ipv6(address),
    }
}

// --- [SELECTION]

impl<H: Clone + Ord + fmt::Display> Topology<H> {
    pub fn paths<P: Ord>(&self, caller: &Caller<H, P>, server: &Server<H, P>) -> Result<NEVec<Path<H>>, Unreachable> {
        let paths = server.listeners.iter().flat_map(|listener| self.ways(caller, server.host.as_ref(), listener));
        let paths = paths.sorted_by_cached_key(|path| self.rank([(&caller.host, path)]));
        NEVec::try_from_vec(paths.collect()).ok_or_else(|| self.apart(NEVec::new(&caller.host), server))
    }

    pub fn common_paths<P: Ord>(&self, callers: &NEVec<Caller<H, P>>, server: &Server<H, P>) -> Result<NEVec<NEVec<Path<H>>>, Unreachable> {
        let shared = server.listeners.iter().filter_map(|listener| {
            let paths = callers.iter().map(|caller| self.ways(caller, server.host.as_ref(), listener).min_by_key(|path| self.rank([(&caller.host, path)])));
            NEVec::try_from_vec(paths.collect::<Option<Vec<_>>>()?)
        });
        let ranked = shared.sorted_by_cached_key(|paths| self.rank(callers.iter().map(|caller| &caller.host).zip(paths)));
        NEVec::try_from_vec(ranked.collect()).ok_or_else(|| self.apart(callers.nonempty_iter().map(|caller| &caller.host).collect(), server))
    }

    fn ways<P: Ord>(&self, Caller { host, namespace, project }: &Caller<H, P>, server: Option<&H>, Listener { binding, endpoints }: &Listener<P>) -> impl Iterator<Item = Path<H>> {
        let (near, is_beside) = (self.host(host), server == Some(host));
        let routes = match (binding, namespace) {
            (Binding::Loopback, Namespace::Host) if is_beside => vec![Route::new(Carrier::Loopback)],
            (Binding::Bridge { .. }, Namespace::Container) if is_beside => vec![Route::new(Carrier::Bridge)],
            (Binding::Loopback | Binding::Bridge { .. }, _) => Vec::new(),
            (Binding::Address { address, .. }, _) if is_beside => {
                let from = match namespace {
                    Namespace::Host => Some(address.extent()),
                    Namespace::Container => None,
                    Namespace::Pod { range } => Some(*range),
                };
                let is_dialed = |own: &&Interface<H>| own.attachment.extent() == address.extent() && from.is_none_or(|range| range.addr().is_ipv4() == own.is_ipv4());
                let dialed = near.into_iter().flat_map(|host| &host.interfaces).filter(is_dialed);
                dialed.map(|own| Route { to: Some(own.attachment), from: from.map(|range| [range].into()), ..Route::new(Carrier::Own) }).collect()
            }
            (Binding::Address { address, .. }, _) => {
                let links = server.into_iter().flat_map(|server| self.between(host, server));
                links.filter(|route| route.to.is_some_and(|to| to.extent() == address.extent())).collect()
            }
            (Binding::Internet { .. }, _) => near.map_or_else(|| vec![Route::new(Carrier::Internet)], |host| host.exits().collect()),
        };
        routes.into_iter().map(move |route| {
            let is_admitted = match binding {
                Binding::Loopback | Binding::Address { admits: None, .. } | Binding::Internet { admits: None } => true,
                Binding::Bridge { projects } => projects.contains(project),
                Binding::Address { admits: Some(ranges), .. } | Binding::Internet { admits: Some(ranges) } => {
                    let is_listed = |source: &IpNet| ranges.iter().any(|range| range.contains(source));
                    let is_itself = route.carrier == Carrier::Own && *namespace == Namespace::Host;
                    is_itself || route.from.as_ref().is_some_and(|sources| !sources.is_empty() && sources.iter().all(is_listed))
                }
            };
            Path { route, is_admitted, endpoints: endpoints.clone() }
        })
    }

    fn rank<'path>(&self, paths: impl IntoIterator<Item = (&'path H, &'path Path<H>)>) -> (bool, bool, Vec<(Reach, Option<(bool, usize)>, Route<H>)>)
    where H: 'path {
        let paths = paths.into_iter().collect::<Vec<_>>();
        let is_open = paths.iter().any(|(_, path)| !path.encryption().is_protected());
        let is_refused = paths.iter().any(|(_, path)| !path.is_admitted);
        let routes = paths.into_iter().map(|(caller, Path { route, .. })| (route.reach(), self.mesh_order(caller, route), route.clone()));
        (is_open, is_refused, routes.sorted().rev().collect())
    }

    fn mesh_order(&self, caller: &H, route: &Route<H>) -> Option<(bool, usize)> {
        let Carrier::Mesh { network, .. } = &route.carrier else { return None };
        let interfaces = &self.host(caller)?.interfaces;
        Some((route.to?.address.is_none(), interfaces.iter().position(|interface| interface.network.is_encrypted() && interface.network.name == *network)?))
    }

    fn apart<P: Ord>(&self, callers: NEVec<&H>, server: &Server<H, P>) -> Unreachable {
        let located = |id: &H| self.host(id).map_or_else(|| format!("{id} (no reported address)"), |host| format!("{id} ({host})"));
        Unreachable { callers: callers.into_nonempty_iter().map(located).collect(), server: server.host.as_ref().map_or_else(|| "a server that listens nowhere".to_owned(), located) }
    }
}

pub async fn select<K: Ord, H, E: From<Unanswered>>(
    candidates: BTreeMap<K, NEVec<Path<H>>>,
    dial: impl AsyncFnOnce(BTreeSet<SocketAddr>) -> Result<BTreeMap<SocketAddr, String>, E>,
) -> Result<BTreeMap<K, Path<H>>, E> {
    let sockets = candidates.values().flat_map(|paths| paths.iter().filter(move |path| path.can_replace(paths.first()))).flat_map(Path::sockets).collect::<BTreeSet<_>>();
    let silent = if sockets.is_empty() { BTreeMap::new() } else { dial(sockets).await? };
    let failure = |path: &Path<H>| {
        let (&socket, reason) = path.sockets().find_map(|socket| silent.get_key_value(&socket))?;
        Some(Unanswered { socket, reason: reason.clone() })
    };
    let selected = candidates.into_iter().map(|(server, paths)| {
        let (first, mut others) = paths.into_nonempty_iter().next();
        let Some(unanswered) = failure(&first) else { return Ok((server, first)) };
        let answering = others.find(|other| other.can_replace(&first) && failure(other).is_none());
        answering.map(|path| (server, path)).ok_or_else(|| unanswered.into())
    });
    selected.collect()
}
