use core::fmt;
use core::future::pending;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use zirbana::environment::Environment;
use zirbana::hosting::HostedService;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Segment};
use zirbana_accounts::{Observation, Owner, Provider, Recorded, Supplier};
use zirbana_managed_databases::servers::{self, Backup, Capacity, Change, Network, Origin, Server, Software, Source, State};
use zirbana_placement::services::{NativeNames, ServicePlacement};
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_provisioning::graph::{self, Action, Graph};

use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::requirements::Scope;
use crate::apply::{completed, execute};
use crate::changes::{change, made, within};
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::plan::{Apps, Target, environment, placement};
use crate::rollout::{self, Applied};
use crate::state::{self, OBJECT, Snapshot, claimed};
use crate::storage::refused;
use crate::suppliers::unsupported_by;

// --- [VALUES] --------------------------------------------------------------------------

const FORMER: &str = "former";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Point {
    #[display("backup {_0}")]
    Backup(String),
    #[display("{_0}")]
    Time(Timestamp),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Order {
    offering: HostedService,
    source: Recorded,
    point: Point,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Restoration {
    backend: Name,
    pub(crate) environment: Name,
    instance: Name,
    address: Address,
    provider: Provider,
    region: Option<String>,
    order: Order,
    capacity: Capacity,
    sources: Option<BTreeSet<Source>>,
    databases: BTreeSet<Address>,
}

impl fmt::Display for Restoration {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { environment, instance, provider, region, order: Order { source, point, .. }, capacity, sources, databases, .. } = self;
        let source = &source.identity.id;
        write!(out, "Restore {instance} of {environment} to {point}\n  Order a new server at {provider}")?;
        region.iter().try_for_each(|region| write!(out, " in {region}"))?;
        writeln!(out, " from {source}, with the size of {source}: {capacity}")?;
        sources.iter().try_for_each(|sources| writeln!(out, "  Admit the sources of {source}: {}", sources.iter().format(", ")))?;
        writeln!(out, "  Point {instance} at the new server, and apply the environment, which moves {} and replaces their apps", databases.iter().format(", "))?;
        writeln!(out, "Writes since {point} stay on {source} alone. Nothing deletes it, so {provider} bills both servers until you delete it there.")
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Restored {
    pub(crate) instance: Name,
    pub(crate) server: Recorded,
    pub(crate) former: Recorded,
    #[serde(flatten)]
    pub(crate) applied: Applied,
}

impl fmt::Display for Restored {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { instance, server, former, applied } = self;
        writeln!(out, "{applied}{instance} is served by {}. {} stands with its data until you delete it at its supplier", server.identity.id, former.identity.id)
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Restorable {
    pub(crate) instance: Name,
    pub(crate) provider: Provider,
    pub(crate) server: String,
    pub(crate) backups: Vec<Backup>,
}

impl fmt::Display for Restorable {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { instance, provider, server, backups } = self;
        writeln!(out, "{provider} holds {} backups of {server}, which serves {instance}", backups.len())?;
        backups.iter().try_for_each(|Backup { id, created_at, bytes, ready }| {
            write!(out, "{id}")?;
            created_at.iter().try_for_each(|at| write!(out, "  {at}"))?;
            bytes.iter().try_for_each(|bytes| write!(out, "  {}", bytesize::ByteSize(*bytes)))?;
            writeln!(out, "{}", if *ready { "" } else { "  not ready" })
        })?;
        writeln!(out, "State one of these IDs, or a time with `--at`, to plan a restore")
    }
}

struct Standing {
    address: Address,
    offering: HostedService,
    source: Recorded,
    found: Observation<Server>,
    databases: BTreeSet<Address>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn backups(run: &Run, document: &Document, environment: &Name, host: &Host, instance: &Name) -> Result<Restorable, DeploymentError> {
    let (operator, named) = opened(run, document, environment, host).await?;
    run.bounded(async || {
        let Standing { offering, source, .. } = standing(&operator, named, &operator.state().await?, instance).await?;
        let account = operator.accounts.database_account(instance, &offering).await?;
        let backups = account.backups(&source.identity.id).await?;
        Ok(Restorable { instance: instance.clone(), provider: account.provider(), server: source.identity.id, backups })
    })
    .await
}

pub(crate) async fn plan(run: &Run, document: &Document, environment: &Name, host: &Host, instance: &Name, point: Point) -> Result<Restoration, DeploymentError> {
    let (operator, named) = opened(run, document, environment, host).await?;
    run.bounded(async || planned(&operator, named, &operator.state().await?, instance, point).await).await
}

impl Restoration {
    pub(crate) async fn apply(self, run: &Run, document: &Document, host: &Host) -> Result<Restored, DeploymentError> {
        let Self { backend, environment, instance, address, order: Order { source, point, .. }, .. } = &self;
        let (operator, named) = opened(run, document, environment, host).await?;
        (*backend == document.backend).ok_or_else(|| self.stale())?;
        let scope = zirbana_state::Scope::write([claimed(address)]).reading([state::environment()]);
        let restoring = operator.claimed(run, scope, format!("backup restore {environment} {instance}"), async |claim| {
            let current = run.bounded(async || planned(&operator, named, &claim.state(), instance, point.clone()).await).await?;
            (current == self).ok_or_else(|| self.stale())?;
            let (state, work, [order, runtime]) = (claim.state(), serde_json::to_value(&self.order)?, [Segment::Backup, Segment::Runtime].map(|part| address.child(part)));
            let earlier = state.record(&order).filter(|record| record.standing.as_ref().is_some_and(|standing| standing.work == work)).and_then(|record| record.outputs());
            let outputs = match earlier {
                Some(outputs) => outputs.clone(),
                None => {
                    let limit = SignedDuration::try_from(within(&runtime)).ok();
                    let ordering = graph::Change { within: limit, outputs: made(), ..change(&state, order.clone(), Action::Create, work) };
                    let ordered = execute(run, Graph::new([ordering], [])?, BTreeMap::new(), claim, false, pending(), async |step| Box::pin(fulfil(&operator.accounts, step)).await).await;
                    completed(ordered)?.remove(&order).ok_or_else(|| refused(&order, "was not sent"))?
                }
            };
            let object = outputs.values.get(OBJECT).ok_or_else(|| refused(&order, "recorded no server"))?;
            let moving = claim.record(&runtime, |held| held.outputs_mut().map(|serving| serving.values.insert(OBJECT.to_owned(), object.clone())));
            moving.await?;
            Ok(serde_path_to_error::deserialize::<_, Recorded>(object)?)
        });
        let server = restoring.await?;
        let moving = || format!("move the apps to {}, which now serves {instance}. `apply` continues with it", server.identity.id);
        let applied = Box::pin(rollout::apply(run, document, (&Target::Named(environment.clone()), &Apps::new()), host)).await.map_err(|error| error.during(moving()))?;
        Ok(Restored { instance: instance.clone(), server, former: source.clone(), applied })
    }

    fn stale(&self) -> DeploymentError { refused(&self.address, "is served by another server than the plan shows, or its server changed since. Plan the restore again") }
}

pub(crate) async fn fulfil(accounts: &Accounts, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
    let (address, request) = (&step.change.address, step.request.id);
    let Order { offering, source, point } = serde_path_to_error::deserialize(&step.request.work)?;
    let account = accounts.database_account(address, &offering).await?;
    let servers: &dyn Supplier<Server> = &*account;
    let left = step.abandoned(servers).await?.into_iter().find(|(_, left)| left.observed.state != Some(State::Deleting));
    let left = left.map(|(_, left)| refused(address, format!("still holds {} of an earlier restore, which failed. Delete it at its supplier, then restore again", left.identity.id)));
    left.map_or(Ok(()), Err)?;
    let Observation { observed: Server { engine, capacity, sources, endpoints, network, .. }, .. } = servers.require(&source).await?;
    let (engine, capacity) = match (engine, capacity) {
        (Software::Known(engine), Some(capacity)) => Ok((engine, capacity)),
        _ => Err(refused(address, "comes from a server whose engine or size the engine does not know")),
    }?;
    let ordered = Capacity { nodes: None, storage_bytes: capacity.storage_bytes.filter(|_| servers.provider() != Provider::Azure), ..capacity.clone() };
    let is_private = !endpoints.is_empty() && endpoints.iter().all(|endpoint| endpoint.private == Some(true));
    let network = network.filter(|_| is_private).map(|id| Network { id, dns_zone: None });
    let origin = match &point {
        Point::Backup(backup) => Origin::Backup { server: &source.identity.id, backup },
        Point::Time(at) => Origin::Time { server: &source.identity.id, at: *at },
    };
    let name = Owner::name("db", request);
    let found = step.create(servers, servers::Request { name: &name, engine, origin, capacity: &ordered, network: network.as_ref(), sources: None }).await?;
    let held = servers.record(found.identity, Some(request)).await?;
    step.change(servers, &held, Change::Resize(&capacity), None).await?;
    OptionFuture::from(sources.as_ref().map(|sources| step.change(servers, &held, Change::Admit(sources), None))).await.transpose()?;
    Ok(Outputs::default().with(OBJECT, &held)?.with(FORMER, &source)?)
}

async fn opened<'project>(run: &Run, document: &'project Document, name: &Name, host: &'project Host) -> Result<(Operator<'project>, &'project Environment), DeploymentError> {
    let named = environment(document, name)?;
    let instances = placement(document, named, &NativeNames::default())?.resources.instances;
    Ok((Operator::open(run, document, Some(named), host, Scope::deploy(&instances)).await?, named))
}

async fn standing(operator: &Operator<'_>, named: &Environment, state: &Snapshot, name: &Name) -> Result<Standing, DeploymentError> {
    let instances = placement(operator.document, named, &state.native())?.resources.instances;
    let instance = instances.iter().find(|instance| instance.name() == name);
    let (instance, offering) = instance.and_then(|instance| Some((instance, instance.placed.provider()?))).ok_or_else(|| unsupported_by(name, "is no hosted database of this environment"))?;
    let (address, runtime) = (instance.address(), instance.address().child(Segment::Runtime));
    let is_changing = state.record(&runtime).is_some_and(|record| record.open().is_some());
    (!is_changing).ok_or_else(|| refused(&runtime, "has an unfinished order or change. Run `apply` first"))?;
    let source = state.held(&runtime)?.ok_or_else(|| refused(&runtime, "has no server yet"))?;
    source.owner.ok_or_else(|| refused(&runtime, "is declared with `existing`, so the engine never replaces it. Restore it at its supplier and state the ID of the new server"))?;
    let account = operator.accounts.database_account(name, offering).await?;
    let found = (&*account as &dyn Supplier<Server>).require(&source).await?;
    Ok(Standing { address, offering: offering.clone(), source, found, databases: instance.shares.iter().map(|share| share.owner.clone()).collect() })
}

async fn planned(operator: &Operator<'_>, named: &Environment, state: &Snapshot, name: &Name, point: Point) -> Result<Restoration, DeploymentError> {
    let Standing { address, offering, source, found, databases } = standing(operator, named, state, name).await?;
    let account = operator.accounts.database_account(name, &offering).await?;
    let order = Order { offering, source, point };
    let (request, work) = (address.child(Segment::Backup), serde_json::to_value(&order)?);
    let is_ordered = state.record(&request).is_some_and(|record| record.live().any(|sent| sent.work == work));
    let held = match &order.point {
        Point::Backup(id) if !is_ordered => account.backups(&order.source.identity.id).await?.into_iter().find(|backup| backup.id == *id).map(|backup| backup.ready),
        Point::Time(at) if !is_ordered => (*at <= Timestamp::now()).then_some(true),
        Point::Backup(_) | Point::Time(_) => Some(true),
    };
    let reason = match held {
        Some(true) => None,
        Some(false) => Some(format!("cannot return to {}, which is not ready", order.point)),
        None => Some(format!("cannot return to {}, which {} does not hold. `backup restore {} {name}` lists what it holds", order.point, account.provider(), named.id.name())),
    };
    reason.map_or(Ok(()), |reason| Err(refused(&address, reason)))?;
    let (backend, environment, provider, region) = (operator.document.backend.clone(), named.id.name().clone(), account.provider(), found.location.region);
    let capacity = found.observed.capacity.ok_or_else(|| refused(&address, "has a server whose size its supplier does not state"))?;
    Ok(Restoration { backend, environment, instance: name.clone(), address, provider, region, order, capacity, sources: found.observed.sources, databases })
}
