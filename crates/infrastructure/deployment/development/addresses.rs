use core::iter;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Arc, nonpoison};

use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::time::sleep;
use tokio_util::task::AbortOnDropHandle;
use zirbana::app::process::Ready;
use zirbana::project::Document;
use zirbana::reference::{Address, ProcessReference};
use zirbana_docker::containers::Container;
use zirbana_docker::ports::{self, Reservation};
use zirbana_leases::pool::Shared;
use zirbana_reverse_proxy::tcp::{Upstream, forward};

use super::environment::Lease;
use super::sessions::{ComponentKey, RelayRequest, SessionAction, SessionKey, SessionReport};
use crate::host::paths::EngineHome;
use crate::host::progress::{Published, Serving};
use crate::state::checkouts::{Listening, Records, listening};
use crate::{DeploymentError, FailureClass, during};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct Listener {
    pub(super) port: NonZero<u16>,
    _forwarding: AbortOnDropHandle<()>,
}

impl Listener {
    pub(super) async fn open(home: EngineHome<'_>, recorded: Option<NonZero<u16>>, upstream: watch::Receiver<Upstream>) -> Result<Self, DeploymentError> {
        let Reservation { port, ipv4, ipv6 } = match ports::reserve(recorded)? {
            Some(kept) => kept,
            None => {
                let (Records { ports: elsewhere, .. }, _) = Records::read(home).await?;
                ports::reserve(ports::lasting(&elsewhere))?.ok_or_else(|| io::Error::from(io::ErrorKind::AddrInUse))?
            }
        };
        let listeners = iter::chain([ipv4], ipv6).map(|bound| {
            bound.set_nonblocking(true)?;
            tokio::net::TcpListener::from_std(bound)
        });
        let listeners = listeners.collect::<io::Result<Vec<_>>>()?;
        let forwarding = tokio::spawn(async move { forward(listeners, &upstream, Ready::within().into()).await });
        Ok(Self { port, _forwarding: AbortOnDropHandle::new(forwarding) })
    }
}

#[derive(Debug, Default, Clone)]
pub(super) struct Routes(Arc<nonpoison::Mutex<BTreeMap<ComponentKey, Route>>>);

impl Routes {
    pub(super) fn follow(&self, workload: &ComponentKey) -> watch::Receiver<Upstream> { self.change(workload, |route| route.upstream.subscribe()) }
    pub(super) fn direct(&self, workload: &ComponentKey, container: Upstream) { self.change(workload, |route| route.container = container); }
    pub(super) fn restore(&self, workload: &ComponentKey) { self.change(workload, |route| route.program = None); }

    pub(super) fn reserve(&self, process: &ComponentKey, declared: Option<NonZero<u16>>, elsewhere: BTreeSet<NonZero<u16>>) -> Result<Option<Reservation>, DeploymentError> {
        let mut routes = self.0.lock();
        let taken = routes.values().filter_map(|route| route.program?.port).chain(elsewhere).collect::<BTreeSet<_>>();
        let route = routes.entry(process.clone()).or_default();
        let is_vacant = route.program.is_none();
        is_vacant.ok_or_else(|| DeploymentError::reported(FailureClass::Refused, format!("a program of this computer already runs in place of `{}`. End it first", process.component)))?;
        let reserving = declared.map(|port| {
            let candidates = iter::chain([port], ports::lasting(&taken)).filter(|port| !taken.contains(port));
            ports::reserve(candidates)?.ok_or_else(|| io::Error::from(io::ErrorKind::AddrInUse))
        });
        let reserved = reserving.transpose()?;
        route.program = Some(Program { port: reserved.as_ref().map(|reservation| reservation.port), upstream: Upstream::Awaited });
        route.publish();
        Ok(reserved)
    }

    pub(super) fn lead(&self, process: &ComponentKey, port: NonZero<u16>) -> AbortOnDropHandle<()> {
        const INTERVAL: Duration = Duration::from_millis(50);
        let (routes, process) = (self.clone(), process.clone());
        let addresses = [SocketAddr::from((Ipv4Addr::LOCALHOST, port.get())), SocketAddr::from((Ipv6Addr::LOCALHOST, port.get()))];
        let answer = async move || TcpStream::connect(&addresses[..]).await?.peer_addr();
        AbortOnDropHandle::new(tokio::spawn(async move {
            let address = loop {
                match answer().await {
                    Ok(address) => break address,
                    Err(_) => sleep(INTERVAL).await,
                }
            };
            routes.change(&process, |route| route.program.iter_mut().for_each(|program| program.upstream = Upstream::At(address)));
        }))
    }

    pub(super) fn substituted(&self, session: &SessionKey) -> BTreeSet<Address> {
        let routes = self.0.lock();
        let substituted = routes.iter().filter(|(process, route)| process.session == *session && route.program.is_some());
        substituted.map(|(process, _)| process.component.clone()).collect()
    }

    pub(super) fn suspend(&self, workload: &ComponentKey) {
        self.change(workload, |route| {
            route.program.iter_mut().for_each(|program| program.upstream = Upstream::Awaited);
            route.container = match route.container {
                Upstream::Gone => Upstream::Gone,
                Upstream::Awaited | Upstream::At(_) => Upstream::Awaited,
            };
        });
    }

    fn change<T>(&self, workload: &ComponentKey, change: impl FnOnce(&mut Route) -> T) -> T {
        let mut routes = self.0.lock();
        let route = routes.entry(workload.clone()).or_default();
        let changed = change(route);
        route.publish();
        changed
    }
}

impl Shared for Routes {
    type Key = ComponentKey;
    type Value = Arc<Listener>;
    type Error = DeploymentError;
}

#[derive(Debug, Clone)]
pub(super) struct Led {
    container: String,
    target: SocketAddr,
    published: Published,
}

#[derive(Debug)]
struct Route {
    container: Upstream,
    program: Option<Program>,
    upstream: watch::Sender<Upstream>,
}

impl Route {
    fn publish(&self) { self.upstream.send_replace(self.program.map_or(self.container, |program| program.upstream)); }
}

impl Default for Route {
    fn default() -> Self { Self { container: Upstream::Gone, program: None, upstream: watch::Sender::new(Upstream::Gone) } }
}

#[derive(Debug, Clone, Copy)]
struct Program {
    port: Option<NonZero<u16>>,
    upstream: Upstream,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn draw(home: EngineHome<'_>, workloads: BTreeSet<Address>) -> Result<BTreeMap<Address, NonZero<u16>>, DeploymentError> {
    let (Records { ports: elsewhere, .. }, _) = Records::read(home).await?;
    let mut candidates = ports::lasting(&elsewhere);
    let drawing = workloads.into_iter().map(|workload| {
        let reserved = ports::reserve(&mut candidates)?.ok_or_else(|| io::Error::from(io::ErrorKind::AddrInUse))?;
        Ok::<_, DeploymentError>((workload, reserved.port))
    });
    drawing.collect()
}

impl Lease {
    pub(super) async fn perform(&self, action: SessionAction) -> Result<SessionReport, DeploymentError> {
        self.held.lock().await.perform(&action).await.map_err(during("change what the session holds"))
    }

    pub(super) async fn open(&self, recorded: &BTreeMap<Address, NonZero<u16>>, workloads: BTreeSet<Address>) -> Result<BTreeMap<Address, NonZero<u16>>, DeploymentError> {
        let ports = workloads.into_iter().map(|workload| {
            let port = recorded.get(&workload).copied();
            (workload, port)
        });
        Ok(self.perform(SessionAction::Listen(ports.collect())).await?.ports)
    }

    pub(super) async fn lead(&self, workload: &Address, container: &str, target: SocketAddr, published: Published) -> Result<(), DeploymentError> {
        self.perform(SessionAction::Lead(workload.clone(), Upstream::At(target))).await?;
        self.led.lock().insert(workload.clone(), Led { container: container.to_owned(), target, published });
        Ok(())
    }

    pub(super) async fn follow<'held>(&self, workload: &Address, running: impl Iterator<Item = &'held Container>) -> Option<Serving> {
        let led = self.led.lock().get(workload).cloned();
        let held = running.min_by_key(|held| led.as_ref().is_none_or(|led| led.container != held.id))?;
        let Some(Led { target, published, .. }) = led else { return Some(held.into()) };
        if let Some(next) = held.endpoint(published.port, IpAddr::is_loopback).filter(|next| *next != target)
            && let Err(failure) = self.lead(workload, &held.id, next, published.clone()).await
        {
            tracing::warn!(%workload, error = %failure, "the container runs, and its address does not lead there yet");
        }
        Some(Serving { ports: vec![published], ..Serving::from(held) })
    }

    pub(super) async fn substitute(&self, process: &ProcessReference, document: &Document) -> Result<Option<NonZero<u16>>, DeploymentError> {
        let workload = Address::from(process);
        let declared = listening(&self.docker.project, document).find(|listening| listening.workload == workload);
        let relay = declared.map(|Listening { alias, port, .. }| RelayRequest { alias, port });
        Ok(self.perform(SessionAction::Substitute(workload, relay)).await?.program)
    }
}
