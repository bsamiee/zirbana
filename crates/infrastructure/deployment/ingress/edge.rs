use core::time::Duration;
use std::collections::BTreeMap;

use bollard::models::ContainerCreateBody;
use futures::future::join_all;
use itertools::Itertools;
use reqwest::Url;
use secrecy::ExposeSecret;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::errors::Subject;
use zirbana::names::Domain;
use zirbana::provider::{DnsZone, cloudflare};
use zirbana::reference::{Address, Origin, Segment};
use zirbana::route::Edge;
use zirbana_accounts::{Observation, Recorded, Refusal};
use zirbana_dns::zones::Zone;
use zirbana_docker::containers::health::Probe;
use zirbana_docker::{Docker, Project};
use zirbana_edge::{Connector, Tunnels, check_certificate};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::placement::Addressed;
use zirbana_provisioning::execution::{Outputs, Step};

use super::Ingress;
use super::gateway::{Entry, Gateway, proxy_name};
use crate::accounts::Accounts;
use crate::state::{Snapshot, object};
use crate::storage::refused;
use crate::suppliers::obtain;
use crate::{DeploymentError, FailureClass};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn tunnel_of(zone: &DnsZone) -> Address { Address::from(zone.id()).child(Segment::Tunnel) }

pub(crate) fn tunnels(named: &Environment) -> BTreeMap<Address, (&DnsZone, &cloudflare::Tunnel)> {
    let tunnelled = named.routes.iter().filter_map(|route| route.edge.as_ref().zip(named.route_zone(route)));
    tunnelled.map(|(Edge::Tunnel(tunnel), zone)| (tunnel_of(zone), (zone, tunnel))).collect()
}

pub(crate) async fn uncertified<'route>(accounts: &Accounts, zones: &[Observation<Zone>], routes: impl Iterator<Item = &'route Addressed>) -> Vec<(Subject, DeploymentError)> {
    let tunnelled = routes.filter(|stated| matches!(stated.route.edge, Some(Edge::Tunnel(_)))).unique_by(|stated| &stated.address.fqdn);
    let checking = tunnelled.filter_map(|Addressed { address, .. }| {
        let (zone, domain) = (&address.zone, address.zone.id().domain().as_ref());
        let serving = zones.iter().find(|found| found.observed.serves(domain))?;
        Some(async move {
            let checked = async {
                let client = accounts.scope(zone.credential_scope()).cloudflare(zone.id())?;
                Ok::<_, DeploymentError>(check_certificate(&client, (&serving.identity.id, domain), address.fqdn.as_ref()).await?)
            };
            Some((Segment::Route(address.fqdn.clone()).into(), checked.await.err()?))
        })
    });
    join_all(checking).await.into_iter().flatten().collect()
}

pub(crate) async fn create(named: &Environment, accounts: &Accounts, step: &mut Step<'_, Address, DeploymentError>, state: &Snapshot) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address;
    let origin = &serde_path_to_error::deserialize::<_, Origin>(&step.request.work)?;
    let tunnels = client(named, accounts, address).await?;
    let (held, _) = obtain(&*tunnels, origin, state.acquired(address, origin, Some(tunnels.provider()))?, step, async |ordering| Ok(ordering.create(&*tunnels, ()).await?)).await?;
    object(step, &held, origin)
}

impl Ingress<'_> {
    pub(crate) async fn connect(&self, tunnel: &Address, held: &Recorded, accounts: &Accounts, within: Duration) -> Result<(), DeploymentError> {
        let Self { gateway, observed, environment, placement, .. } = self;
        let origin = Url::parse(&origin(&gateway.name));
        let origin = origin.map_err(|source| DeploymentError::foreign(FailureClass::Defect, source).during(format!("form the address of {}", gateway.name)))?;
        let tunnelled = placement.routes.iter().filter(|stated| stated.route.edge.is_some() && tunnel_of(&stated.address.zone) == *tunnel);
        let origins = tunnelled.map(|stated| (stated.address.fqdn.to_string(), Some(origin.clone()))).collect();
        let connect = async |connector: Connector| {
            let body = ContainerCreateBody {
                cmd: Some(connector.arguments),
                env: Some(connector.environment.iter().map(|(name, value)| format!("{name}={}", value.expose_secret())).collect()),
                ..ContainerCreateBody::default()
            };
            let spec = Gateway::service(gateway.project, &connector_name(gateway.project, &held.identity.id), ServiceEngine::Cloudflared, Probe::default(), body);
            gateway.docker.converge_from(&spec, observed).await.map(drop).map_err(DeploymentError::from)
        };
        let hostname = Box::pin(client(environment, accounts, tunnel).await?.serve(held, &origins, within, connect)).await?;
        self.tunnels.lock().await.insert(tunnel.clone(), hostname);
        Ok(())
    }
}

pub(crate) async fn find(named: &Environment, accounts: &Accounts, address: &Address, held: Option<Recorded>) -> Result<Option<String>, DeploymentError> {
    Ok(observe(named, accounts, address, held).await?.map(|found| found.identity.id))
}

pub(crate) async fn observe(named: &Environment, accounts: &Accounts, address: &Address, held: Option<Recorded>) -> Result<Option<Observation<zirbana_edge::Tunnel>>, DeploymentError> {
    let Some(held) = held else { return Ok(None) };
    Ok(client(named, accounts, address).await?.recorded(&held).await?)
}

pub(crate) fn proxy_origin(project: &Project) -> String { origin(&proxy_name(&crate::ownership::ingress_project(project))) }

fn origin(proxy: &str) -> String { format!("http://{proxy}:{}", Entry::Edge.port()) }

pub(crate) async fn remove<'docker>(
    (named, project): (&Environment, &Project),
    accounts: &Accounts,
    dockers: impl IntoIterator<Item = &'docker Docker>,
    held: &Recorded,
    step: &mut Step<'_, Address, DeploymentError>,
) -> Result<Outputs, DeploymentError> {
    let address = &step.change.address;
    let connector = connector_name(project, &held.identity.id);
    let stopped = join_all(dockers.into_iter().map(async |docker| match docker.container(&connector).await?.and_then(|container| container.id) {
        Some(id) => docker.remove_owned(project, &id).await,
        None => Ok(()),
    }))
    .await;
    DeploymentError::all(stopped.into_iter().filter_map(Result::err).map(DeploymentError::from))?;
    step.remove(&*client(named, accounts, address).await?, held).await?;
    Ok(Outputs::default())
}

pub(super) async fn withdraw(accounts: &Accounts, state: &Snapshot, zone: &DnsZone, host: &Domain) -> Result<(), DeploymentError> {
    let address = &tunnel_of(zone);
    let Some((held, recorded)) = state.held(address)?.zip(state.declared.as_deref()) else { return Ok(()) };
    let left = BTreeMap::from([(host.to_string(), None)]);
    match client(recorded, accounts, address).await?.change(&held, &left, Uuid::new_v4()).await {
        Err(gone) if gone.refusal() == Some(Refusal::Absent) => Ok(()),
        changed => Ok(changed.map(drop)?),
    }
}

pub(crate) fn connector_name(project: &Project, tunnel: &str) -> String { format!("{}-{tunnel}", proxy_name(project)) }

pub(crate) async fn client(named: &Environment, accounts: &Accounts, address: &Address) -> Result<Tunnels, DeploymentError> {
    let (zone, tunnel) = tunnels(named).remove(address).ok_or_else(|| refused(address, "has no recorded declaration"))?;
    accounts.edge(zone, tunnel).await
}
