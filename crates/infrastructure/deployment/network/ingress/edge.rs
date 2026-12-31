use core::net::SocketAddr;
use core::{iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerCreateBody, EndpointSettings, NetworkingConfig};
use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use reqwest::Url;
use secrecy::ExposeSecret;
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::Subject;
use zirbana::names::Hostname;
use zirbana::provider::{DnsZone, cloudflare};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::{Addressed, Edge, Visibility};
use zirbana_accounts::{ObjectReference, Observation, Supplier};
use zirbana_dns::zones::Zone;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::containers::temporary;
use zirbana_docker::{ContainerSpec, Project, ProjectClient};
use zirbana_edge::{Route, RunParameters, Tunnel, Tunnels};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_provisioning::desired::ObservedState;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_terminal::process::ExitStatus;

use super::gateway::{Gateway, edge_network, finish, members, proxy_name};
use super::{Entrances, Entry, LOADS_WITHIN, PROBE_TIMEOUT};
use crate::changes::comparison::{Field, Reading};
use crate::changes::objects::acquired;
use crate::changes::observation::ResourceObservation;
use crate::errors::refused;
use crate::host::ownership::{Component, ingress_project};
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::work::Infrastructure;
use crate::state::work::routes::{self, ConnectorStage};
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const EVERY_HOSTNAME: &str = "*";

const GRACE_PERIOD: Duration = Duration::from_mins(3);

const GRACE_PERIOD_AT_SHUTDOWN: Duration = Duration::from_secs(30);

// --- [TYPES] ---------------------------------------------------------------------------

struct Connecting<'run> {
    tunnel: &'run Address,
    tunnels: &'run Tunnels,
    object: &'run ObjectReference,
    routes: zirbana_edge::Routes,
    metrics: SocketAddr,
    spec: ContainerSpec,
}

impl Connecting<'_> {
    async fn at(&self, docker: &ProjectClient, within: Duration) -> Result<Uuid, DeploymentError> {
        let id = Box::pin(docker.project(&on_edge(&docker.project), docker.concurrency).install(&self.spec)).await?;
        let helper = temporary::Container::in_network(docker, format!("container:{id}")).await?;
        let confirmed = self.tunnels.confirm(self.object, &self.routes, async |path| ask(&helper, format!("http://{}{path}", self.metrics)).await, within).await;
        let connected = DeploymentError::cleaned(confirmed, helper.close().await.map_err(DeploymentError::from))?;
        end_connectors(docker, |tunnel, connector| tunnel == self.tunnel && connector != id, GRACE_PERIOD).await.map(|()| connected)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECLARATIONS]

pub(crate) fn tunnel_of(zone: &DnsZone) -> Address { Address::from(zone.id()).child(Segment::Tunnel) }

pub(crate) fn tunnels(named: &Environment) -> BTreeMap<Address, (&DnsZone, &cloudflare::Tunnel)> {
    let tunnelled = named.routes.iter().filter_map(|route| route.edge.as_ref().zip(named.route_zone(route)));
    tunnelled.map(|(Edge::Tunnel(tunnel), zone)| (tunnel_of(zone), (zone, tunnel))).collect()
}

impl Operator<'_> {
    pub(crate) async fn tunnel_client(&self, address: &Address) -> Result<Tunnels, DeploymentError> {
        let (zone, tunnel) = tunnels(self.environment).remove(address).ok_or_else(|| refused(address, "has no recorded declaration"))?;
        self.accounts.edge(zone, tunnel).await
    }

    pub(crate) async fn uncertified_tunnels<'route>(&self, zones: &[Observation<Zone>], routes: impl Iterator<Item = &'route Addressed>) -> Vec<(Subject, DeploymentError)> {
        let tunnelled = routes.filter(|routed| matches!(routed.route.edge, Some(Edge::Tunnel(_)))).unique_by(|routed| &routed.hostname);
        let checking = tunnelled.filter_map(|Addressed { hostname, zone, .. }| {
            let serving = zones.iter().find(|found| found.observed.serves(zone.id().domain().as_ref()))?;
            Some(async move {
                let checked = async {
                    let edge = self.accounts.edge_zone(zone, serving).await?;
                    Ok::<_, DeploymentError>(OptionFuture::from(edge.as_ref().map(|edge| edge.check_certificate(hostname.as_ref()))).await.transpose()?)
                };
                Some((Segment::Route(hostname.clone()).into(), checked.await.err()?))
            })
        });
        join_all(checking).await.into_iter().flatten().collect()
    }
}

// --- [ROUTES]

fn leads_through(Addressed { zone, route, .. }: &Addressed, tunnel: &Address) -> bool { route.edge.is_some() && tunnel_of(zone) == *tunnel }

fn on_edge(project: &Project) -> Project { Project { external_network: Some(edge_network(&ingress_project(project))), ..project.clone() } }

fn origin(project: &Project) -> String { format!("http://{}:{}", proxy_name(&ingress_project(project)), Entry::Edge.port()) }

fn every_hostname(origin: Option<&str>) -> Result<zirbana_edge::Routes, DeploymentError> {
    let origin = origin.map(Url::parse).transpose().map_err(|source| DeploymentError::foreign(FailureClass::Defect, source))?;
    Ok(zirbana_edge::Routes::new([(EVERY_HOSTNAME, origin)])?)
}

fn foreign<'tunnel>(tunnel: &'tunnel Tunnel, origin: &str) -> impl Iterator<Item = &'tunnel Route> { tunnel.routes.iter().flatten().filter(move |route| route.origin != origin) }

fn diverted<'tunnel>(tunnel: &'tunnel Tunnel, origin: &str, host: &Hostname) -> Option<&'tunnel Route> { foreign(tunnel, origin).find(|route| route.overlaps(host.as_ref())) }

// --- [OBSERVATION]

impl Operator<'_> {
    pub(crate) async fn observe_tunnel(&self, address: &Address, state: &Snapshot) -> Result<Option<Observation<Tunnel>>, DeploymentError> {
        let Some(object) = state.object(address) else { return Ok(None) };
        let tunnels: &dyn Supplier<Tunnel> = &self.tunnel_client(address).await?;
        Ok(tunnels.recorded(object).await?)
    }

    pub(crate) async fn foreign_rules(&self, state: &Snapshot, address: &Address) -> Result<BTreeSet<String>, DeploymentError> {
        let (found, origin) = (self.observe_tunnel(address, state).await?, origin(&self.project));
        Ok(found.iter().flat_map(|found| foreign(&found.observed, &origin)).map(|route| format!("the route of {route} to {}", route.origin)).collect())
    }

    pub(crate) fn compare_tunnel<'route>(
        &self,
        state: &Snapshot,
        address: &Address,
        routes: impl Iterator<Item = &'route Addressed>,
        tunnel @ Observation { identity, observed, .. }: &Observation<Tunnel>,
    ) -> ResourceObservation {
        let (origin, recorded) = (origin(&self.project), state.object(address));
        let led = routes.filter(|routed| leads_through(routed, address)).filter_map(|routed| diverted(observed, &origin, &routed.hostname));
        let led = led.filter(|route| route.path.is_some() || route.hostname != EVERY_HOSTNAME).unique();
        let led = led.filter_map(|route| Field::compared(format!("routes.{route}"), [Reading::Absent, Reading::Unknown, json!(route.origin).into()]));
        let every = observed.routes.as_ref().map_or(Reading::Unknown, |_| observed.origin(EVERY_HOSTNAME).map(|origin| json!(origin)).into());
        let fields = [
            Field::compared("identity", [Reading::Unknown, Reading::known(recorded.map(|object| &object.identity)), json!(identity).into()]),
            Field::compared("ready", [json!(true).into(), Reading::known(recorded.map(|_| true)), json!(tunnel.is_ready()).into()]),
            Field::compared(format!("routes.{EVERY_HOSTNAME}"), [json!(origin).into(), Reading::known(recorded.map(|_| &origin)), every]),
        ];
        ResourceObservation { fields: BTreeMap::from([(None, fields.into_iter().flatten().chain(led).collect())]), ..ObservedState::Current.into() }
    }

    // --- [OBJECTS]

    pub(crate) async fn create_tunnel(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, state: &Snapshot) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let change = step.change;
        let routes::Tunnel { origin } = change.work_of::<routes::Tunnel>().ok_or_else(|| refused(&change.address, "asks for no tunnel"))?;
        let tunnels: &dyn Supplier<Tunnel> = &self.tunnel_client(&change.address).await?;
        let (object, _) = state.obtain(tunnels, origin, step, async |step| Ok(step.create(tunnels, ()).await?)).await?;
        Ok(acquired::<routes::Tunnel, _>(step, object, origin, ()))
    }

    pub(crate) async fn remove_tunnel<'docker>(
        &self,
        dockers: impl IntoIterator<Item = &'docker ProjectClient>,
        object: &ObjectReference,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
    ) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let own = &step.change.address;
        step.admit().await?;
        DeploymentError::collected(join_all(dockers.into_iter().map(|docker| end_connectors(docker, move |tunnel, _| tunnel == own, GRACE_PERIOD))).await)?;
        step.remove::<Tunnel>(&self.tunnel_client(own).await?, object).await?;
        Ok(Outputs::default())
    }
}

// --- [CONNECTORS]

impl Entrances<'_> {
    pub(crate) async fn connect(&self, tunnel: &Address, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let state = self.claim.current().await?;
        let object = state.object(tunnel).ok_or_else(|| refused(tunnel, "does not exist yet"))?;
        let tunnels = &step.unless_drained(self.tunnel_client(tunnel)).await??;
        let (supplier, origin): (&dyn Supplier<Tunnel>, _) = (tunnels, origin(&self.project));
        if state.is_adopted(tunnel) {
            let found = step.unless_drained(supplier.require(object)).await??;
            let mut led = self.routed().filter(|routed| leads_through(routed, tunnel)).map(|routed| &routed.hostname);
            if let Some((host, route)) = led.find_map(|host| Some((host, diverted(&found.observed, &origin, host)?))) {
                let reason = format!("leads `{route}` to {} by a rule of somebody else, and {host} has to reach the entrances. Take that rule out of the tunnel first", route.origin);
                return Err(refused(tunnel, reason));
            }
        }
        step.admit().await?;
        step.bounded(supplier.settle(object, &every_hostname(Some(&origin))?, Uuid::nil(), step.remaining()?)).await??;
        let (connecting, within) = (step.unless_drained(self.connecting(tunnel, object, tunnels)).await??, step.remaining()?);
        let carrying = self.carrying(&state, tunnel);
        (!carrying.is_empty()).ok_or_else(|| refused(tunnel, "has no entrance yet that carries every route behind it"))?;
        let waiting = state.serving_machines().filter(|machine| !carrying.contains(machine)).collect_vec();
        waiting.iter().for_each(|machine| tracing::warn!(%machine, %tunnel, "its entrance does not carry every route behind the tunnel yet, so the tunnel leads past it"));
        let joined = step.unless_drained(self.on_engines(carrying, &state, async |_, docker| connecting.at(docker, within).await.map(drop))).await?;
        let left = step.unless_drained(self.on_engines(waiting, &state, async |_, docker| end_connectors(docker, |own, _| own == tunnel, GRACE_PERIOD).await)).await?;
        DeploymentError::collected(iter::chain(joined, left)).map(drop)
    }

    pub(super) fn carrying(&self, state: &Snapshot, tunnel: &Address) -> BTreeSet<Id<{ Kind::Machine }>> {
        let declared = self.routes.iter().filter(|(_, routed)| routed.iter().any(|routed| leads_through(routed, tunnel))).map(|(workload, _)| workload.clone());
        let resolved = state.tunnelled(tunnel).flat_map(|host| state.routed_to(host, Visibility::Public));
        let behind = declared.chain(resolved).collect::<BTreeSet<_>>();
        state.serving_machines().filter(|machine| state.lacking(machine).is_disjoint(&behind)).collect()
    }

    async fn connecting<'run>(&self, tunnel: &'run Address, object: &'run ObjectReference, tunnels: &'run Tunnels) -> Result<Connecting<'run>, DeploymentError> {
        let connector = tunnels.connector(object, RunParameters { grace_period: GRACE_PERIOD, .. }).await?;
        let ([program, arguments @ ..], edge) = (connector.healthcheck(), on_edge(&self.project));
        let probe = Probe { check: Some(Check::Command(NEVec::from((program, arguments.into())))), within: LOADS_WITHIN, .. };
        let body = ContainerCreateBody {
            cmd: Some(connector.arguments),
            env: Some(connector.environment.iter().map(|(name, value)| format!("{name}={}", value.expose_secret())).collect()),
            stop_timeout: i64::try_from(GRACE_PERIOD_AT_SHUTDOWN.as_secs()).ok(),
            networking_config: Some(NetworkingConfig { endpoints_config: Some(HashMap::from([(edge.network().name, EndpointSettings::default())])) }),
            ..ContainerCreateBody::default()
        };
        let spec = Gateway::service(&edge, &Component::try_from(tunnel)?, &proxy_name(&self.project), ServiceEngine::Cloudflared, probe, body);
        let labels = spec.labels(&edge)?.into_iter().sorted().map(|(label, value)| format!("{label}={value}")).join("\n");
        let name = format!("{}-{:.12}", spec.name, hex::encode(Sha256::digest(labels)));
        Ok(Connecting { tunnel, tunnels, object, routes: every_hostname(Some(&origin(&self.project)))?, metrics: connector.metrics, spec: ContainerSpec { identity: name.clone(), name, ..spec } })
    }

    fn applied<'state>(&'state self, state: &'state Snapshot) -> &'state Environment { state.declared.as_deref().unwrap_or(self.environment) }

    async fn applied_tunnels(&self, tunnel: &Address, state: &Snapshot) -> Result<Tunnels, DeploymentError> { self.with_environment(self.applied(state)).tunnel_client(tunnel).await }

    pub(super) fn recorded_tunnels(&self, state: &Snapshot) -> Vec<Address> { tunnels(self.applied(state)).into_keys().filter(|tunnel| state.object(tunnel).is_some()).collect() }

    pub(super) async fn connect_at(&self, tunnel: &Address, machine: &Id<{ Kind::Machine }>) -> Result<bool, DeploymentError> {
        let state = self.state();
        let Some(object) = state.object(tunnel) else { return Ok(false) };
        let docker = self.engine(machine, &state).await?;
        if !self.carrying(&state, tunnel).contains(machine) {
            return end_connectors(&docker, |own, _| own == tunnel, GRACE_PERIOD).await.map(|()| false);
        }
        let tunnels = self.applied_tunnels(tunnel, &state).await?;
        self.connecting(tunnel, object, &tunnels).await?.at(&docker, LOADS_WITHIN).await.map(|_| true)
    }

    pub(super) async fn end_undeclared(&self, machine: &Id<{ Kind::Machine }>) -> Result<(), DeploymentError> {
        let state = self.state();
        let (docker, known) = (self.engine(machine, &state).await?, self.recorded_tunnels(&state));
        end_connectors(&docker, |tunnel, _| !known.contains(tunnel), GRACE_PERIOD).await
    }

    pub(super) async fn renew_connectors(
        &self,
        tunnel: &Address,
        object: &ObjectReference,
        stage: Option<ConnectorStage>,
        record: impl AsyncFnOnce(ConnectorStage) -> Result<(), DeploymentError>,
    ) -> Result<(), DeploymentError> {
        let state = self.state();
        if state.is_adopted(tunnel) {
            tracing::warn!(%tunnel, "others can hold the token of this tunnel, so it stays, and a connector on the lost machine can come back by itself");
            return Ok(());
        }
        let tunnels = self.applied_tunnels(tunnel, &state).await?;
        if stage.is_none() {
            self.claim.admit().await?;
            tunnels.rotate_token(object).await?;
            record(ConnectorStage::Renewing).await?;
        }
        let connecting = self.connecting(tunnel, object, &tunnels).await?;
        let renewing = stream::iter(self.carrying(&state, tunnel)).then(async |machine| {
            let renewing = async { connecting.at(&self.engine(&machine, &state).await?, LOADS_WITHIN).await };
            renewing.await.map_err(|error| error.at(&machine))
        });
        let connected = DeploymentError::collected(renewing.collect::<Vec<_>>().await)?.into_iter().collect::<BTreeSet<_>>();
        let left = tunnels.replicas(object).await?.into_iter().map(|replica| replica.id).filter(|replica| !connected.contains(replica));
        let disconnecting = left.map(async |replica| tunnels.disconnect(object, replica).await.map_err(DeploymentError::from));
        DeploymentError::collected(join_all(disconnecting).await).map(drop)
    }

    pub(super) async fn leave_tunnel(&self, zone: &DnsZone) -> Result<(), DeploymentError> {
        let (address, state) = (tunnel_of(zone), self.claim.current().await?);
        let is_used = self.routed().any(|routed| leads_through(routed, &address)) || state.tunnelled(&address).next().is_some();
        let Some(object) = state.object(&address).filter(|_| !is_used) else { return Ok(()) };
        let entered = state.entered().map(|(machine, _)| machine).filter(|machine| state.retains_work(machine.name()));
        DeploymentError::collected(self.on_engines(entered, &state, async |_, docker| end_connectors(docker, |tunnel, _| *tunnel == address, GRACE_PERIOD).await).await)?;
        if state.declared.is_none() || !state.is_adopted(&address) {
            return Ok(());
        }
        self.claim.admit().await?;
        let tunnels: &dyn Supplier<Tunnel> = &self.applied_tunnels(&address, &state).await?;
        let origin = origin(&self.project);
        let leads_here = |found: &Observation<Tunnel>| found.observed.origin(EVERY_HOSTNAME) == Some(origin.as_str());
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
        _ => output.success(format_args!("curl {url}")).map(Some).map_err(|failure| DeploymentError::foreign(FailureClass::Unavailable, failure)),
    }
}

// --- [REMOVAL]

pub(super) async fn end_connectors(docker: &ProjectClient, is_ended: impl Fn(&Address, &str) -> bool, within: Duration) -> Result<(), DeploymentError> {
    let connectors = members(docker, |component, id| matches!(component, Component::Tunnel(_)) && is_ended(&component.into(), id)).await?;
    DeploymentError::collected(join_all(connectors.iter().map(|connector| end(docker, connector, within))).await).map(drop)
}

pub(crate) async fn end(docker: &ProjectClient, connector: &str, within: Duration) -> Result<(), DeploymentError> {
    if docker.container(connector).await?.is_some_and(|connector| connector.is_running()) {
        let helper = temporary::Container::in_network(docker, format!("container:{connector}")).await?;
        let metrics = format!("http://{}/metrics", (RunParameters { .. }).metrics);
        let is_idle = async || ask(&helper, metrics.clone()).await.is_ok_and(|metrics| metrics.is_some_and(|metrics| running_requests(&metrics) == Some(0)));
        let finished = finish(docker, connector, within, is_idle).await;
        DeploymentError::cleaned(finished, helper.close().await.map_err(DeploymentError::from))?;
    }
    Ok(docker.remove_owned([connector]).await?)
}

fn running_requests(metrics: &[u8]) -> Option<u64> {
    let requests = |line: &str| line.strip_prefix("cloudflared_tunnel_concurrent_requests_per_tunnel ")?.trim().parse().ok();
    str::from_utf8(metrics).ok()?.lines().find_map(requests)
}
