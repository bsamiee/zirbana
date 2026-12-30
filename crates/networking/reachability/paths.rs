use core::{
    error::Error,
    fmt,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    num::NonZero,
};
use std::collections::{BTreeMap, BTreeSet};

use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::{NEBTreeMap, NEBTreeSet, NEVec, NonEmptyIterator};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::networks::{Attachment, Carrier, Host, Interface, Link, Opening, Topology};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CALLERS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Namespace {
    Host,
    Container,
    Pod { range: IpNet },
}

#[derive(Debug)]
pub struct Caller<'caller, H, P> {
    pub host: &'caller H,
    pub namespace: Namespace,
    pub project: &'caller P,
}

// --- [ROUTES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display(rename_all = "lowercase")]
pub enum Reach {
    Machine,
    Mesh,
    Private,
    Internet,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Route<H> {
    Bridge,
    Loopback,
    Own {
        to: Attachment,
        #[schemars(with = "Option<String>")]
        from: Option<IpNet>,
    },
    Link(Link<H>),
    Internet {
        #[schemars(with = "Option<BTreeSet<String>>")]
        from: Option<BTreeSet<IpNet>>,
    },
}

impl<H> Route<H> {
    #[must_use]
    pub fn identified<I>(self, by: impl FnOnce(H) -> I) -> Route<I> {
        match self {
            Self::Bridge => Route::Bridge,
            Self::Loopback => Route::Loopback,
            Self::Own { to, from } => Route::Own { to, from },
            Self::Link(Link { carrier, to, from }) => Route::Link(Link { carrier: carrier.identified(by), to, from }),
            Self::Internet { from } => Route::Internet { from },
        }
    }

    #[must_use]
    pub const fn reach(&self) -> Reach {
        match self {
            Self::Bridge | Self::Loopback | Self::Own { .. } => Reach::Machine,
            Self::Link(Link { carrier: Carrier::Mesh { .. }, .. }) => Reach::Mesh,
            Self::Link(Link { carrier: Carrier::Network { .. } | Carrier::Peering { .. } | Carrier::Gateway { .. }, .. }) => Reach::Private,
            Self::Internet { .. } => Reach::Internet,
        }
    }

    #[must_use]
    pub fn sources(&self) -> BTreeSet<IpNet> {
        match self {
            Self::Bridge | Self::Loopback => BTreeSet::new(),
            Self::Own { from, .. } => from.iter().copied().collect(),
            Self::Link(link) => [link.from.extent()].into(),
            Self::Internet { from } => from.iter().flatten().copied().collect(),
        }
    }

    #[must_use]
    pub fn opening(&self) -> Option<Opening> {
        match self {
            Self::Own { to, from } => Some(Opening { source: from.filter(|from| *from != to.extent())?, device: None, address: to.address? }),
            Self::Link(link) => link.opening(),
            Self::Bridge | Self::Loopback | Self::Internet { .. } => None,
        }
    }
}

impl<H: fmt::Display> fmt::Display for Route<H> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bridge | Self::Loopback | Self::Own { .. } => write!(out, "on the same machine"),
            Self::Link(link) => write!(out, "{}", link.carrier),
            Self::Internet { .. } => write!(out, "over the internet"),
        }
    }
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
        let filtered = |admits: &Option<BTreeSet<IpNet>>| match (admits, NEBTreeSet::try_from_set(route.sources())) {
            (None, _) => Admission::Open,
            (Some(_), None) if matches!(route, Route::Internet { from: Some(_) }) => Admission::Private,
            (Some(_), None) => Admission::Unreported,
            (Some(ranges), Some(sources)) if sources.iter().all(|source| ranges.iter().any(|range| range.contains(source))) => Admission::Open,
            (Some(_), Some(sources)) => Admission::Ranges(sources),
        };
        match (self, route) {
            (Self::Loopback, Route::Loopback) => Some(Admission::Open),
            (Self::Bridge { projects }, Route::Bridge) if projects.contains(project) => Some(Admission::Open),
            (Self::Bridge { .. }, Route::Bridge) => Some(Admission::Project),
            (Self::Address { address, .. }, Route::Own { to, from: Some(from) }) if *from == to.extent() => (address.extent() == *from).then_some(Admission::Open),
            (Self::Address { address, admits }, Route::Own { to, .. } | Route::Link(Link { to, .. })) => (address.extent() == to.extent()).then(|| filtered(admits)),
            (Self::Internet { admits }, Route::Internet { .. }) => Some(filtered(admits)),
            (Self::Loopback | Self::Bridge { .. } | Self::Address { .. } | Self::Internet { .. }, Route::Loopback | Route::Bridge | Route::Own { .. } | Route::Link(_) | Route::Internet { .. }) =>
                None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Audience {
    #[default]
    Callers,
    Networks,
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
    pub audience: Audience,
    pub ports: NEBTreeMap<String, Port>,
}

impl<P: Ord> Listener<P> {
    #[must_use]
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

// --- [PATHS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[display("{host}:{port}")]
pub struct Socket {
    pub host: url::Host<String>,
    pub port: NonZero<u16>,
}

impl Socket {
    #[must_use]
    pub fn address(&self) -> Option<SocketAddr> {
        let address = match self.host {
            url::Host::Ipv4(address) => Some(IpAddr::V4(address)),
            url::Host::Ipv6(address) => Some(IpAddr::V6(address)),
            url::Host::Domain(_) => None,
        };
        address.map(|address| SocketAddr::new(address, self.port.get()))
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
    #[must_use]
    pub const fn is_protected(self) -> bool {
        match self {
            Self::Local | Self::Mesh | Self::Tls => true,
            Self::Unverified | Self::None => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Path<H> {
    pub route: Route<H>,
    pub admission: Admission,
    pub endpoints: BTreeMap<String, Endpoint>,
}

impl<H> Path<H> {
    #[must_use]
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

    pub fn openings(&self) -> impl Iterator<Item = (Opening, NonZero<u16>)> {
        let ports = self.endpoints.values().filter_map(|endpoint| Some(endpoint.socket.as_ref()?.port));
        self.route.opening().into_iter().cartesian_product(ports)
    }

    #[must_use]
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

#[derive(Debug, Clone, PartialEq, Eq, derive_more::From)]
pub struct Connection<H>(pub NEVec<Path<H>>);

impl<H> Connection<H> {
    #[must_use]
    pub fn encryption(&self) -> Encryption { self.0.nonempty_iter().map(Path::encryption).max() }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unreachable<H> {
    pub callers: NEVec<Position<H>>,
    pub server: Position<H>,
}

impl<H: fmt::Display> fmt::Display for Unreachable<H> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { write!(out, "no network connects {} with {}", self.callers.iter().format(" and "), self.server) }
}

impl<H: fmt::Debug + fmt::Display> Error for Unreachable<H> {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Position<H> {
    pub host: Option<H>,
    pub attachments: String,
}

impl<H: fmt::Display> fmt::Display for Position<H> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.host {
            Some(host) => write!(out, "{host} ({})", self.attachments),
            None => write!(out, "a server that listens nowhere"),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<H: Clone + Ord> Topology<H> {
    pub fn paths<P: Ord>(&self, caller: &Caller<'_, H, P>, server: &Server<H, P>) -> Result<NEVec<Path<H>>, Box<Unreachable<H>>> {
        let routes = self.routes(caller, server);
        let paths = server.listeners.iter().flat_map(|listener| listener.paths(&routes, caller.project));
        let paths = paths.sorted_by(|one, two| self.rank([(caller.host, one)]).cmp(&self.rank([(caller.host, two)])));
        NEVec::try_from_vec(paths.collect()).ok_or_else(|| Box::new(Unreachable { callers: NEVec::new(self.position(Some(caller.host))), server: self.position(server.host.as_ref()) }))
    }

    pub fn common_paths<P: Ord>(&self, callers: &NEVec<Caller<'_, H, P>>, server: &Server<H, P>) -> Result<NEVec<NEVec<Path<H>>>, Box<Unreachable<H>>> {
        let routed = callers.iter().map(|caller| (caller, self.routes(caller, server))).collect::<Vec<_>>();
        let shared = server.listeners.iter().filter_map(|listener| {
            let paths = routed.iter().map(|(caller, routes)| {
                let paths = listener.paths(routes, caller.project);
                paths.min_by(|one, two| self.rank([(caller.host, one)]).cmp(&self.rank([(caller.host, two)])))
            });
            NEVec::try_from_vec(paths.collect::<Option<Vec<_>>>()?)
        });
        let hosts = || callers.iter().map(|caller| caller.host);
        let ranked = shared.sorted_by(|one, two| self.rank(hosts().zip(one)).cmp(&self.rank(hosts().zip(two))));
        let apart = || Unreachable { callers: callers.nonempty_iter().map(|caller| self.position(Some(caller.host))).collect(), server: self.position(server.host.as_ref()) };
        NEVec::try_from_vec(ranked.collect()).ok_or_else(|| Box::new(apart()))
    }

    pub fn visitors<P: Ord>(&self, server: &Server<H, P>) -> BTreeSet<(Opening, NonZero<u16>)> {
        let host = server.host.as_ref().and_then(|host| self.host(host));
        let visited = server.listeners.iter().filter(|listener| listener.audience == Audience::Networks).flat_map(|listener| {
            let visitors = host.into_iter().flat_map(Host::visitors).filter(|opening| matches!(&listener.binding, Binding::Address { address, .. } if address.address == Some(opening.address)));
            visitors.flat_map(|opening| listener.ports.iter().filter_map(move |(_, port)| Some((opening.clone(), port.number?))))
        });
        visited.collect()
    }

    fn routes<P: Ord>(&self, caller: &Caller<'_, H, P>, server: &Server<H, P>) -> Vec<Route<H>> {
        let near = self.host(caller.host);
        let is_beside = server.host.as_ref() == Some(caller.host);
        let own = |interface: &Interface<H>| {
            let from = match caller.namespace {
                Namespace::Host => Some(interface.attachment.extent()),
                Namespace::Container => None,
                Namespace::Pod { range } => Some(range),
            };
            Route::Own { to: interface.attachment, from }
        };
        let local = match caller.namespace {
            Namespace::Host => Some(Route::Loopback),
            Namespace::Container => Some(Route::Bridge),
            Namespace::Pod { .. } => None,
        };
        let is_reached = |interface: &&Interface<H>| !matches!(caller.namespace, Namespace::Pod { range } if range.addr().is_ipv4() != interface.is_ipv4());
        let beside = local.into_iter().chain(near.into_iter().flat_map(|host| &host.interfaces).filter(is_reached).map(own)).filter(|_| is_beside);
        let links = server.host.iter().filter(|_| !is_beside).flat_map(|server| self.between(caller.host, server)).map(Route::Link);
        let egress = near.and_then(|host| host.egress.as_ref());
        let families = egress.into_iter().flatten().copied().into_group_map_by(|range| range.addr().is_ipv4());
        let families = families.into_values().map(|from| Some(from.into_iter().collect())).pad_using(1, |_| egress.cloned());
        beside.chain(links).chain(families.map(|from| Route::Internet { from })).collect()
    }

    fn rank<'caller, 'path>(&self, paths: impl IntoIterator<Item = (&'caller H, &'path Path<H>)>) -> (bool, bool, Vec<(Reach, Option<(bool, usize)>, &'path Route<H>)>)
    where H: 'caller {
        let paths = paths.into_iter().collect::<Vec<_>>();
        let is_open = paths.iter().any(|(_, path)| !path.encryption().is_protected());
        let is_refused = paths.iter().any(|(_, path)| path.admission != Admission::Open);
        let routes = paths.into_iter().map(|(caller, Path { route, .. })| (route.reach(), self.mesh_order(caller, route), route));
        (is_open, is_refused, routes.sorted_by(|one, two| two.cmp(one)).collect())
    }

    fn mesh_order(&self, caller: &H, route: &Route<H>) -> Option<(bool, usize)> {
        let Route::Link(Link { carrier: Carrier::Mesh { network, .. }, to, .. }) = route else { return None };
        let interfaces = &self.host(caller)?.interfaces;
        Some((to.address.is_none(), interfaces.iter().position(|interface| interface.network.is_encrypted() && interface.network.name == *network)?))
    }

    fn position(&self, host: Option<&H>) -> Position<H> {
        Position { host: host.cloned(), attachments: host.and_then(|host| self.host(host)).map_or_else(|| "no reported address".to_owned(), Host::to_string) }
    }
}
