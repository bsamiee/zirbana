use core::iter;
use core::net::{IpAddr, SocketAddr};
use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
use nonempty_collections::{NEBTreeSet, NonEmptyIterator};
use serde::{Deserialize, Serialize};
use serde_with::{TryFromInto, serde_as};
use tokio::sync::{Mutex, OnceCell};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::{Subject, grouped};
use zirbana::hosting::ResourceKind;
use zirbana::names::{Domain, Name};
use zirbana::project::{Rename, Renames};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::{Edge, Hostname, Visibility};
use zirbana_docker::containers::temporary;
use zirbana_docker::{Docker, Project, projects::Observation};
use zirbana_placement::catalog::instance;
use zirbana_placement::placement::{Addressed, Intent, Placement};
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_reverse_proxy::traefik::configuration::{Endpoint, Health, Router, Routes};
use zirbana_reverse_proxy::traefik::{Drain, HandOverError, LoadedConfiguration, Proxy, Route, Switch};
use zirbana_service_manager::supervision::Stop;
use zirbana_state::records::Revision;

use self::gateway::RESOLVER;
use crate::release::{Running, evidence};
use crate::state::{Claim, Snapshot, claimed};
use crate::{DeploymentError, ownership};
use crate::{accounts::Accounts, application::process::Launch, errors::both, host::processors, network::connectivity::Paths};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod dns;
pub(crate) mod edge;
mod gateway;
pub(crate) mod liveness;

// --- [VALUES] --------------------------------------------------------------------------

const LOADS_WITHIN: Duration = Duration::from_mins(1);

pub(crate) const ROUTES: &str = "routes";

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Publication {
    pub gateway: Id<{ Kind::Machine }>,
    pub proxy: String,
    pub change: Switch,
    pub routes: Routes,
    #[serde_as(as = "BTreeMap<TryFromInto<Id<{ Kind::Machine }>>, _>")]
    pub backends: BTreeMap<Name, BTreeSet<String>>,
}

impl Publication {
    pub(crate) fn renamed(self, renames: &Renames) -> Result<Self, zirbana_state::StateFailure> {
        let backends = crate::state::renames::rekey(self.backends, |name| renames.name::<{ Kind::Machine }>(name))?;
        Ok(Self { gateway: self.gateway.renamed(renames), backends, ..self })
    }

    pub(crate) fn is_empty(&self) -> bool { self.routes == Routes::default() }

    pub(crate) fn revision(service: &str) -> Option<Revision> {
        let (name, micros) = service.rsplit_once('_')?;
        Some(Revision { at: jiff::Timestamp::from_microsecond(micros.parse().ok()?).ok()?, id: name.rsplit_once('_')?.1.parse().ok()? })
    }

    pub(crate) async fn withdraw(&self, docker: &Docker, project: &Project, within: Duration) -> Result<(), DeploymentError> { self.switch(docker, project, &Routes::default(), within).await }

    pub(crate) async fn restore(&self, docker: &Docker, project: &Project) -> Result<(), DeploymentError> { self.switch(docker, project, &self.change.previous, <Stop>::GRACE).await }

    async fn switch(&self, docker: &Docker, project: &Project, routes: &Routes, within: Duration) -> Result<(), DeploymentError> {
        let proxy = running_proxy(docker, project).await?.ok_or_else(|| refused(self.gateway.name(), "the recorded ingress proxy is not running"))?;
        let original = Switch { file: self.change.file.clone(), previous: self.routes.clone(), retired: BTreeSet::new() };
        let loaded = proxy.answering(LOADS_WITHIN).await?;
        let change = proxy.prepare(&original.file, routes, &loaded, Some(&original)).await?;
        handed_over(&proxy, &change, routes, within).await
    }

    pub(crate) async fn resume(&self, docker: &Docker, project: &Project) -> Result<(), DeploymentError> {
        let proxy = running_proxy(docker, project).await?.ok_or_else(|| refused(self.gateway.name(), "the recorded ingress proxy is not running"))?;
        self.reinstate(&proxy, proxy.answering(LOADS_WITHIN).await?, LOADS_WITHIN).await.map(drop)
    }

    async fn reinstate(&self, proxy: &Proxy<ProxyContainer<'_>>, loaded: LoadedConfiguration, within: Duration) -> Result<LoadedConfiguration, DeploymentError> {
        let file = &self.change.file;
        if proxy.is_current(file, &self.routes, &loaded).await? {
            return Ok(loaded);
        }
        proxy.install(file, &self.routes, within).await
    }
}

#[derive(Debug, Default)]
pub(crate) struct Published {
    pub standing: Option<Publication>,
    pub open: Option<Publication>,
}

pub(crate) struct Ingress<'deployment> {
    gateway: Gateway<'deployment>,
    claim: &'deployment Claim,
    observed: &'deployment Observation,
    environment: &'deployment Environment,
    placement: &'deployment Placement,
    exposure: Exposure,
    proxy: Proxy<ProxyContainer<'deployment>>,
    loaded: LoadedConfiguration,
    former: BTreeMap<&'deployment Domain, Vec<Entry>>,
    is_certified: bool,
    tunnels: Mutex<BTreeMap<Address, String>>,
    bound: NonZero<usize>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANNING]

pub(crate) fn declares(intent: &Intent, address: &Address) -> bool {
    match address.segments() {
        [Segment::Route(host)] => intent.routes.iter().any(|route| route.route.visibility == Visibility::Public && route.address.fqdn == *host),
        _ => intent.dependencies.declares(address),
    }
}

pub(crate) fn routed(placement: &Placement) -> BTreeMap<Address, Vec<&Addressed>> { grouped(placement.routes.iter().filter_map(|route| Some((claimed(route.route.target.declared()?), [route])))) }

pub(crate) fn served<'placement>(placement: &'placement Placement, workload: &Address) -> Option<(Vec<&'placement Id<{ Kind::Machine }>>, Duration)> {
    let containers = placement.resources.containers.iter().filter(|held| Address::from(&held.id) == *workload).map(|held| (vec![&held.on], &held.keep));
    let processes = placement.processes.iter().filter(|run| Address::from(&run.process) == *workload).map(|run| (run.on.keys().into_iter().collect(), &run.keep));
    containers.chain(processes).next().map(|(on, keep)| (on, keep.stop.within.into()))
}

pub(crate) fn unreachable(environment: &Environment, placement: &Placement) -> Vec<(Subject, DeploymentError)> {
    let Some(gateway) = &placement.ingress else { return Vec::new() };
    let is_reachable = |machine: &Id<{ Kind::Machine }>| machine == gateway || placement.path(gateway, machine).is_some();
    let unplaced = placement.routes.iter().filter_map(|route| {
        let Some(address) = route.route.target.declared() else {
            let reason = format!("no identity provider runs to answer at {}. Leave its route out, or lead it to an app that signs users in", route.address.fqdn);
            return Some((Segment::Instance(instance(ResourceKind::Identity.into())).into(), refused(environment.id.name(), reason)));
        };
        let is_placed = served(placement, address).is_some_and(|(on, _)| on.into_iter().all(is_reachable));
        let refusal = || refused(gateway.name(), format!("no durable private network from the ingress machine to all backends of {}", route.address.fqdn));
        (!is_placed).then(|| (claimed(address).into(), refusal()))
    });
    unplaced.collect()
}

pub(crate) fn origin(paths: &Paths<'_>, machine: &Id<{ Kind::Machine }>) -> Result<Option<IpAddr>, DeploymentError> {
    let mut serving = paths.placement.routes.iter().filter_map(|route| served(paths.placement, route.route.target.declared()?));
    let gateway = paths.placement.ingress.as_ref().filter(|gateway| *gateway != machine && serving.any(|(on, _)| on.contains(&machine)));
    Ok(gateway.map(|gateway| paths.between(gateway, machine)).transpose()?.map(|addresses| *addresses.first()))
}

pub(crate) fn owner(placement: &Placement, state: &Snapshot) -> Result<Option<Id<{ Kind::Machine }>>, DeploymentError> {
    match &placement.ingress {
        None => Ok(publications(state)?.into_iter().find(|(_, held)| !held.is_empty()).map(|(_, held)| held.gateway)),
        assigned => Ok(assigned.clone()),
    }
}

// --- [ENTRANCE]

pub(crate) const fn entry(Addressed { route, .. }: &Addressed, certified: bool) -> Entry {
    match (route.visibility, &route.edge) {
        (Visibility::Private, _) => Entry::Private,
        (Visibility::Public, Some(_)) => Entry::Edge,
        (Visibility::Public, None) if certified => Entry::Tls,
        (Visibility::Public, None) => Entry::Public,
    }
}

fn former_entries<'routes>(placement: &'routes Placement, leaving: &BTreeSet<&Domain>, loaded: &LoadedConfiguration) -> BTreeMap<&'routes Domain, Vec<Entry>> {
    let former = placement.routes.iter().filter(|stated| stated.route.visibility == Visibility::Public && leaving.contains(&stated.address.fqdn));
    former
        .map(|Addressed { address: Hostname { fqdn, .. }, route }| {
            let entries: &[Entry] = match &route.edge {
                Some(Edge::Tunnel(_)) => &[Entry::Public, Entry::Tls],
                None => &[Entry::Edge],
            };
            (fqdn, entries.iter().copied().filter(|&entry| loaded.routes_host(entry.into(), fqdn.as_ref())).collect())
        })
        .collect()
}

pub(crate) fn declared_routes(
    environment: &Environment,
    state: &Snapshot,
    placement: Option<&Placement>,
    routes: &[Addressed],
    loaded: Option<&LoadedConfiguration>,
) -> Result<BTreeMap<Address, Routes>, DeploymentError> {
    let former = placement.zip(loaded).map(|(placement, loaded)| dns::former(placement, state).map(|leaving| former_entries(placement, &leaving, loaded))).transpose()?.unwrap_or_default();
    let certified = environment.public_ingress(routes).is_some_and(|public| public.certificates.is_some());
    let mut plans = BTreeMap::<Address, Routes>::new();
    routes.iter().filter_map(|route| Some((claimed(route.route.target.declared()?), route))).try_for_each(|(owner, stated)| {
        let Addressed { address, route } = stated;
        let (path, timeout) = (route.path.as_ref().map(AsRef::as_ref), route.timeout.map(Duration::from));
        let plan = plans.entry(owner).or_default();
        entries(stated, certified, &former).try_for_each(|entry| plan.route(address.fqdn.as_ref(), path, entry.into(), matches!(entry, Entry::Tls), timeout).map(drop))
    })?;
    Ok(plans)
}

fn entries<'former>(stated: &Addressed, certified: bool, former: &'former BTreeMap<&Domain, Vec<Entry>>) -> impl Iterator<Item = Entry> + use<'former> {
    let previous = former.get(&stated.address.fqdn).filter(|_| stated.route.visibility == Visibility::Public);
    iter::once(entry(stated, certified)).chain(previous.into_iter().flatten().copied())
}

impl<'deployment> Ingress<'deployment> {
    pub(crate) async fn open(
        gateway: Gateway<'deployment>,
        claim: &'deployment Claim,
        observed: &'deployment Observation,
        (environment, placement): (&'deployment Environment, &'deployment Placement),
        exposure: Exposure,
        account: Option<&[u8]>,
        bound: NonZero<usize>,
    ) -> Result<Self, DeploymentError> {
        let (public, leaving) = (environment.public_ingress(&placement.routes), dns::former(placement, &claim.state())?);
        let (proxy, loaded) = gateway.listening(observed, &exposure, public, account, public.is_none() && !leaving.is_empty(), bound).await?;
        let (former, is_certified) = (former_entries(placement, &leaving, &loaded), public.is_some_and(|public| public.certificates.is_some()));
        Ok(Self { gateway, claim, observed, environment, placement, exposure, proxy, loaded, former, is_certified, tunnels: Mutex::default(), bound })
    }

    // --- [ROUTES]

    pub(crate) async fn publish(
        &self,
        (file, release): (&str, Revision),
        routes: &[&Addressed],
        engines: impl Fn(&Name) -> Result<(&'deployment Docker, Option<IpAddr>), DeploymentError>,
        launched: &[(Name, Launch)],
        Published { standing, open }: Published,
        record: impl AsyncFnOnce(&Publication) -> Result<(), DeploymentError>,
    ) -> Result<Publication, DeploymentError> {
        let Self { gateway, placement, exposure, proxy, loaded, .. } = self;
        routes.iter().find_map(|route| exposure.refusal(route)).map_or(Ok(()), Err)?;
        let targets = routes.iter().filter_map(|route| route.route.target.declared()).collect::<BTreeSet<_>>();
        let containers = placement.resources.containers.iter().map(|held| (Address::from(&held.id), held.on.name(), Some(gateway.project.container_name(held.id.name())), held.port));
        let processes = launched.iter().map(|(on, launch)| (Address::from(&launch.reference), on, launch.id.clone(), launch.port));
        let sockets = containers.chain(processes).filter_map(|(address, on, id, port)| targets.contains(&address).then_some((address, on, id?, port?)));
        let reading = stream::iter(sockets.collect::<Vec<_>>()).map(async |(address, on, id, port)| {
            let (endpoint, id, path) = gateway.endpoint(engines(on)?, &id, port).await?;
            Ok::<_, DeploymentError>(((address, [(endpoint, path)]), (on.clone(), [id])))
        });
        let (endpoints, backends): (Vec<_>, Vec<_>) = reading.buffer_unordered(self.bound.get()).try_collect::<Vec<_>>().await?.into_iter().unzip();
        let (mut endpoints, backends) = (grouped::<_, _, BTreeSet<_>>(endpoints), grouped(backends));
        let upstreams = targets.iter().map(|&address| {
            let ready = endpoints.remove(address).and_then(NEBTreeSet::try_from_set);
            ready.map(|ready| (address, ready)).ok_or_else(|| refused(gateway.owner.name(), format!("{address} has no ready backend")))
        });
        let upstreams = upstreams.collect::<Result<_, _>>()?;
        let same_file = |held: &Publication| held.gateway == *gateway.owner && held.change.file == file;
        let standing = standing.filter(same_file);
        let unfinished = open.as_ref().filter(|held| same_file(held));
        let current = standing.as_ref().filter(|held| open.is_none() && held.proxy == proxy.host.container && held.backends == backends).map(|held| &held.routes);
        let configured = match self.configured(routes, &upstreams, current, release).await {
            Ok(configured) => configured,
            Err(error) => {
                let restored = OptionFuture::from(unfinished.map(|held| held.restore(gateway.docker, gateway.project))).await.transpose();
                return DeploymentError::cleaned(Err(error), restored.map(drop));
            }
        };
        if current == Some(&configured)
            && proxy.is_current(file, &configured, loaded).await?
            && let Some(held) = standing
        {
            return Ok(held);
        }
        let change = proxy.prepare(file, &configured, loaded, unfinished.map(|held| &held.change)).await?;
        let previous = standing.filter(|_| change.previous == Routes::default()).map_or(change.previous, |held| held.routes);
        let previous = previous.with_additional_entry_points(&configured, [Entry::Edge.into(), Entry::Public.into(), Entry::Tls.into()]);
        let change = Switch { previous, ..change };
        let publication = Publication { gateway: gateway.owner.clone(), proxy: proxy.host.container.clone(), change, routes: configured, backends };
        record(&publication).await?;
        let drain_for = targets.iter().filter_map(|address| served(placement, address)).map(|(_, stops_within)| stops_within).max().unwrap_or(<Stop>::GRACE);
        handed_over(proxy, &publication.change, &publication.routes, drain_for).await.map(|()| publication)
    }

    async fn configured(
        &self,
        routes: &[&Addressed],
        upstreams: &BTreeMap<&Address, NEBTreeSet<(Endpoint, Option<String>)>>,
        standing: Option<&Routes>,
        release: Revision,
    ) -> Result<Routes, DeploymentError> {
        let helper = OnceCell::new();
        let active = routes.iter().filter_map(|&stated| Some((stated, upstreams.get(stated.route.target.declared()?)?)));
        let preparing = stream::iter(active).then(async |(stated, backends)| {
            let hostname = stated.address.fqdn.as_ref();
            let keep = backends.iter().next().and_then(|(_, path)| path.as_deref()).filter(|path| backends.iter().all(|(_, probe)| probe.as_deref() == Some(*path)));
            let prefix = stated.route.path.as_ref().map(AsRef::as_ref);
            let path = keep.unwrap_or_else(|| liveness::fallback(stated));
            let id = Router::identifier(entry(stated, self.is_certified).into(), hostname, prefix);
            let probing = stream::iter(backends.iter()).map(async |(backend, _)| {
                let current = standing.and_then(|held| held.health(&id, backend)).filter(|held| held.path == path && (keep.is_none() || held.status.is_none()));
                let expected = match current {
                    Some(held) => held.status,
                    None => {
                        let helper = helper
                            .get_or_try_init(|| {
                                let network = format!("container:{}", self.proxy.host.container);
                                temporary::Container::in_network(self.gateway.docker, &self.gateway.project.namespace, network)
                            })
                            .await?;
                        let status = gateway::status(helper, backend, hostname, path).await?;
                        let healthy = liveness::accepts(status, keep.is_none());
                        healthy.ok_or_else(|| refused(self.gateway.owner.name(), format!("backend {backend} is not ready: {hostname}{path} answered HTTP {status}")))?;
                        status.is_client_error().then_some(status.as_u16())
                    }
                };
                Ok::<_, DeploymentError>((backend.clone(), Health::http(hostname.to_owned(), path.to_owned(), liveness::INTERVAL, liveness::TIMEOUT, expected)))
            });
            let health = probing.buffer_unordered(self.bound.get()).try_collect::<BTreeMap<_, _>>().await?;
            let endpoints = backends.nonempty_iter().map(|(backend, _)| backend.clone()).collect::<NEBTreeSet<_>>();
            Ok::<_, DeploymentError>((stated, endpoints, health))
        });
        let prepared = preparing.try_collect::<Vec<_>>().await;
        let closed = OptionFuture::from(helper.into_inner().map(temporary::Container::close)).await.transpose().map(drop).map_err(DeploymentError::from);
        let prepared = DeploymentError::cleaned(prepared, closed)?;
        let configurations = prepared.iter().flat_map(|(stated @ Addressed { route, address }, backends, health)| {
            let (path, response_timeout) = (route.path.as_ref().map(AsRef::as_ref), route.timeout.map(Duration::from));
            let through = move |entry: Entry| Route {
                host: address.fqdn.as_ref(),
                path,
                entry_point: entry.into(),
                terminates_tls: matches!(entry, Entry::Tls),
                backends,
                response_timeout,
                health: Some(health),
            };
            entries(stated, self.is_certified, &self.former).map(through)
        });
        let mut configuration = Routes::new(configurations)?;
        configuration.services = configuration
            .services
            .into_iter()
            .map(|(id, service)| {
                let name = configuration.routers.get_mut(&id).map(|router| {
                    let previous = standing.and_then(|held| held.routers.get(&id).filter(|prior| held.services.get(&prior.service) == Some(&service)));
                    router.service = previous.map_or_else(|| format!("{id}_{}_{}", release.id, release.at.as_microsecond()), |prior| prior.service.clone());
                    router.service.clone()
                });
                (name.unwrap_or(id), service)
            })
            .collect();
        Ok(configuration)
    }

    // --- [NAMES]

    pub(crate) async fn announce(&self, host: &Domain, accounts: &Accounts, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
        let owner = self.gateway.owner.name();
        let stated = self.placement.routes.iter().find(|stated| stated.route.visibility == Visibility::Public && stated.address.fqdn == *host);
        let Addressed { address: Hostname { zone: declared, .. }, route } = stated.ok_or_else(|| refused(owner, format!("no public route leads {host} here")))?;
        let zone = &accounts.zone_client(declared).await?;
        if let Some(Edge::Tunnel(tunnel)) = &route.edge {
            let hostname = self.tunnels.lock().await.get(&edge::tunnel_of(declared)).cloned().ok_or_else(|| refused(owner, format!("the tunnel of {host} is not connected")))?;
            if let Some(rules) = accounts.cache_rules(declared, zone.zone())? {
                let project = ownership::owner(self.gateway.project);
                if tunnel.cache { rules.respect_origin(host.as_ref(), project).await } else { rules.withdraw(host.as_ref(), project).await }?;
            }
            return Ok(self.publish_records((declared, zone), dns::tunnel(host, &hostname)?, step, state).await?.outputs()?);
        }
        let hosts = BTreeSet::from([host.to_string()]);
        if self.is_certified && self.former.contains_key(host) {
            let early = Box::pin(self.proxy.certify(RESOLVER, &hosts, step.remaining()? / 8)).await;
            early.map_or_else(|error| tracing::warn!(%host, %error, "no certificate came through the tunnel, so another is ordered once the records lead here"), drop);
        }
        let published = self.publish_records((declared, zone), dns::addresses(self.environment, host, &self.exposure.public)?, step, state).await?;
        if self.is_certified
            && let Err(error) = Box::pin(self.proxy.certify(RESOLVER, &hosts, step.remaining()? / 2)).await
        {
            let returned = match dns::standing(state, &step.change.address)? {
                none if none.is_empty() => Ok(()),
                earlier => self.publish_records((declared, zone), earlier, step, state).await.map(drop),
            };
            return DeploymentError::cleaned(Err(error), returned);
        }
        Ok(published.outputs()?)
    }
}

async fn handed_over(proxy: &Proxy<ProxyContainer<'_>>, change: &Switch, routes: &Routes, drain_for: Duration) -> Result<(), DeploymentError> {
    let drained = |drain| drained(&change.file, drain, drain_for);
    match proxy.hand_over(change, routes, LOADS_WITHIN, drain_for).await {
        Ok(drain) => drained(drain),
        Err(HandOverError::Unobserved(failure)) => Err(failure.during("see which connections the previous backends still hold, while the new routes serve")),
        Err(HandOverError::Returned { failure, drain }) => DeploymentError::cleaned(Err(failure), drain.and_then(drained)),
        Err(HandOverError::Unrestored { failure, restoring }) => DeploymentError::cleaned(Err(failure), Err(restoring)),
    }
}

fn drained(subject: &str, Drain { routed, connected }: Drain, within: Duration) -> Result<(), DeploymentError> {
    routed.is_empty().ok_or_else(|| DeploymentError::Reported(format!("backends of {subject} still routed by the proxy: {routed:?}")))?;
    if !connected.is_empty() {
        tracing::warn!(%subject, ?connected, ?within, "backends still hold connections after their drain interval");
    }
    Ok(())
}

pub(crate) async fn detach(project: &Project, docker: &Docker, machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> Result<(), DeploymentError> {
    let Some(proxy) = running_proxy(docker, project).await? else { return Ok(()) };
    let (loaded, emptied) = (proxy.answering(LOADS_WITHIN).await?, Routes::default());
    let prefix = project.name.split_once(".preview.").map(|(_, preview)| format!("{preview}-"));
    let active = loaded.files().filter(|file| prefix.as_ref().is_some_and(|prefix| file.starts_with(prefix))).map(|file| (file.to_owned(), None));
    let recorded = publications(state)?
        .into_iter()
        .map(|(_, held)| held)
        .filter(|held| held.gateway == *machine && !held.is_empty())
        .filter(|held| prefix.as_ref().is_none_or(|prefix| held.change.file.starts_with(prefix)))
        .map(|held| (held.change.file.clone(), Some(Switch { previous: held.routes, ..held.change })));
    let files = active.chain(recorded).collect::<BTreeMap<_, _>>();
    let preparing = stream::iter(files).map(async |(file, held)| proxy.prepare(&file, &emptied, &loaded, held.as_ref()).await);
    let changes = preparing.buffer_unordered(processors().get()).try_collect::<Vec<_>>().await?;
    if changes.is_empty() {
        return Ok(());
    }
    let emptying = stream::iter(&changes).map(async |change| match proxy.install(&change.file, &emptied, LOADS_WITHIN).await {
        Ok(_) => Ok(()),
        Err(error) => DeploymentError::cleaned(Err(error), proxy.restore(change, LOADS_WITHIN).await.map(drop)),
    });
    DeploymentError::all(emptying.buffer_unordered(processors().get()).filter_map(async |result| result.err()).collect::<Vec<_>>().await)?;
    let retired = changes.into_iter().flat_map(|change| change.retired).collect();
    let within = <Stop>::GRACE;
    drained(&project.name, proxy.drain(&retired, &proxy.loaded().await?, within).await?, within)
}

// --- [RECORDS]

pub(crate) fn publications(state: &Snapshot) -> Result<Vec<(Address, Publication)>, DeploymentError> {
    let held = state.records.iter().flat_map(|(address, record)| record.live().map(move |request| (address, request)));
    published(held)
}

pub(crate) fn recorded_publications(state: &Snapshot) -> Result<Vec<(Address, Publication)>, DeploymentError> {
    let held = state.records.iter().filter_map(|(address, record)| Some((address, record.standing.as_ref()?)));
    published(held)
}

fn published<'state>(held: impl Iterator<Item = (&'state Address, &'state zirbana_provisioning::record::Request<Address>)>) -> Result<Vec<(Address, Publication)>, DeploymentError> {
    let publications = held.map(|(address, request)| {
        let publication = match address.segments() {
            [Segment::App(_), Segment::Release] => Running::read(request)?.and_then(|running| running.routes),
            [Segment::Container(_), Segment::Ingress] => evidence(request, ROUTES)?,
            _ => None,
        };
        Ok(address.parent().zip(publication))
    });
    publications.filter_map(Result::transpose).collect()
}

pub(crate) fn file(environment: &Environment, owner: &Address, published: &[(Address, Publication)]) -> String {
    published.iter().find(|(held, _)| held == owner).map_or_else(
        || {
            let stem = environment.preview.then_some(environment.id.name()).map_or_else(|| owner.to_string(), |preview| format!("{preview}-{owner}")).replace([':', '/'], "-");
            match published.iter().find(|(_, held)| held.change.file == stem) {
                Some(_) => format!("{stem}-{}", Uuid::new_v4().simple()),
                None => stem,
            }
        },
        |(_, held)| held.change.file.clone(),
    )
}

pub(crate) fn retained_backends(state: &Snapshot) -> Result<BTreeMap<Name, BTreeSet<String>>, DeploymentError> { Ok(grouped(publications(state)?.into_iter().flat_map(|(_, held)| held.backends))) }

pub(crate) async fn recover_host_routes(docker: &Docker, project: &Project, machine: &zirbana::machine::Machine, state: &Snapshot, within: Duration) -> Result<(), DeploymentError> {
    let recorded = recorded_publications(state)?.into_iter().map(|(_, held)| held).filter(|held| held.gateway == machine.id && !held.is_empty()).collect::<Vec<_>>();
    if !recorded.is_empty() {
        let proxy = running_proxy(docker, project).await?.ok_or_else(|| refused(machine.id.name(), "the recorded ingress proxy is absent"))?;
        let loaded = proxy.answering(within).await?;
        stream::iter(&recorded).map(Ok).try_fold(loaded, async |live, held| held.reinstate(&proxy, live, within).await).await?;
        let mut targets = recorded.iter().flat_map(|held| held.routes.health_targets()).peekable();
        targets.peek().is_some().ok_or_else(|| refused(machine.id.name(), "the recorded routes have no backend health probes"))?;
        let network = format!("container:{}", proxy.host.container);
        let helper = temporary::Container::in_network(docker, &project.namespace, network).await?;
        let probing = stream::iter(targets).map(async |(backend, health)| {
            let (host, path) = (&health.hostname, &health.path);
            let status = gateway::status(&helper, &backend, host, path).await?;
            let healthy = health.status.map_or_else(|| liveness::accepts(status, false), |expected| status.as_u16() == expected);
            healthy.ok_or_else(|| refused(machine.id.name(), format!("backend {backend} is not ready: {host}{path} answered HTTP {status}")))
        });
        let restored = probing.buffer_unordered(processors().get()).try_collect::<()>().await;
        DeploymentError::cleaned(restored, helper.close().await.map_err(DeploymentError::from))?;
        let serving = |live: &LoadedConfiguration| recorded.iter().all(|held| live.serves(&held.change.file, &held.routes) && live.healthy(&held.routes));
        while !serving(&proxy.loaded().await?) {
            tokio::time::sleep(liveness::INTERVAL).await;
        }
    }
    Ok(())
}

pub(crate) fn occupied(state: &Snapshot, machine: &Id<{ Kind::Machine }>) -> Result<bool, DeploymentError> {
    Ok(publications(state)?.into_iter().any(|(_, held)| held.gateway == *machine && !held.backends.is_empty() || held.backends.contains_key(machine.name())))
}

pub(crate) async fn live_backends(docker: &Docker, project: &Project) -> Result<BTreeSet<SocketAddr>, DeploymentError> {
    let Some(proxy) = running_proxy(docker, project).await? else { return Ok(BTreeSet::new()) };
    let (loaded, connected) = tokio::join!(proxy.loaded(), docker.tcp_peers(&proxy.host.container));
    let (loaded, connected) = both(loaded, connected.map_err(DeploymentError::from))?;
    Ok(proxy.addresses(loaded.endpoints()).await?.into_iter().chain(connected).collect())
}

fn refused(target: &Name, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: target.clone(), reason: reason.into() } }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use gateway::Exposure;
pub(crate) use gateway::{Entry, Gateway, ProxyContainer, account, close, retained_proxy, running_proxy};
