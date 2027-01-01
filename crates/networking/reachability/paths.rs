use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::{fmt, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEBTreeMap, NEBTreeSet, NEVec, NonEmptyIterator};
use schemars::JsonSchema;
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

impl<P: Ord> Binding<P> {
    fn admission<H>(&self, route: &Route<H>, project: &P) -> Option<Admission> {
        let filtered = |admits: &Option<BTreeSet<IpNet>>| match (admits, route.from.clone().map(NEBTreeSet::try_from_set)) {
            (None, _) => Admission::Open,
            (Some(_), None) => Admission::Unreported,
            (Some(_), Some(None)) => Admission::Private,
            (Some(ranges), Some(Some(sources))) if sources.iter().all(|source| ranges.iter().any(|range| range.contains(source))) => Admission::Open,
            (Some(_), Some(Some(sources))) => Admission::Ranges(sources),
        };
        match self {
            Self::Loopback => (route.carrier == Carrier::Loopback).then_some(Admission::Open),
            Self::Bridge { projects } => (route.carrier == Carrier::Bridge).then(|| if projects.contains(project) { Admission::Open } else { Admission::Project }),
            Self::Address { address, admits } => {
                let dialed = route.to.map(|to| to.extent()).filter(|dialed| *dialed == address.extent())?;
                let is_itself = route.carrier == Carrier::Own && route.from.iter().flatten().eq([&dialed]);
                Some(if is_itself { Admission::Open } else { filtered(admits) })
            }
            Self::Internet { admits } => (route.carrier == Carrier::Internet).then(|| filtered(admits)),
        }
    }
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Transport {
    #[default]
    Plain,
    Tls(Trust),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Port {
    pub transport: Transport,
    pub hostname: Option<url::Host<String>>,
    pub number: Option<NonZero<u16>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Listener<P: Ord> {
    pub binding: Binding<P>,
    pub ports: NEBTreeMap<String, Port>,
}

impl<P: Ord> Listener<P> {
    pub fn endpoints(&self) -> BTreeMap<String, Endpoint> {
        let host = match &self.binding {
            Binding::Loopback => Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            Binding::Address { address, .. } => address.address,
            Binding::Bridge { .. } | Binding::Internet { .. } => None,
        };
        let endpoints = self.ports.iter().map(|(name, Port { transport, hostname, number })| {
            let socket = number.and_then(|port| host.map(|address| Socket::from((address, port))).or_else(|| Some(Socket { host: hostname.clone()?, port })));
            (name.clone(), Endpoint { transport: transport.clone(), server_name: hostname.clone().filter(|_| host.is_some()), socket })
        });
        endpoints.collect()
    }

    fn paths<H: Clone>(&self, routes: &[Route<H>], project: &P) -> impl Iterator<Item = Path<H>> {
        let endpoints = self.endpoints();
        routes.iter().filter_map(move |route| Some(Path { route: route.clone(), admission: self.binding.admission(route, project)?, endpoints: endpoints.clone() }))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Server<H, P: Ord> {
    pub host: Option<H>,
    pub listeners: Vec<Listener<P>>,
}

impl<H, P: Ord> Server<H, P> {
    pub fn listening(host: Option<H>, bindings: impl IntoIterator<Item = Binding<P>>, ports: &NEBTreeMap<String, Port>) -> Self {
        Self { host, listeners: bindings.into_iter().map(|binding| Listener { binding, ports: ports.clone() }).collect() }
    }
}

// --- [PATHS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[display("{host}:{port}")]
pub struct Socket {
    pub host: url::Host<String>,
    pub port: NonZero<u16>,
}

impl Socket {
    pub fn address(&self) -> Option<SocketAddr> {
        match self.host {
            url::Host::Ipv4(address) => Some((address, self.port.get()).into()),
            url::Host::Ipv6(address) => Some((address, self.port.get()).into()),
            url::Host::Domain(_) => None,
        }
    }
}

impl From<(IpAddr, NonZero<u16>)> for Socket {
    fn from((address, port): (IpAddr, NonZero<u16>)) -> Self {
        let host = match address {
            IpAddr::V4(address) => url::Host::Ipv4(address),
            IpAddr::V6(address) => url::Host::Ipv6(address),
        };
        Self { host, port }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    pub transport: Transport,
    pub server_name: Option<url::Host<String>>,
    pub socket: Option<Socket>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Admission {
    Open,
    Project,
    Ranges(NEBTreeSet<IpNet>),
    Private,
    Unreported,
}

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
    pub admission: Admission,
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
        let ports = self.endpoints.values().filter_map(|endpoint| Some(endpoint.socket.as_ref()?.port));
        self.route.opening().into_iter().cartesian_product(ports).map(|((address, source), port)| (SocketAddr::new(address, port.get()), source))
    }

    pub fn sockets(&self) -> impl Iterator<Item = SocketAddr> {
        let endpoints = self.endpoints.values().filter(|_| self.route.reach() != Reach::Machine);
        endpoints.filter_map(|endpoint| endpoint.socket.as_ref()?.address())
    }

    pub fn can_replace(&self, preferred: &Self) -> bool { self.encryption().is_protected() || !preferred.encryption().is_protected() }
}

impl<H: fmt::Display> fmt::Display for Path<H> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.endpoints.iter().filter_map(|(name, endpoint)| Some((name, endpoint.socket.as_ref()?))).try_for_each(|(name, socket)| write!(out, "{name} at {socket} "))?;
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

impl<H: Clone + Ord + fmt::Display> Topology<H> {
    pub fn paths<P: Ord>(&self, caller: &Caller<H, P>, server: &Server<H, P>) -> Result<NEVec<Path<H>>, Unreachable> {
        let routes = self.routes(caller, server);
        let paths = server.listeners.iter().flat_map(|listener| listener.paths(&routes, &caller.project));
        let paths = paths.sorted_by_cached_key(|path| self.rank([(&caller.host, path)]));
        NEVec::try_from_vec(paths.collect()).ok_or_else(|| self.apart(NEVec::new(&caller.host), server))
    }

    pub fn common_paths<P: Ord>(&self, callers: &NEVec<Caller<H, P>>, server: &Server<H, P>) -> Result<NEVec<NEVec<Path<H>>>, Unreachable> {
        let routed = callers.iter().map(|caller| (caller, self.routes(caller, server))).collect::<Vec<_>>();
        let shared = server.listeners.iter().filter_map(|listener| {
            let paths = routed.iter().map(|(caller, routes)| listener.paths(routes, &caller.project).min_by_key(|path| self.rank([(&caller.host, path)])));
            NEVec::try_from_vec(paths.collect::<Option<Vec<_>>>()?)
        });
        let ranked = shared.sorted_by_cached_key(|paths| self.rank(callers.iter().map(|caller| &caller.host).zip(paths)));
        NEVec::try_from_vec(ranked.collect()).ok_or_else(|| self.apart(callers.nonempty_iter().map(|caller| &caller.host).collect(), server))
    }

    fn routes<P: Ord>(&self, caller: &Caller<H, P>, server: &Server<H, P>) -> Vec<Route<H>> {
        let near = self.host(&caller.host);
        let is_beside = server.host.as_ref() == Some(&caller.host);
        let own = |interface: &Interface<H>| {
            let from = match caller.namespace {
                Namespace::Host => Some(interface.attachment.extent()),
                Namespace::Container => None,
                Namespace::Pod { range } if range.addr().is_ipv4() != interface.is_ipv4() => return None,
                Namespace::Pod { range } => Some(range),
            };
            Some(Route { to: Some(interface.attachment), from: from.map(|range| [range].into()), ..Route::new(Carrier::Own) })
        };
        let local = match caller.namespace {
            Namespace::Host => Some(Route::new(Carrier::Loopback)),
            Namespace::Container => Some(Route::new(Carrier::Bridge)),
            Namespace::Pod { .. } => None,
        };
        let beside = local.into_iter().chain(near.into_iter().flat_map(|host| &host.interfaces).filter_map(own)).filter(|_| is_beside);
        let links = server.host.iter().filter(|_| !is_beside).flat_map(|server| self.between(&caller.host, server));
        let egress = near.and_then(|host| host.egress.as_ref());
        let families = egress.into_iter().flatten().copied().into_group_map_by(|range| range.addr().is_ipv4());
        let families = families.into_values().map(|from| Some(from.into_iter().collect())).pad_using(1, |_| egress.cloned());
        beside.chain(links).chain(families.map(|from| Route { from, ..Route::new(Carrier::Internet) })).collect()
    }

    fn rank<'path>(&self, paths: impl IntoIterator<Item = (&'path H, &'path Path<H>)>) -> (bool, bool, Vec<(Reach, Option<(bool, usize)>, Route<H>)>)
    where H: 'path {
        let paths = paths.into_iter().collect::<Vec<_>>();
        let is_open = paths.iter().any(|(_, path)| !path.encryption().is_protected());
        let is_refused = paths.iter().any(|(_, path)| path.admission != Admission::Open);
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
    let candidates = candidates.into_iter().map(|(server, paths)| {
        let (first, others) = paths.into_nonempty_iter().next();
        let others = others.filter(|other| other.can_replace(&first)).collect::<Vec<_>>();
        (server, NEVec::from((first, others)))
    });
    let candidates = candidates.collect::<BTreeMap<_, _>>();
    let sockets = candidates.values().flatten().flat_map(Path::sockets).collect::<BTreeSet<_>>();
    let silent = if sockets.is_empty() { BTreeMap::new() } else { dial(sockets).await? };
    let selected = candidates.into_iter().map(|(server, paths)| {
        let answers = paths.into_nonempty_iter().map(|path| {
            let unanswered = path.sockets().find_map(|socket| silent.get_key_value(&socket));
            unanswered.map_or(Ok(path), |(&socket, reason)| Err(Unanswered { socket, reason: reason.clone() }))
        });
        Ok((server, answers.reduce(|first, next| first.or_else(|failure| next.map_err(|_| failure)))?))
    });
    selected.collect()
}
