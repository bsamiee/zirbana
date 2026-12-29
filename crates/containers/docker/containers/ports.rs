use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::{num::NonZero, ops::Range};
use std::collections::{BTreeSet, HashMap};
use std::{io, net::TcpListener};

use bollard::models::{ContainerInspectResponse, HostConfig, PortBinding, PortMap, PortSummaryTypeEnum};
use itertools::Itertools;
use rand::rand_core::UnwrapErr;
use rand::{rngs::SysRng, seq::IteratorRandom};
use rustix::io::Errno;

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

#[derive(Debug)]
pub struct Reservation {
    pub port: NonZero<u16>,
    pub ipv4: TcpListener,
    pub ipv6: Option<TcpListener>,
}

impl Reservation {
    fn new(port: NonZero<u16>) -> io::Result<Self> {
        let ipv4 = TcpListener::bind((Ipv4Addr::LOCALHOST, port.get()))?;
        let ipv6 = match TcpListener::bind((Ipv6Addr::LOCALHOST, port.get())) {
            Err(error) if matches!(Errno::from_io_error(&error), Some(Errno::AFNOSUPPORT | Errno::ADDRNOTAVAIL)) => None,
            bound => Some(bound?),
        };
        cfg_select! {
            target_vendor = "apple" => {
                let bind_wildcard = |socket: io::Result<tokio::net::TcpSocket>, address: IpAddr| {
                    let socket = socket?;
                    socket.set_reuseaddr(true)?;
                    socket.bind((address, port.get()).into())
                };
                bind_wildcard(tokio::net::TcpSocket::new_v4(), Ipv4Addr::UNSPECIFIED.into())?;
                ipv6.as_ref().map_or(Ok(()), |_| bind_wildcard(tokio::net::TcpSocket::new_v6(), Ipv6Addr::UNSPECIFIED.into()))?;
            }
            _ => {}
        }
        Ok(Self { port, ipv4, ipv6 })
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
    pub(crate) async fn assign_ports(&self, host: Option<&mut HostConfig>) -> Result<(), DockerError> {
        let stated = requested(host.as_deref()).filter_map(|binding| binding.port).collect::<Vec<_>>();
        let bindings = host.into_iter().flat_map(|host| host.port_bindings.iter_mut().flat_map(HashMap::values_mut)).flat_map(|bindings| {
            let bindings = bindings.get_or_insert_default();
            bindings.resize_with(bindings.len().max(1), PortBinding::default);
            bindings
        });
        let open = bindings.filter(|binding| matches!(binding.host_port.as_deref(), None | Some("" | "0"))).collect::<Vec<_>>();
        if open.is_empty() {
            return Ok(());
        }
        let listed = self.containers(HashMap::new()).await?;
        let published = listed.iter().flat_map(|held| held.ports.iter().flatten()).filter_map(|port| NonZero::new(port.public_port?));
        let mut candidates = lasting(&published.chain(stated).collect());
        let is_local = self.host().local_socket().is_some();
        open.into_iter().try_for_each(|binding| {
            let port = if is_local { reserve(&mut candidates)?.map(|reservation| reservation.port) } else { candidates.next() };
            binding.host_port = Some(port.ok_or_else(|| DockerError::missing("available TCP port"))?.to_string());
            Ok(())
        })
    }
}

pub fn reserve(candidates: impl IntoIterator<Item = NonZero<u16>>) -> io::Result<Option<Reservation>> {
    let is_taken = |refused: &io::Error| matches!(refused.kind(), io::ErrorKind::AddrInUse | io::ErrorKind::PermissionDenied);
    candidates.into_iter().map(Reservation::new).find(|attempt| !attempt.as_ref().is_err_and(is_taken)).transpose()
}

pub fn lasting(unavailable: &BTreeSet<NonZero<u16>>) -> impl Iterator<Item = NonZero<u16>> + use<> {
    const BELOW_EPHEMERAL: Range<u16> = 10_000..32_768;
    let configured = fs_err::read_to_string("/proc/sys/net/ipv4/ip_local_port_range").unwrap_or_default();
    let outgoing = configured.split_whitespace().filter_map(|bound| bound.parse::<u16>().ok()).collect_array().map(|[first, last]| first..=last);
    let is_outgoing = |port: &NonZero<u16>| outgoing.as_ref().is_some_and(|range| range.contains(&port.get()));
    let (contested, lasting) = BELOW_EPHEMERAL.filter_map(NonZero::new).filter(|port| !unavailable.contains(port)).partition::<Vec<_>, _>(is_outgoing);
    let from_anywhere = |mut ports: Vec<NonZero<u16>>| {
        let first = (0..ports.len()).choose(&mut UnwrapErr(SysRng)).unwrap_or_default();
        ports.rotate_left(first);
        ports
    };
    from_anywhere(lasting).into_iter().chain(from_anywhere(contested))
}
