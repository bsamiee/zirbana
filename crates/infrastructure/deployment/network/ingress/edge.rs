use core::net::SocketAddr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerCreateBody, EndpointSettings, NetworkingConfig};
use futures::future::join_all;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use reqwest::Url;
use secrecy::ExposeSecret;
use serde_json::json;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::Subject;
use zirbana::names::Hostname;
use zirbana::provider::{DnsZone, cloudflare};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::{Addressed, Edge};
use zirbana_accounts::{ObjectReference, Observation, Supplier};
use zirbana_dns::zones::Zone;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::containers::temporary;
use zirbana_docker::{ContainerSpec, Docker, Project};
use zirbana_edge::{Connector, RunParameters, Tunnel, Tunnels, check_certificate};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_terminal::process::ExitStatus;

use super::gateway::{Gateway, edge_network, finish, members, proxy_name};
use super::{Entrances, Entry, LOADS_WITHIN, PROBE_TIMEOUT, dns};
use crate::accounts::Accounts;
use crate::changes::comparison::{Field, Reading};
use crate::changes::observation::{ObservedState, ResourceObservation};
use crate::errors::refused;
use crate::host::ownership::{Component, ingress_project};
use crate::state::Snapshot;
use crate::state::work::routes::{self, ConnectorStage};
use crate::state::work::{Infrastructure, Resource, Settled, Supplied};
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const EVERY_HOSTNAME: &str = "*";

const LONGEST_GRACE_PERIOD: Duration = Duration::from_mins(3);

const RUNNING_REQUESTS: &str = "cloudflared_tunnel_concurrent_requests_per_tunnel ";

// --- [TYPES] ---------------------------------------------------------------------------

struct Connecting<'run> {
    tunnels: &'run Tunnels,
    object: &'run ObjectReference,
    routes: zirbana_edge::Routes,
    metrics: SocketAddr,
    spec: ContainerSpec,
}

impl Connecting<'_> {
    async fn at(&self, docker: &Docker, within: Duration) -> Result<Uuid, DeploymentError> {
        let id = docker.converge(&self.spec).await?;
        let helper = temporary::Container::in_network(docker, &self.spec.project.namespace, format!("container:{id}")).await?;
        let confirmed = self.tunnels.confirm(self.object, &self.routes, async |path| ask(&helper, format!("http://{}{path}", self.metrics)).await, within).await;
        DeploymentError::cleaned(confirmed, helper.close().await.map_err(DeploymentError::from))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECLARATIONS]

pub(crate) fn tunnel_of(zone: &DnsZone) -> Address { Address::from(zone.id()).child(Segment::Tunnel) }

pub(crate) fn tunnels(named: &Environment) -> BTreeMap<Address, (&DnsZone, &cloudflare::Tunnel)> {
    let tunnelled = named.routes.iter().filter_map(|route| route.edge.as_ref().zip(named.route_zone(route)));
    tunnelled.map(|(Edge::Tunnel(tunnel), zone)| (tunnel_of(zone), (zone, tunnel))).collect()
}

pub(crate) async fn client(named: &Environment, accounts: &Accounts, address: &Address) -> Result<Tunnels, DeploymentError> {
    let (zone, tunnel) = tunnels(named).remove(address).ok_or_else(|| refused(address, "has no recorded declaration"))?;
    accounts.edge(zone, tunnel).await
}

pub(crate) async fn uncertified<'route>(accounts: &Accounts, zones: &[Observation<Zone>], routes: impl Iterator<Item = &'route Addressed>) -> Vec<(Subject, DeploymentError)> {
    let tunnelled = routes.filter(|routed| matches!(routed.route.edge, Some(Edge::Tunnel(_)))).unique_by(|routed| &routed.hostname);
    let checking = tunnelled.filter_map(|Addressed { hostname, zone, .. }| {
        let domain = zone.id().domain().as_ref();
        let serving = zones.iter().find(|found| found.observed.serves(domain))?;
        Some(async move {
            let checked = async {
                let client = accounts.scope(zone.credential_scope()).cloudflare(zone.id()).await?;
                Ok::<_, DeploymentError>(check_certificate(&client, (&serving.identity.id, domain), hostname.as_ref()).await?)
            };
            Some((Segment::Route(hostname.clone()).into(), checked.await.err()?))
        })
    });
    join_all(checking).await.into_iter().flatten().collect()
}

// --- [ROUTES]

fn leads_through(Addressed { zone, route, .. }: &Addressed, tunnel: &Address) -> bool { route.edge.is_some() && tunnel_of(zone) == *tunnel }

fn origin(project: &Project) -> String { format!("http://{}:{}", proxy_name(&ingress_project(project)), Entry::Edge.port()) }

fn every_hostname(origin: Option<&str>) -> Result<zirbana_edge::Routes, DeploymentError> {
    let origin = origin.map(Url::parse).transpose().map_err(|source| DeploymentError::foreign(FailureClass::Defect, source))?;
    Ok(zirbana_edge::Routes::new([(EVERY_HOSTNAME, origin)])?)
}

fn foreign<'tunnel>(tunnel: &'tunnel Tunnel, origin: &str) -> impl Iterator<Item = (&'tunnel String, String, &'tunnel String)> {
    let whole = tunnel.routes.iter().flatten().map(|(hostname, origin)| (hostname, hostname.clone(), origin));
    let paths = tunnel.path_routes.iter().map(|route| (&route.hostname, route.to_string(), &route.origin));
    whole.chain(paths).filter(move |(.., other)| other.as_str() != origin)
}

fn diverted<'tunnel>(tunnel: &'tunnel Tunnel, origin: &str, host: &Hostname) -> Option<(String, &'tunnel String)> {
    let covers = |wide: &str, host: &str| wide == host || wide.strip_prefix(EVERY_HOSTNAME).is_some_and(|suffix| host.ends_with(suffix));
    let overlapping = foreign(tunnel, origin).find(|(hostname, ..)| covers(hostname, host.as_ref()) || covers(host.as_ref(), hostname));
    overlapping.map(|(_, rule, other)| (rule, other))
}

// --- [OBSERVATION]

pub(crate) async fn observe(named: &Environment, accounts: &Accounts, address: &Address, state: &Snapshot) -> Result<Option<Observation<Tunnel>>, DeploymentError> {
    let Some(object) = state.object(address) else { return Ok(None) };
    let tunnels: &dyn Supplier<Tunnel> = &client(named, accounts, address).await?;
    Ok(tunnels.recorded(object).await?)
}

pub(crate) async fn others((named, project): (&Environment, &Project), accounts: &Accounts, state: &Snapshot, address: &Address) -> Result<BTreeSet<String>, DeploymentError> {
    let (found, origin) = (observe(named, accounts, address, state).await?, origin(project));
    Ok(found.iter().flat_map(|found| foreign(&found.observed, &origin)).map(|(_, rule, other)| format!("the route of {rule} to {other}")).collect())
}

pub(crate) fn observation<'route>(
    (state, project): (&Snapshot, &Project),
    address: &Address,
    routes: impl Iterator<Item = &'route Addressed>,
    Observation { identity, ready, observed, .. }: &Observation<Tunnel>,
) -> ResourceObservation {
    let (origin, recorded) = (origin(project), state.object(address));
    let led = routes.filter(|routed| leads_through(routed, address)).filter_map(|routed| diverted(observed, &origin, &routed.hostname));
    let led = led.filter(|(rule, _)| rule != EVERY_HOSTNAME).unique();
    let led = led.filter_map(|(rule, other)| Field::compared(format!("routes.{rule}"), [Reading::Absent, Reading::Unknown, json!(other).into()]));
    let every = observed.routes.as_ref().map_or(Reading::Unknown, |routes| routes.get(EVERY_HOSTNAME).map(|origin| json!(origin)).into());
    let fields = [
        Field::compared("identity", [Reading::Unknown, Reading::known(recorded.map(|object| &object.identity)), json!(identity).into()]),
        Field::compared("ready", [json!(true).into(), Reading::known(recorded.map(|_| true)), json!(ready).into()]),
        Field::compared(format!("routes.{EVERY_HOSTNAME}"), [json!(origin).into(), Reading::known(recorded.map(|_| &origin)), every]),
    ];
    ResourceObservation { fields: BTreeMap::from([(None, fields.into_iter().flatten().chain(led).collect())]), ..ObservedState::Current.into() }
}

// --- [CREATION]

pub(crate) async fn create(named: &Environment, accounts: &Accounts, step: &mut Step<'_, Infrastructure, DeploymentError>, state: &Snapshot) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let change = step.change;
    let routes::Tunnel { origin } = routes::Tunnel::work(&change.work).ok_or_else(|| refused(&change.address, "asks for no tunnel"))?;
    let tunnels: &dyn Supplier<Tunnel> = &client(named, accounts, &change.address).await?;
    let (object, _) = state.obtain(tunnels, origin, step, async |step| Ok(step.create(tunnels, ()).await?)).await?;
    Ok(routes::Tunnel::complete(Supplied::new(step.outputs_of::<routes::Tunnel>(), object, origin, ()), ()))
}

// --- [CONNECTORS]

pub(crate) fn connector_name(project: &Project, tunnel: &str) -> String { format!("{}-{tunnel}", proxy_name(project)) }

impl Entrances<'_> {
    pub(crate) async fn connect(&self, tunnel: &Address, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let (connections, state) = (self.connections, self.claim.current().await?);
        let object = state.object(tunnel).ok_or_else(|| refused(tunnel, "does not exist yet"))?;
        let accounts = connections.operator.supplier_accounts().await?;
        let tunnels = &step.unless_drained(client(connections.environment, accounts, tunnel)).await??;
        let (supplier, origin): (&dyn Supplier<Tunnel>, _) = (tunnels, origin(connections.project));
        if state.is_adopted(tunnel) {
            let found = step.unless_drained(supplier.require(object)).await??;
            let mut led = self.routed().filter(|routed| leads_through(routed, tunnel)).map(|routed| &routed.hostname);
            if let Some((host, (rule, other))) = led.find_map(|host| Some((host, diverted(&found.observed, &origin, host)?))) {
                let reason = format!("leads `{rule}` to {other} by a rule of somebody else, and {host} has to reach the entrances. Take that rule out of the tunnel first");
                return Err(refused(tunnel, reason));
            }
        }
        step.admit().await?;
        step.bounded(supplier.settle(object, &every_hostname(Some(&origin))?, Uuid::nil(), step.remaining()?)).await??;
        let (connecting, within) = (step.unless_drained(self.connecting(tunnel, object, tunnels)).await??, step.remaining()?);
        let (carrying, waiting) = self.carrying(&state, tunnel);
        let (engines, unreached) = self.engines(&carrying, &state).await;
        (!engines.is_empty() || !unreached.is_empty()).ok_or_else(|| refused(tunnel, "has no entrance yet that carries every route behind it"))?;
        let joining = engines.iter().map(async |(machine, docker)| connecting.at(docker, within).await.err().map(|error| error.at(Address::from(machine).child(Segment::Ingress))));
        let unjoined = step.unless_drained(join_all(joining)).await?;
        waiting.iter().for_each(|machine| tracing::warn!(%machine, %tunnel, "its entrance does not carry every route behind the tunnel yet, so the tunnel leads past it"));
        let (idle, unseen) = self.engines(&waiting, &state).await;
        let leaving = idle.iter().map(async |(machine, docker)| stop(docker, connections.project, object, LONGEST_GRACE_PERIOD).await.err().map(|error| error.at(machine)));
        let staying = step.unless_drained(join_all(leaving)).await?;
        DeploymentError::all(unjoined.into_iter().chain(staying).flatten().chain(unreached.into_iter().chain(unseen).map(|(machine, error)| error.at(&machine))))
    }

    pub(super) fn carrying(&self, state: &Snapshot, tunnel: &Address) -> (BTreeSet<Id<{ Kind::Machine }>>, BTreeSet<Id<{ Kind::Machine }>>) {
        let declared = self.routes.iter().filter(|(_, routed)| routed.iter().any(|routed| leads_through(routed, tunnel))).map(|(workload, _)| workload.clone());
        let behind = declared.chain(dns::led_through(state, tunnel)).collect::<BTreeSet<_>>();
        state.serving_machines().partition(|machine| !state.lacking(machine).iter().any(|workload| behind.contains(workload)))
    }

    async fn connecting<'run>(&self, tunnel: &Address, object: &'run ObjectReference, tunnels: &'run Tunnels) -> Result<Connecting<'run>, DeploymentError> {
        let connector = tunnels.connector(object, RunParameters { grace_period: LONGEST_GRACE_PERIOD, .. }).await?;
        Ok(Connecting { tunnels, object, routes: every_hostname(Some(&origin(self.connections.project)))?, metrics: connector.metrics, spec: self.connector(tunnel, object, &connector)? })
    }

    fn connector(&self, tunnel: &Address, object: &ObjectReference, connector: &Connector) -> Result<ContainerSpec, DeploymentError> {
        let project = self.connections.project;
        let [program, arguments @ ..] = connector.healthcheck();
        let probe = Probe { check: Some(Check::Command(NEVec::from((program, arguments.into())))), within: LOADS_WITHIN, .. };
        let edge = Project { external_network: Some(edge_network(&ingress_project(project))), ..project.clone() };
        let unnamed = HashMap::from([(edge.network().name, EndpointSettings::default())]);
        let body = ContainerCreateBody {
            cmd: Some(connector.arguments.clone()),
            env: Some(connector.environment.iter().map(|(name, value)| format!("{name}={}", value.expose_secret())).collect()),
            stop_timeout: i64::try_from((RunParameters { .. }).grace_period.as_secs()).ok(),
            networking_config: Some(NetworkingConfig { endpoints_config: Some(unnamed) }),
            ..ContainerCreateBody::default()
        };
        Ok(Gateway::service(&edge, &Component::try_from(tunnel)?, &connector_name(project, &object.identity.id), ServiceEngine::Cloudflared, probe, body))
    }

    fn applied<'state>(&'state self, state: &'state Snapshot) -> &'state Environment { state.declared.as_deref().unwrap_or(self.connections.environment) }

    pub(super) fn recorded_tunnels(&self, state: &Snapshot) -> Vec<Address> { tunnels(self.applied(state)).into_keys().filter(|tunnel| state.object(tunnel).is_some()).collect() }

    pub(super) async fn connect_at(&self, tunnel: &Address, machine: &Id<{ Kind::Machine }>) -> Result<bool, DeploymentError> {
        let state = self.claim.state();
        let Some(object) = state.object(tunnel) else { return Ok(false) };
        let (docker, (carrying, _)) = (self.engine(machine, &state).await?, self.carrying(&state, tunnel));
        if !carrying.contains(machine) {
            return stop(&docker, self.connections.project, object, LONGEST_GRACE_PERIOD).await.map(|()| false);
        }
        let tunnels = client(self.applied(&state), self.connections.operator.supplier_accounts().await?, tunnel).await?;
        self.connecting(tunnel, object, &tunnels).await?.at(&docker, LOADS_WITHIN).await.map(|_| true)
    }

    pub(super) async fn end_undeclared(&self, machine: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let state = self.claim.state();
        let (docker, known) = (self.engine(machine, &state).await?, self.recorded_tunnels(&state));
        let is_undeclared = |component: &Component| matches!(component, Component::Tunnel(_)) && !known.contains(&Address::from(component));
        let left = members(&docker, self.connections.project, is_undeclared).await?;
        DeploymentError::collected(join_all(left.iter().map(|connector| end(&docker, self.connections.project, connector, LONGEST_GRACE_PERIOD))).await).map(drop)
    }

    pub(super) async fn stop_connector(&self, tunnel: &Address, docker: &Docker, within: Duration) -> Result<(), DeploymentError> {
        match self.claim.state().object(tunnel) {
            Some(object) => stop(docker, self.connections.project, object, within).await,
            None => Ok(()),
        }
    }

    pub(super) async fn renew_connectors(
        &self,
        tunnel: &Address,
        stage: Option<ConnectorStage>,
        record: impl AsyncFnOnce(ConnectorStage) -> Result<(), DeploymentError>,
    ) -> Result<(), DeploymentError> {
        let state = self.claim.state();
        let Some(object) = state.object(tunnel) else { return Ok(()) };
        if state.is_adopted(tunnel) {
            tracing::warn!(%tunnel, "others can hold the token of this tunnel, so it stays, and a connector on the lost machine can come back by itself");
            return Ok(());
        }
        let tunnels = client(self.applied(&state), self.connections.operator.supplier_accounts().await?, tunnel).await?;
        if stage.is_none() {
            self.claim.admit().await?;
            tunnels.rotate_token(object).await?;
            record(ConnectorStage::Renewing).await?;
        }
        let connecting = self.connecting(tunnel, object, &tunnels).await?;
        let (engines, unreached) = self.engines(&self.carrying(&state, tunnel).0, &state).await;
        let renewing = stream::iter(&engines).then(async |(machine, docker)| connecting.at(docker, LOADS_WITHIN).await.map_err(|error| error.at(Address::from(machine).child(Segment::Ingress))));
        let connected = renewing.try_collect::<BTreeSet<_>>().await?;
        DeploymentError::all(unreached.into_iter().map(|(machine, error)| error.at(&machine)))?;
        let left = tunnels.replicas(object).await?.into_iter().map(|replica| replica.id).filter(|replica| !connected.contains(replica));
        let disconnecting = left.map(async |replica| tunnels.disconnect(object, replica).await.map_err(DeploymentError::from));
        DeploymentError::collected(join_all(disconnecting).await).map(drop)
    }

    pub(super) async fn leave_tunnel(&self, zone: &DnsZone) -> Result<(), DeploymentError> {
        let (address, state) = (tunnel_of(zone), self.claim.current().await?);
        let is_used = self.routed().any(|routed| leads_through(routed, &address)) || dns::is_tunnelled(&state, &address);
        let Some(object) = state.object(&address).filter(|_| !is_used) else { return Ok(()) };
        let entered = state.entered().map(|(machine, _)| machine).filter(|machine| state.retains_work(machine.name())).collect();
        let (engines, unreached) = self.engines(&entered, &state).await;
        let ending = engines.iter().map(async |(machine, docker)| stop(docker, self.connections.project, object, LONGEST_GRACE_PERIOD).await.err().map(|error| error.at(machine)));
        DeploymentError::all(join_all(ending).await.into_iter().flatten().chain(unreached.into_iter().map(|(machine, error)| error.at(&machine))))?;
        let Some(recorded) = state.declared.as_deref().filter(|_| state.is_adopted(&address)) else { return Ok(()) };
        self.claim.admit().await?;
        let tunnels: &dyn Supplier<Tunnel> = &client(recorded, self.connections.operator.supplier_accounts().await?, &address).await?;
        let origin = origin(self.connections.project);
        let leads_here = |found: &Observation<Tunnel>| found.observed.routes.as_ref().and_then(|routes| routes.get(EVERY_HOSTNAME)) == Some(&origin);
        if tunnels.recorded(object).await?.as_ref().is_some_and(leads_here) {
            tunnels.change(object, &every_hostname(None)?, Uuid::nil()).await?;
        }
        Ok(())
    }
}

async fn ask(helper: &temporary::Container, url: String) -> Result<Option<Vec<u8>>, DeploymentError> {
    const REFUSED: ExitStatus = ExitStatus::Exited(7);
    let limit = PROBE_TIMEOUT.as_secs().to_string();
    let command = ["curl", "--noproxy", "*", "--silent", "--show-error", "--max-time", &limit, &url].map(str::to_owned).into();
    let output = helper.run(command, Limits { within: LOADS_WITHIN, .. }).await?;
    match output.status {
        REFUSED => Ok(None),
        _ => output.success(|| format!("curl {url}")).map(Some).map_err(|failure| DeploymentError::foreign(FailureClass::Unavailable, failure)),
    }
}

// --- [REMOVAL]

async fn stop(docker: &Docker, project: &Project, object: &ObjectReference, within: Duration) -> Result<(), DeploymentError> {
    match docker.container(&connector_name(project, &object.identity.id)).await? {
        Some(connector) => end(docker, project, &connector.id, within).await,
        None => Ok(()),
    }
}

pub(crate) async fn end(docker: &Docker, project: &Project, connector: &str, within: Duration) -> Result<(), DeploymentError> {
    if docker.container(connector).await?.is_some_and(|connector| connector.is_running()) {
        let helper = temporary::Container::in_network(docker, &project.namespace, format!("container:{connector}")).await?;
        let metrics = format!("http://{}/metrics", (RunParameters { .. }).metrics);
        let is_idle = async || ask(&helper, metrics.clone()).await.is_ok_and(|metrics| metrics.is_some_and(|metrics| running_requests(&metrics) == Some(0)));
        let finished = finish(docker, connector, within, is_idle).await;
        DeploymentError::cleaned(finished, helper.close().await.map_err(DeploymentError::from))?;
    }
    Ok(docker.remove_owned(project, connector).await?)
}

fn running_requests(metrics: &[u8]) -> Option<u64> { str::from_utf8(metrics).ok()?.lines().find_map(|line| line.strip_prefix(RUNNING_REQUESTS)?.trim().parse().ok()) }

pub(crate) async fn remove<'docker>(
    (named, project): (&Environment, &Project),
    accounts: &Accounts,
    dockers: impl IntoIterator<Item = &'docker Docker>,
    object: &ObjectReference,
    step: &mut Step<'_, Infrastructure, DeploymentError>,
) -> Result<Outputs<Infrastructure>, DeploymentError> {
    step.admit().await?;
    DeploymentError::collected(join_all(dockers.into_iter().map(|docker| stop(docker, project, object, LONGEST_GRACE_PERIOD))).await)?;
    let tunnels = client(named, accounts, &step.change.address).await?;
    step.remove::<Tunnel>(&tunnels, object).await?;
    Ok(Outputs::default())
}
