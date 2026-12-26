use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use core::{convert::identity, iter};
use std::{
    collections::{BTreeSet, HashMap},
    io,
    net::TcpListener,
};

use bollard::models::{ContainerInspectResponse, HostConfig, PortBinding, PortMap, PortSummaryTypeEnum};
use itertools::Itertools;
use rustix::io::Errno;
use tokio::net::TcpSocket;

use crate::{Docker, DockerError};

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
    ports.flat_map(|(container, bindings)| decode_bindings(container, bindings.as_deref().filter(|bindings| !bindings.is_empty()).unwrap_or(ANY)))
}

pub fn served(held: &ContainerInspectResponse) -> impl Iterator<Item = PublishedPort> {
    let ports = held.network_settings.as_ref().and_then(|settings| settings.ports.as_ref()).into_iter().flatten();
    ports.flat_map(|(container, bindings)| decode_bindings(container, bindings.as_deref().unwrap_or_default()))
}

fn decode_bindings(container: &str, bindings: &[PortBinding]) -> impl Iterator<Item = PublishedPort> {
    let container = ContainerPort::parse(container);
    bindings.iter().filter_map(move |binding| {
        let address = binding.host_ip.as_deref().and_then(|address| address.parse::<IpAddr>().ok());
        let port = binding.host_port.as_deref().and_then(|port| port.parse().ok());
        Some(PublishedPort { container: container?, address: address.map(|address| address.to_canonical()), port })
    })
}

pub fn endpoint(held: &ContainerInspectResponse, port: NonZero<u16>, accepts: impl Fn(&IpAddr) -> bool) -> Option<SocketAddr> {
    served(held).filter(|published| published.container == ContainerPort::tcp(port)).filter_map(|published| published.socket()).find(|socket| accepts(&socket.ip()))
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

impl Docker {
    pub(crate) async fn fix_ports(&self, host: Option<&mut HostConfig>) -> Result<(), DockerError> {
        let mut occupied = requested(host.as_deref()).filter_map(|binding| binding.port).collect::<BTreeSet<_>>();
        let ports = host.into_iter().flat_map(|host| host.port_bindings.iter_mut().flat_map(HashMap::values_mut)).flat_map(|bindings| {
            let bindings = bindings.get_or_insert_default();
            if bindings.is_empty() {
                bindings.push(PortBinding::default());
            }
            bindings
        });
        let ports = ports.filter(|binding| matches!(binding.host_port.as_deref(), None | Some("" | "0"))).collect::<Vec<_>>();
        if !ports.is_empty() {
            let listed = self.containers(HashMap::new()).await?;
            occupied.extend(listed.into_iter().flat_map(|held| held.ports.into_iter().flatten()).filter_map(|port| NonZero::new(port.public_port?)));
            for binding in ports {
                let port = self.free_port(&occupied).await?;
                binding.host_port = Some(port.to_string());
                _ = occupied.insert(port);
            }
        }
        Ok(())
    }

    async fn free_port(&self, occupied: &BTreeSet<NonZero<u16>>) -> Result<NonZero<u16>, DockerError> {
        #[cfg(feature = "ssh")]
        if let crate::Host::Ssh(connection) = self.host() {
            use crate::errors::ConnectionError;
            let forward = |source| DockerError::from(ConnectionError::from(source));
            let address = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
            loop {
                let reservation = connection.forward_remote(address.into(), None).await.map_err(forward)?;
                let port = reservation.address().port().ok_or_else(|| DockerError::missing("reserved TCP port"))?;
                reservation.close().await.map_err(forward)?;
                if !occupied.contains(&port) {
                    return Ok(port);
                }
            }
        }
        unused(occupied).next().transpose()?.map(|(port, _)| port).ok_or_else(|| DockerError::missing("available TCP port"))
    }
}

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
    let is_free = |address: IpAddr| {
        let opened = if address.is_ipv4() { TcpSocket::new_v4() } else { TcpSocket::new_v6() };
        let bound = opened.and_then(|socket| socket.set_reuseaddr(true).and_then(|()| socket.bind(SocketAddr::new(address, port.get()))));
        match bound.as_ref().map_err(Errno::from_io_error) {
            Err(Some(Errno::ADDRINUSE)) => Ok(false),
            Err(Some(Errno::AFNOSUPPORT | Errno::ADDRNOTAVAIL)) => Ok(true),
            _ => bound.map(|()| true),
        }
    };
    addresses.into_iter().map(is_free).process_results(|mut answers| answers.all(identity))
}
