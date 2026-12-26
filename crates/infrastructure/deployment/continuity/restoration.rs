use core::{fmt, future::pending, iter};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zirbana::reference::{Address, Segment};
use zirbana::{environment::Environment, hosting::HostedService, names::Name, project::Document};
use zirbana_accounts::{Owner, Provider, Recorded, Supplier};
use zirbana_managed_databases::servers::{self, Backup, Capacity, Change, Engine, Network, Origin, Point, Server, Source, State};
use zirbana_placement::catalog::Generated;
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_provisioning::graph::{self, Action, Graph};

use crate::accounts::providers::Place;
use crate::apply::{completed, execute};
use crate::changes::{change, object_outputs};
use crate::host::{Host, Run};
use crate::hosted::{Configuration, Opened, configuration, managed};
use crate::operator::Operator;
use crate::plan::{Apps, Target, environment, placement};
use crate::rollout::{self, Applied};
use crate::state::{self, OBJECT, Snapshot, claimed};
use crate::{DeploymentError, accounts::Accounts};
use crate::{storage::refused, suppliers::unsupported_by};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Order {
    offering: HostedService,
    source: Recorded,
    point: Point,
    region: Option<String>,
    capacity: Capacity,
    network: Option<Network>,
    sources: Option<BTreeSet<Source>>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Restoration {
    backend: Name,
    pub(crate) environment: Name,
    instance: Name,
    address: Address,
    provider: Provider,
    order: Order,
    databases: BTreeSet<Address>,
}

impl fmt::Display for Restoration {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { environment, instance, provider, order: Order { source, point, region, capacity, network, sources, .. }, databases, .. } = self;
        let source = &source.identity.id;
        write!(out, "Restore {instance} of {environment} to {point}\n  Order a new server at {provider}")?;
        region.iter().try_for_each(|region| write!(out, " in {region}"))?;
        writeln!(out, " from {source}, with the size of {source}: {capacity}")?;
        network.iter().try_for_each(|network| writeln!(out, "  Use network {}", network.id))?;
        sources.iter().try_for_each(|sources| writeln!(out, "  Admit the sources of {source}: {}", sources.iter().format(", ")))?;
        writeln!(out, "  Open an administrator session on the replacement before moving {} and replacing their apps", databases.iter().format(", "))?;
        writeln!(out, "Writes since {point} stay on {source} alone. Nothing deletes it, so {provider} bills both servers until you delete it there.")
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Restored {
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

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Restorable {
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn backups(run: &Run, document: &Document, environment: &Name, host: &Host, instance: &Name) -> Result<Restorable, DeploymentError> {
    let (operator, named) = opened(run, document, environment, host).await?;
    run.bounded(async || {
        let state = operator.state().await?;
        let (_, held, address, _) = serving(&operator, named, &state, instance)?;
        let runtime = address.child(Segment::Runtime);
        let Opened { account, held, .. } = Opened::of(&operator.accounts, &state, &runtime, Some(held)).await?.ok_or_else(|| refused(&runtime, "has no server at its supplier"))?;
        let backups = account.backups(&held.identity.id).await?;
        Ok(Restorable { instance: instance.clone(), provider: account.provider(), server: held.identity.id, backups })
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
        let outdated = || refused(address, "is served by another server than the plan shows, or its server changed since. Plan the restore again");
        (*backend == document.backend).ok_or_else(outdated)?;
        let scope = zirbana_state::Scope::write([claimed(address)]).reading([state::environment()]);
        let restoring = operator.reviewed(run, scope, format!("backup restore {environment} {instance}"), async |review| {
            let state = review.state();
            crate::rotation::ensure_idle(&state, environment)?;
            let work = serde_json::to_value(&self.order)?;
            let [order, runtime] = [Segment::Backup, Segment::Runtime].map(|part| address.child(part));
            let earlier = state.record(&order).filter(|record| record.standing.as_ref().is_some_and(|standing| standing.work == work)).and_then(|record| record.outputs());
            let serving = state.held(&runtime)?;
            let replacement = earlier.and_then(|outputs| outputs.values.get(OBJECT)).map(serde_path_to_error::deserialize::<_, Recorded>).transpose()?;
            if let Some(held) = replacement.filter(|held| serving.as_ref() == Some(held)) {
                return Ok(held);
            }
            (serving.as_ref() == Some(source)).ok_or_else(outdated)?;
            let current = run.bounded(async || planned(&operator, named, &state, instance, point.clone()).await).await?;
            (current == self).ok_or_else(outdated)?;
            let claim = review.accept().await?;
            let outputs = match earlier {
                Some(outputs) => outputs.clone(),
                None => {
                    let ordering = graph::Change { outputs: object_outputs(), ..change(&state, order.clone(), Action::Create, work) };
                    let ordered = execute(run, Graph::new([ordering], [])?, BTreeMap::new(), claim, false, pending(), async |step| Box::pin(fulfil(&operator.accounts, step)).await).await;
                    completed(ordered)?.remove(&order).ok_or_else(|| refused(&order, "was not sent"))?
                }
            };
            let object = outputs.values.get(OBJECT).ok_or_else(|| refused(&order, "recorded no server"))?;
            let held = serde_path_to_error::deserialize::<_, Recorded>(object)?;
            claim.admit().await?;
            run.bounded(async || {
                let opened = Opened::of(&operator.accounts, &state, &runtime, Some(held.clone())).await?.ok_or_else(|| refused(&order, "the replacement is gone at its supplier"))?;
                opened.prepare_restore(&runtime, &state, run.parallel).await.map_err(|error| error.during(format!("connect to replacement {} as its administrator", held.identity.id)))
            })
            .await?;
            claim
                .record(&runtime, |record| {
                    let runtime_outputs = record.outputs_mut().ok_or_else(outdated)?;
                    let prior = runtime_outputs.values.get(OBJECT).ok_or_else(outdated)?;
                    (serde_path_to_error::deserialize::<_, Recorded>(prior)? == *source).ok_or_else(outdated)?;
                    runtime_outputs.values.insert(OBJECT.to_owned(), object.clone());
                    Ok::<_, DeploymentError>(())
                })
                .await??;
            Ok(held)
        });
        let server = restoring.await?;
        let moving = || format!("move the apps to {}, which now serves {instance}. `apply` continues with it", server.identity.id);
        let applied = Box::pin(rollout::apply(run, document, (&Target::Named(environment.clone()), &Apps::new()), host)).await.map_err(|error| error.during(moving()))?;
        Ok(Restored { instance: instance.clone(), server, former: source.clone(), applied })
    }
}

pub(crate) async fn fulfil(accounts: &Accounts, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
    let (address, request) = (&step.change.address, step.request.id);
    let Order { offering, source, point, capacity, network, sources, .. } = serde_path_to_error::deserialize(&step.request.work)?;
    let account = accounts.database_account(address, &offering).await?;
    let servers: &dyn Supplier<Server> = &*account;
    let left = step.abandoned(servers).await?.into_iter().find(|(_, left)| left.observed.state != Some(State::Deleting));
    let left = left.map(|(_, left)| refused(address, format!("still holds {} of an earlier restore, which failed. Delete it at its supplier, then restore again", left.identity.id)));
    left.map_or(Ok(()), Err)?;
    let ordered = Capacity { nodes: None, storage_bytes: capacity.storage_bytes.filter(|_| servers.provider() != Provider::Azure), ..capacity.clone() };
    let origin = Origin::Restored { server: &source.identity.id, point: &point };
    let name = Owner::name("db", request);
    let opening = sources.as_ref().filter(|_| servers.provider() != Provider::Azure);
    let found = step.create(servers, servers::Request { name: &name, engine: Engine::Postgres, origin, capacity: &ordered, network: network.as_ref(), sources: opening }).await?;
    let held = servers.record(&found, Some(request)).await?;
    let changes = iter::chain([Change::Resize(&capacity)], sources.as_ref().map(Change::Admit)).chain((servers.provider() == Provider::Aws).then_some(Change::ManageAdministrator));
    for change in changes {
        step.change(servers, &held, change, None).await?;
    }
    Ok(Outputs::default().with(OBJECT, &held)?.with("former", &source)?)
}

async fn opened<'project>(run: &Run, document: &'project Document, name: &Name, host: &'project Host) -> Result<(Operator<'project>, &'project Environment), DeploymentError> {
    let named = environment(document, name)?;
    Ok((Operator::connecting(run, document, Some(named), host).access(run).await?, named))
}

fn serving(operator: &Operator<'_>, named: &Environment, state: &Snapshot, name: &Name) -> Result<(Configuration, Recorded, Address, BTreeSet<Address>), DeploymentError> {
    let instances = placement(operator.document, named, &state.native())?.resources.instances;
    let instance = instances.iter().find(|instance| instance.name() == name);
    let (instance, offering) = instance.and_then(|instance| Some((instance, managed(instance)?))).ok_or_else(|| unsupported_by(name, "is no hosted database of this environment"))?;
    let (address, runtime) = (instance.address(), instance.address().child(Segment::Runtime));
    let is_changing = state.record(&runtime).is_some_and(|record| record.open().is_some());
    (!is_changing).ok_or_else(|| refused(&runtime, "has an unfinished order or change. Run `apply` first"))?;
    let held = state.held(&runtime)?.ok_or_else(|| refused(&runtime, "has no server yet"))?;
    held.owner.ok_or_else(|| refused(&runtime, "is declared with `existing`, so the engine never replaces it. Restore it at its supplier and state the ID of the new server"))?;
    let configured = configuration(state, &runtime)?.ok_or_else(|| refused(&runtime, "has no recorded hosting configuration"))?;
    configured.is_at(offering).ok_or_else(|| refused(&runtime, "is declared at another supplier or region than its server, and a restore stays where the server is"))?;
    Ok((configured, held, address, instance.shares.iter().map(|share| share.owner.clone()).collect()))
}

async fn planned(operator: &Operator<'_>, named: &Environment, state: &Snapshot, name: &Name, point: Point) -> Result<Restoration, DeploymentError> {
    let (configured, held, address, databases) = serving(operator, named, state, name)?;
    if configured.is_generated() {
        state.services.stored(configured.name())?.secret(Generated::Password)?;
    }
    let provider = Place::of_service(&configured.provider).ok_or_else(|| refused(&address, "has no supplier for the recorded database"))?.provider();
    let (backend, environment) = (operator.document.backend.clone(), named.id.name().clone());
    let remembered = state
        .record(&address.child(Segment::Backup))
        .into_iter()
        .flat_map(|record| record.open().into_iter().chain(record.standing.as_ref().filter(|_| record.outputs().is_some())))
        .map(|request| serde_path_to_error::deserialize::<_, Order>(&request.work))
        .process_results(|mut orders| orders.find(|order| (&order.source, &order.point, &order.offering) == (&held, &point, &configured.provider)))?;
    let order = match remembered {
        Some(order) => order,
        None => {
            let runtime = address.child(Segment::Runtime);
            let Opened { account, held, server, .. } = Opened::of(&operator.accounts, state, &runtime, Some(held)).await?.ok_or_else(|| refused(&runtime, "has no server at its supplier"))?;
            let Server { capacity, network, sources, endpoints, role, .. } = server.observed;
            endpoints
                .iter()
                .any(|endpoint| endpoint.role == role && endpoint.private != Some(true))
                .ok_or_else(|| refused(&address, "the source has no public endpoint for the operator to reach a replacement"))?;
            let ready = match &point {
                Point::Backup(id) => account.backups(&held.identity.id).await?.into_iter().find(|backup| backup.id == *id).map(|backup| backup.ready),
                Point::Time(at) => (*at <= Timestamp::now()).then_some(true),
            };
            let refusal = match ready {
                Some(true) => None,
                Some(false) => Some("is not ready".to_owned()),
                None => Some(format!("{provider} does not hold. `backup restore {environment} {name}` lists what it holds")),
            };
            refusal.map_or(Ok(()), |reason| Err(refused(&address, format!("cannot return to {point}, which {reason}"))))?;
            let capacity = capacity.ok_or_else(|| refused(&address, "has a server whose size its supplier does not state"))?;
            let network = network.map(|id| Network { id, dns_zone: None, public: true });
            Order { offering: configured.provider, source: held, point, region: server.location.region, capacity, network, sources }
        }
    };
    Ok(Restoration { backend, environment, instance: name.clone(), address, provider, order, databases })
}
