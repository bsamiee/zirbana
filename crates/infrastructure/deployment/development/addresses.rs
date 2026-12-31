use core::iter;
use core::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Arc, nonpoison};

use serde::de::DeserializeOwned;
use tokio::net::{TcpStream, UnixStream};
use tokio::sync::{Mutex, watch};
use tokio::time::sleep;
use tokio_util::task::AbortOnDropHandle;
use zirbana::app::process::Ready;
use zirbana::project::Document;
use zirbana::reference::{Address, ProcessReference};
use zirbana_docker::Project;
use zirbana_docker::ports::{self, Reservation};
use zirbana_leases::{Client, Handle, Lease, LeaseError};
use zirbana_reverse_proxy::tcp::{Upstream, forward};

use super::sessions::{ComponentKey, LeaseRequest, RelayRequest, SessionKey, Status};
use crate::host::paths::EngineHome;
use crate::state::checkouts::{Listening, Records, listening};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [LISTENERS]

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

// --- [PORTS]

pub(super) async fn draw(home: EngineHome<'_>, workloads: BTreeSet<Address>) -> Result<BTreeMap<Address, NonZero<u16>>, DeploymentError> {
    let (Records { ports: elsewhere, .. }, _) = Records::read(home).await?;
    let mut candidates = ports::lasting(&elsewhere);
    let drawing = workloads.into_iter().map(|workload| {
        let reserved = ports::reserve(&mut candidates)?.ok_or_else(|| io::Error::from(io::ErrorKind::AddrInUse))?;
        Ok::<_, DeploymentError>((workload, reserved.port))
    });
    drawing.collect()
}

// --- [ROUTES]

#[derive(Debug, Clone, Copy)]
struct Program {
    port: Option<NonZero<u16>>,
    upstream: Upstream,
}

#[derive(Debug)]
struct Route {
    container: Upstream,
    program: Option<Program>,
    upstream: watch::Sender<Upstream>,
}

impl Default for Route {
    fn default() -> Self { Self { container: Upstream::Gone, program: None, upstream: watch::Sender::new(Upstream::Gone) } }
}

impl Route {
    fn publish(&self) { self.upstream.send_replace(self.program.map_or(self.container, |program| program.upstream)); }
}

#[derive(Debug, Default, Clone)]
pub(super) struct Routes(Arc<nonpoison::Mutex<BTreeMap<ComponentKey, Route>>>);

impl Routes {
    fn change<T>(&self, workload: &ComponentKey, change: impl FnOnce(&mut Route) -> T) -> T {
        let mut routes = self.0.lock();
        let route = routes.entry(workload.clone()).or_default();
        let changed = change(route);
        route.publish();
        changed
    }

    pub(super) fn follow(&self, workload: &ComponentKey) -> watch::Receiver<Upstream> { self.change(workload, |route| route.upstream.subscribe()) }

    pub(super) fn direct(&self, workload: &ComponentKey, container: Upstream) { self.change(workload, |route| route.container = container); }

    pub(super) fn start(&self, workload: ComponentKey) -> Started<'_> {
        self.direct(&workload, Upstream::Awaited);
        Started { routes: self, workload }
    }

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

    pub(super) fn substituted(&self) -> BTreeSet<ComponentKey> { self.0.lock().iter().filter(|(_, route)| route.program.is_some()).map(|(process, _)| process.clone()).collect() }

    pub(super) fn suspend(&self, workload: &ComponentKey) {
        self.change(workload, |route| {
            route.program.iter_mut().for_each(|program| program.upstream = Upstream::Awaited);
            route.container = match route.container {
                Upstream::Gone => Upstream::Gone,
                Upstream::Awaited | Upstream::At(_) => Upstream::Awaited,
            };
        });
    }

    pub(super) fn restore(&self, workload: &ComponentKey) { self.change(workload, |route| route.program = None); }
}

#[derive(Debug)]
pub(super) struct Started<'routes> {
    routes: &'routes Routes,
    workload: ComponentKey,
}

impl Drop for Started<'_> {
    fn drop(&mut self) { self.routes.direct(&self.workload, Upstream::Gone); }
}

// --- [LEASES]

#[derive(Debug)]
struct Leased<K, V = ()>(BTreeMap<K, (Handle, V)>);

impl<K, V> Default for Leased<K, V> {
    fn default() -> Self { Self(BTreeMap::new()) }
}

impl<K: Ord + Clone, V: DeserializeOwned> Leased<K, V> {
    async fn acquire(&mut self, client: &mut Client<UnixStream>, wanted: &BTreeSet<K>, request: impl Fn(&K) -> LeaseRequest) -> Result<(), DeploymentError> {
        for key in wanted {
            if let Entry::Vacant(place) = self.0.entry(key.clone()) {
                let Lease { handle, values } = client.acquire(&request(key)).await.map_err(failed)?;
                place.insert((handle, values));
            }
        }
        Ok(())
    }

    async fn retain(&mut self, client: &mut Client<UnixStream>, wanted: &BTreeSet<K>) -> Result<(), DeploymentError> {
        let former = self.0.iter().filter(|(key, _)| !wanted.contains(*key)).map(|(key, (handle, _))| (key.clone(), handle.clone())).collect::<Vec<_>>();
        for (key, handle) in former {
            client.release(handle).await.map_err(failed)?;
            self.0.remove(&key);
        }
        Ok(())
    }
}

#[derive(Debug)]
struct Leases {
    client: Client<UnixStream>,
    components: Leased<Address>,
    listeners: Leased<Address, NonZero<u16>>,
    relays: Leased<RelayRequest>,
    substitution: Option<Handle>,
}

#[derive(Debug)]
pub(crate) struct Addresses {
    project: Project,
    leases: Mutex<Leases>,
}

impl Addresses {
    pub(crate) fn new(project: Project, client: Client<UnixStream>) -> Self {
        Self { project, leases: Mutex::new(Leases { client, components: Leased::default(), listeners: Leased::default(), relays: Leased::default(), substitution: None }) }
    }

    fn key(&self, component: &Address) -> ComponentKey { ComponentKey { session: SessionKey::of(&self.project), component: component.clone() } }

    // --- [COMPONENTS]

    pub(crate) async fn hold(&self, components: &BTreeSet<Address>) -> Result<(), DeploymentError> {
        let Leases { client, components: leased, .. } = &mut *self.leases.lock().await;
        leased.acquire(client, components, |component| LeaseRequest::Component(self.key(component))).await
    }

    pub(crate) async fn retain(&self, components: &BTreeSet<Address>) -> Result<(), DeploymentError> {
        let Leases { client, components: leased, .. } = &mut *self.leases.lock().await;
        leased.retain(client, components).await
    }

    pub(crate) async fn substituted(&self) -> Result<BTreeSet<Address>, DeploymentError> {
        let Status { substituted, .. } = self.leases.lock().await.client.status().await.map_err(failed)?;
        let own = SessionKey::of(&self.project);
        Ok(substituted.into_iter().filter(|process| process.session == own).map(|process| process.component).collect())
    }

    // --- [ADDRESSES]

    pub(crate) async fn open(&self, recorded: &BTreeMap<Address, NonZero<u16>>, workloads: &BTreeSet<Address>) -> Result<BTreeMap<Address, NonZero<u16>>, DeploymentError> {
        let Leases { client, listeners, .. } = &mut *self.leases.lock().await;
        listeners.acquire(client, workloads, |workload| LeaseRequest::Listener { workload: self.key(workload), port: recorded.get(workload).copied() }).await?;
        listeners.retain(client, workloads).await?;
        Ok(listeners.0.iter().map(|(workload, (_, port))| (workload.clone(), *port)).collect())
    }

    pub(crate) async fn direct(&self, workload: &Address, upstream: Upstream) -> Result<(), DeploymentError> {
        let Leases { client, listeners, .. } = &mut *self.leases.lock().await;
        let Some((handle, _)) = listeners.0.get(workload) else { return Ok(()) };
        client.perform(handle, &upstream).await.map_err(failed)
    }

    pub(crate) async fn substitute(&self, process: &ProcessReference, document: &Document) -> Result<Option<NonZero<u16>>, DeploymentError> {
        let (mut leases, workload) = (self.leases.lock().await, Address::from(process));
        let listener = leases.listeners.0.get(&workload).zip(listening(&self.project, document).find(|listening| listening.workload == workload));
        let relay =
            listener.map(|(&(_, published), Listening { alias, port, .. })| RelayRequest { folder: self.project.folder.clone(), alias, port, target: (Ipv4Addr::LOCALHOST, published.get()).into() });
        let Lease { handle, values } = leases.client.acquire(&LeaseRequest::Substitute { process: self.key(&workload), relay }).await.map_err(failed)?;
        leases.substitution = Some(handle);
        Ok(values)
    }

    pub(crate) async fn restore(&self) -> Result<(), DeploymentError> {
        let Leases { client, substitution, .. } = &mut *self.leases.lock().await;
        match substitution.take() {
            Some(handle) => client.release(handle).await.map_err(failed),
            None => Ok(()),
        }
    }

    pub(crate) async fn relay(&self, relay: RelayRequest) -> Result<(), DeploymentError> {
        let (Leases { client, relays, .. }, wanted) = (&mut *self.leases.lock().await, BTreeSet::from([relay]));
        relays.acquire(client, &wanted, |relay| LeaseRequest::Relay { session: SessionKey::of(&self.project), relay: relay.clone() }).await?;
        relays.retain(client, &wanted).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn failed(source: LeaseError) -> DeploymentError { DeploymentError::from(source).during("give a program its address") }
