use core::iter;
use core::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Arc, nonpoison};

use serde::de::DeserializeOwned;
use tokio::net::{TcpStream, UnixStream};
use tokio::sync::{Mutex, watch};
use tokio::time::sleep;
use tokio_util::task::AbortOnDropHandle;
use url::Url;
use zirbana::app::process::Ready;
use zirbana::project::Document;
use zirbana::reference::{Address, ProcessReference};
use zirbana_docker::Project;
use zirbana_docker::containers::ports::{self, Reservation};
use zirbana_leases::{Client, Handle, Lease, LeaseError};
use zirbana_reverse_proxy::tcp::{Upstream, forward};

use super::checkouts::{Checkout, Records};
use super::sessions::{ComponentKey, LeaseAction, LeaseRequest, Serves, Status, Substitute};
use crate::host::ownership::{checkout_name, network_alias};
use crate::host::paths::EngineHome;
use crate::{DeploymentError, Exchange};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, schemars::JsonSchema)]
pub struct Endpoint {
    #[schemars(with = "String")]
    pub url: Url,
    pub host: SocketAddr,
    pub network: String,
}

// --- [ENDPOINTS]

#[derive(Debug)]
struct Listening {
    workload: Address,
    name: String,
    alias: String,
    port: NonZero<u16>,
}

fn processes(project: &Project, document: &Document) -> impl Iterator<Item = Listening> {
    document.apps.iter().flat_map(move |app| {
        app.processes().filter_map(move |(process, declared)| {
            let reference = ProcessReference { app: app.id.clone(), process: process.clone() };
            let (name, alias) = (format!("{process}.{}", app.id.name()), network_alias(project, reference.hostname()));
            Some(Listening { workload: (&reference).into(), name, alias, port: app.serving_port(declared)? })
        })
    })
}

fn containers(project: &Project, document: &Document) -> impl Iterator<Item = Listening> {
    document.local.containers.iter().filter_map(move |container| {
        let name = container.id.name();
        Some(Listening { workload: (&container.id).into(), name: name.to_string(), alias: network_alias(project, name), port: container.port? })
    })
}

impl Checkout {
    #[must_use]
    #[expect(clippy::expect_used, reason = "names and a digest form a hostname")]
    pub fn endpoints(&self, project: &Project, document: &Document) -> BTreeMap<Address, Endpoint> {
        let checkout = checkout_name(project);
        let published = processes(project, document).chain(containers(project, document)).filter_map(|Listening { workload, name, alias, port }| {
            let published = self.ports.get(&workload)?.get();
            let url = format!("http://{name}.{checkout}.localhost:{published}").parse().expect("the URL of a workload");
            Some((workload, Endpoint { url, host: (Ipv4Addr::LOCALHOST, published).into(), network: format!("{alias}:{port}") }))
        });
        published.collect()
    }
}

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

pub(super) fn vacant(project: &Project, document: &Document, workloads: &BTreeSet<Address>, recorded: &BTreeMap<Address, NonZero<u16>>) -> BTreeSet<Address> {
    let listening = processes(project, document).chain(containers(project, document)).map(|listening| listening.workload);
    listening.filter(|workload| workloads.contains(workload) && !recorded.contains_key(workload)).collect()
}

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
        is_vacant.ok_or_else(|| DeploymentError::Reported(format!("a program of this computer already runs in place of `{}`. End it first", process.component)))?;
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
struct Leases {
    client: Client<UnixStream>,
    components: BTreeMap<Address, Handle>,
    listeners: BTreeMap<Address, Opened>,
    relays: BTreeMap<String, Relaying>,
    substitution: Option<Handle>,
}

#[derive(Debug)]
struct Relaying {
    handle: Handle,
    port: NonZero<u16>,
    target: SocketAddr,
}

#[derive(Debug)]
struct Opened {
    handle: Handle,
    published: NonZero<u16>,
    listening: Listening,
}

impl Leases {
    async fn acquire<V: DeserializeOwned>(&mut self, request: LeaseRequest) -> Result<Lease<V>, DeploymentError> { self.client.acquire(&request).await.map_err(failed) }

    async fn release(&mut self, handle: Handle) -> Result<(), DeploymentError> { self.client.release(handle).await.map_err(failed) }

    async fn relay(&mut self, checkout: &str, alias: &str, port: NonZero<u16>, target: SocketAddr) -> Result<(), DeploymentError> {
        match self.relays.get(alias) {
            Some(relay) if (relay.port, relay.target) == (port, target) => Ok(()),
            former => {
                let former = former.map(|relay| relay.handle);
                let Lease { handle, values: () } = self.acquire(LeaseRequest::Relay { checkout: checkout.to_owned(), alias: alias.to_owned(), port, target }).await?;
                self.relays.insert(alias.to_owned(), Relaying { handle, port, target });
                match former {
                    Some(former) => self.release(former).await,
                    None => Ok(()),
                }
            }
        }
    }
}

#[derive(Debug)]
pub(crate) struct Addresses {
    project: Project,
    leases: Mutex<Leases>,
}

impl Addresses {
    pub(crate) const fn new(project: Project, client: Client<UnixStream>) -> Self {
        Self { project, leases: Mutex::const_new(Leases { client, components: BTreeMap::new(), listeners: BTreeMap::new(), relays: BTreeMap::new(), substitution: None }) }
    }

    fn key(&self, component: &Address) -> ComponentKey { ComponentKey { checkout: self.project.name.clone(), component: component.clone() } }

    // --- [COMPONENTS]

    pub(crate) async fn hold(&self, components: &BTreeSet<Address>) -> Result<(), DeploymentError> {
        let mut leases = self.leases.lock().await;
        let missing = components.iter().filter(|component| !leases.components.contains_key(*component)).cloned().collect::<Vec<_>>();
        for component in missing {
            let Lease { handle, values: () } = leases.acquire(LeaseRequest::Component(self.key(&component))).await?;
            leases.components.insert(component, handle);
        }
        Ok(())
    }

    pub(crate) async fn retain(&self, components: &BTreeSet<Address>) -> Result<(), DeploymentError> {
        let mut leases = self.leases.lock().await;
        let former = leases.components.iter().filter(|(component, _)| !components.contains(*component)).map(|(component, &handle)| (component.clone(), handle)).collect::<Vec<_>>();
        for (component, handle) in former {
            leases.release(handle).await?;
            leases.components.remove(&component);
        }
        Ok(())
    }

    pub(crate) async fn substituted(&self) -> Result<BTreeSet<Address>, DeploymentError> {
        let Status { substituted, .. } = self.leases.lock().await.client.status().await.map_err(failed)?;
        Ok(substituted.into_iter().filter(|process| process.checkout == self.project.name).map(|process| process.component).collect())
    }

    // --- [ADDRESSES]

    pub(crate) async fn open(&self, recorded: &BTreeMap<Address, NonZero<u16>>, document: &Document, workloads: &BTreeSet<Address>) -> Result<BTreeMap<Address, NonZero<u16>>, DeploymentError> {
        let mut leases = self.leases.lock().await;
        let declared = processes(&self.project, document).chain(containers(&self.project, document)).filter(|listening| workloads.contains(&listening.workload));
        let listening = declared.map(|listening| (listening.workload.clone(), listening)).collect::<BTreeMap<_, _>>();
        let former = leases.listeners.iter().filter(|(workload, _)| !listening.contains_key(*workload)).map(|(workload, opened)| (workload.clone(), opened.handle)).collect::<Vec<_>>();
        for (workload, listening) in listening {
            match leases.listeners.get_mut(&workload) {
                Some(opened) => opened.listening = listening,
                None => {
                    let request = LeaseRequest::Listener { workload: self.key(&workload), port: recorded.get(&workload).copied(), lingers: self.project.external_network.is_none() };
                    let Lease { handle, values: published } = leases.acquire(request).await?;
                    leases.listeners.insert(workload, Opened { handle, published, listening });
                }
            }
        }
        for (workload, handle) in former {
            leases.release(handle).await?;
            leases.listeners.remove(&workload);
        }
        Ok(leases.listeners.iter().map(|(workload, opened)| (workload.clone(), opened.published)).collect())
    }

    pub(crate) async fn direct(&self, workload: &Address, upstream: Upstream) -> Result<(), DeploymentError> {
        let mut leases = self.leases.lock().await;
        let Some(handle) = leases.listeners.get(workload).map(|opened| opened.handle) else { return Ok(()) };
        leases.client.perform(handle, &LeaseAction::Direct(upstream)).await.map_err(failed)
    }

    pub(crate) async fn substitute(&self, process: &ProcessReference) -> Result<Option<NonZero<u16>>, DeploymentError> {
        let (mut leases, workload) = (self.leases.lock().await, Address::from(process));
        let serves = leases.listeners.get(&workload).map(|opened| Serves { port: opened.listening.port, published: opened.published });
        let request = Substitute { process: self.key(&workload), alias: network_alias(&self.project, process.hostname()), serves };
        let Lease { handle, values } = leases.acquire(LeaseRequest::Substitute(request)).await?;
        leases.substitution = Some(handle);
        Ok(values)
    }

    pub(crate) async fn restore(&self) -> Result<(), DeploymentError> {
        let mut leases = self.leases.lock().await;
        match leases.substitution.take() {
            Some(handle) => leases.release(handle).await,
            None => Ok(()),
        }
    }

    pub(crate) async fn relay(&self, name: &str, port: NonZero<u16>, target: SocketAddr) -> Result<(), DeploymentError> { self.leases.lock().await.relay(&self.project.name, name, port, target).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn failed(source: LeaseError) -> DeploymentError { DeploymentError::Session { exchange: Exchange::Address, source } }
