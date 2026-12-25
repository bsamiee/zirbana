use core::iter;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use std::collections::BTreeSet;
use std::io;
use std::net::TcpListener;

use bollard::models::{ContainerInspectResponse, HostConfig, PortBinding, PortMap, PortSummaryTypeEnum};
use itertools::Itertools;
use rustix::io::Errno;
use rustix::net::sockopt::set_socket_reuseaddr;
use rustix::net::{SocketAddrAny, SocketType, bind};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display("{number}/{protocol}")]
pub struct ContainerPort {
    pub number: NonZero<u16>,
    pub protocol: PortSummaryTypeEnum,
}

impl ContainerPort {
    #[must_use]
    pub const fn tcp(number: NonZero<u16>) -> Self { Self { number, protocol: PortSummaryTypeEnum::TCP } }

    #[must_use]
    pub fn parse(key: &str) -> Option<Self> {
        let (number, protocol) = key.split_once('/').unwrap_or((key, ""));
        let protocol = match protocol.to_ascii_lowercase().parse().ok()? {
            PortSummaryTypeEnum::EMPTY => PortSummaryTypeEnum::TCP,
            stated => stated,
        };
        Some(Self { number: number.parse().ok()?, protocol })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct PublishedPort {
    pub container: ContainerPort,
    pub address: Option<IpAddr>,
    pub port: Option<NonZero<u16>>,
}

impl PublishedPort {
    #[must_use]
    pub const fn tcp(container: NonZero<u16>, address: IpAddr, port: Option<NonZero<u16>>) -> Self { Self { container: ContainerPort::tcp(container), address: Some(address), port } }

    #[must_use]
    pub fn socket(&self) -> Option<SocketAddr> { Some(SocketAddr::new(self.address?, self.port?.get())) }

    fn overlaps(&self, other: &Self) -> bool {
        let shares_address = |(left, right): (IpAddr, IpAddr)| left == right || left.is_ipv4() == right.is_ipv4() && (left.is_unspecified() || right.is_unspecified());
        self.port.is_some() && self.port == other.port && self.container.protocol == other.container.protocol && self.address.zip(other.address).is_none_or(shares_address)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [BINDINGS]

pub fn publish(ports: impl IntoIterator<Item = PublishedPort>) -> PortMap {
    let bindings = ports.into_iter().map(|PublishedPort { container, address, port }| {
        let binding = PortBinding { host_ip: address.map(|address| address.to_string()), host_port: port.map(|port| port.to_string()) };
        (container.to_string(), binding)
    });
    bindings.into_group_map().into_iter().map(|(container, bindings)| (container, Some(bindings))).collect()
}

pub fn requested(host: Option<&HostConfig>) -> impl Iterator<Item = PublishedPort> {
    const ANY: &[PortBinding] = &[PortBinding { host_ip: None, host_port: None }];
    let ports = host.and_then(|host| host.port_bindings.as_ref()).into_iter().flatten();
    ports.flat_map(|(container, bindings)| read(container, bindings.as_deref().filter(|bindings| !bindings.is_empty()).unwrap_or(ANY)))
}

pub fn served(held: &ContainerInspectResponse) -> impl Iterator<Item = PublishedPort> {
    let ports = held.network_settings.as_ref().and_then(|settings| settings.ports.as_ref()).into_iter().flatten();
    ports.flat_map(|(container, bindings)| read(container, bindings.as_deref().unwrap_or_default()))
}

fn read(container: &str, bindings: &[PortBinding]) -> impl Iterator<Item = PublishedPort> {
    let container = ContainerPort::parse(container);
    bindings.iter().filter_map(move |binding| {
        let address = binding.host_ip.as_deref().and_then(|address| address.parse::<IpAddr>().ok());
        let port = binding.host_port.as_deref().and_then(|port| port.parse().ok());
        Some(PublishedPort { container: container?, address: address.map(|address| address.to_canonical()), port })
    })
}

pub fn endpoint(held: &ContainerInspectResponse, port: NonZero<u16>, accepts: impl Fn(&IpAddr) -> bool) -> Option<SocketAddr> {
    let sockets = served(held).filter(|published| published.container == ContainerPort::tcp(port)).filter_map(|published| published.socket());
    { sockets }.find(|socket| accepts(&socket.ip()))
}

#[must_use]
pub fn published(observed: &[ContainerInspectResponse]) -> BTreeSet<NonZero<u16>> { observed.iter().flat_map(occupied).filter_map(|published| published.port).collect() }

fn occupied(held: &ContainerInspectResponse) -> impl Iterator<Item = PublishedPort> { requested(held.host_config.as_ref()).chain(served(held)) }

pub(crate) fn conflict(next: Option<&HostConfig>, held: &ContainerInspectResponse) -> bool { requested(next).any(|next| occupied(held).any(|held| next.overlaps(&held))) }

pub(crate) fn allocated(message: &str) -> Option<NonZero<u16>> {
    let is_taken = ["address already in use", "port is already allocated"].into_iter().any(|cause| message.contains(cause));
    let port = |word: &str| word.trim_end_matches(':').split('/').next()?.rsplit_once(':')?.1.parse().ok();
    is_taken.then(|| message.split_whitespace().rev().find_map(port)).flatten()
}

// --- [RESERVATION]

pub fn reserve(port: NonZero<u16>) -> io::Result<Option<TcpListener>> {
    match TcpListener::bind((Ipv4Addr::LOCALHOST, port.get())) {
        Err(source) if source.kind() == io::ErrorKind::AddrInUse => Ok(None),
        bound => bound.and_then(|listener| Ok(is_exclusive(port)?.then_some(listener))),
    }
}

pub fn unused(unavailable: &BTreeSet<NonZero<u16>>) -> impl Iterator<Item = io::Result<(NonZero<u16>, TcpListener)>> {
    let candidates = iter::repeat_with(|| {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        match NonZero::new(listener.local_addr()?.port()) {
            Some(port) if !unavailable.contains(&port) => Ok(is_exclusive(port)?.then_some((port, listener))),
            _ => Ok(None),
        }
    });
    candidates.filter_map(Result::transpose)
}

fn is_exclusive(port: NonZero<u16>) -> io::Result<bool> {
    let addresses = cfg_select! {
        target_vendor = "apple" => [IpAddr::V6(Ipv6Addr::LOCALHOST), IpAddr::V6(Ipv6Addr::UNSPECIFIED), IpAddr::V4(Ipv4Addr::UNSPECIFIED)],
        _ => [IpAddr::V6(Ipv6Addr::LOCALHOST)],
    };
    let bound = addresses.into_iter().map(|address| SocketAddrAny::from(SocketAddr::new(address, port.get()))).try_for_each(|address| {
        let opened = cfg_select! {
            target_vendor = "apple" =>
                rustix::net::socket(address.address_family(), SocketType::STREAM, None).and_then(|socket| rustix::io::fcntl_setfd(&socket, rustix::io::FdFlags::CLOEXEC).map(|()| socket)),
            _ => rustix::net::socket_with(address.address_family(), SocketType::STREAM, rustix::net::SocketFlags::CLOEXEC, None),
        };
        match opened.and_then(|socket| set_socket_reuseaddr(&socket, true).and_then(|()| bind(&socket, &address))) {
            Err(Errno::AFNOSUPPORT | Errno::ADDRNOTAVAIL) => Ok(()),
            outcome => outcome,
        }
    });
    match bound {
        Err(Errno::ADDRINUSE) => Ok(false),
        bound => Ok(bound.map(|()| true)?),
    }
}
