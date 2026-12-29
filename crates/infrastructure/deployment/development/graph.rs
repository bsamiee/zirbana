use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use nonempty_collections::nev;
use serde_json::{Value, json};
use zirbana::app::process::Trigger;
use zirbana::daemon::OUTBOX_RELAY;
use zirbana::errors::{Subject, grouped};
use zirbana::literal;
use zirbana::reference::{Address, Kind, LOCAL, Producer, Segment};
use zirbana_docker::containers::{is_running, name_of};
use zirbana_docker::{Docker, containers::comparison::Difference};
use zirbana_docker::{projects::Observation, projects::plan::Change};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::resources::Resources;
use zirbana_placement::services::Instance;
use zirbana_provisioning::graph::{Action, Graph, Wait};
use zirbana_provisioning::history::History;

use super::builds::artifacts;
use super::checkouts::Stack;
use super::docker::LocalEngine;
use super::environment::{Inputs, LocalEnvironment};
use crate::DeploymentError;
use crate::changes::{self, DesiredAction, DesiredChange, Order, Reconciliation, ResourceObservation, machine_address, overlay};
use crate::containers::pinned;
use crate::definition::values::{Reader, Suppliers};
use crate::errors::both;
use crate::host::paths::EngineHome;
use crate::plan::inventory::supervision::Supervised;
use crate::plan::report::Plan;
use crate::plan::report::local::{self, Effect};
use crate::plan::values;
use crate::services::ServiceTarget;
use crate::services::ports::{Operations, part};
use crate::services::postgres::queues::relays::uses_messaging;
use crate::services::postgres::schemas::SchemaInputs;
use crate::services::postgres::{Reached, Review};
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default)]
pub(super) struct Reading {
    effects: BTreeMap<Address, Vec<Effect>>,
    live: BTreeMap<Address, ResourceObservation>,
    leaving: BTreeSet<Address>,
    refusals: BTreeMap<Address, String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn here(part: Option<Segment>) -> Address { machine_address(&literal!(Name, LOCAL), part) }

pub(super) fn remover(address: &Address, is_declared: impl Fn(&Address) -> bool) -> Option<Address> {
    let app = Address::from(address.root().clone());
    match address.segments() {
        [Segment::App(_), Segment::Process(_)] if is_declared(&app) => Some(app.child(Segment::Release)),
        [Segment::App(_), ..] => Some(here(Some(Segment::Runtime))),
        [Segment::Container(_)] => Some(here(Some(Segment::Services))),
        [Segment::Daemon(_)] => Some(here(Some(Segment::Daemons))),
        _ => None,
    }
}

fn order(of: &DesiredChange, on: &DesiredChange) -> Option<Order> {
    match (of.address.segments(), on.address.segments()) {
        ([Segment::Machine(_), Segment::Daemons], [Segment::Machine(_)]) | ([Segment::App(_), Segment::Artifacts], [Segment::Machine(_), Segment::Runtime]) => Some(Order::Needs),
        ([Segment::App(app), Segment::Release], [Segment::App(held), Segment::Process(_)])
        | ([Segment::App(app), Segment::Process(_)], [Segment::App(held), Segment::Database(_) | Segment::Bucket(_) | Segment::Cache(_) | Segment::Kv(_) | Segment::Identity(_)])
            if app == held =>
            Some(Order::Needs),
        _ => None,
    }
}

impl LocalEnvironment<'_> {
    // --- [CHANGES]

    pub(super) fn startable(
        &self,
        inputs: &Inputs,
        history: &History<Address, Value, DeploymentError>,
        substituted: &BTreeSet<Address>,
    ) -> (BTreeSet<Address>, Vec<(Address, BTreeMap<Producer, Wait>)>) {
        let built = self.apps().filter(|app| inputs.prepared.contains_key(&artifacts(app))).map(|app| &app.id).collect::<BTreeSet<_>>();
        let processes = self.selected.processes.iter().filter(|run| built.contains(&run.process.app)).map(|run| {
            let address = Address::from(&run.process);
            let needs = self.selected.dependencies.awaited(&address).filter(|needed| needed.kind() == Kind::Process).cloned().collect::<BTreeSet<_>>();
            (address, needs)
        });
        let refused = self.external().flat_map(|bound| bound.refused_tasks().map(|(task, _)| task).collect::<Vec<_>>()).collect::<BTreeSet<_>>();
        let is_excluded = |address: &Address| substituted.contains(address) || refused.contains(address);
        let processes = processes.filter(|(address, _)| !is_excluded(address)).collect::<BTreeMap<_, _>>();
        let is_met = |starting: &BTreeSet<Address>, needed: &Address| starting.contains(needed) || is_excluded(needed) || history.has_completed(needed);
        let narrowed = iter::successors(Some(processes.keys().cloned().collect::<BTreeSet<_>>()), |starting| {
            let next = starting.iter().filter(|address| processes.get(*address).into_iter().flatten().all(|needed| is_met(starting, needed))).cloned().collect::<BTreeSet<_>>();
            (next.len() < starting.len()).then_some(next)
        });
        let starting = narrowed.last().unwrap_or_default();
        let waiting = processes.into_iter().filter(|(address, _)| !starting.contains(address));
        let waiting = waiting.map(|(address, needs)| (address, needs.into_iter().filter(|needed| !is_met(&starting, needed)).map(|needed| (needed.into(), Wait::Success)).collect())).collect();
        (starting, waiting)
    }

    pub(super) fn graph(
        &self,
        state: &Snapshot,
        is_docker_used: bool,
        inputs: &Inputs,
        starting: &BTreeSet<Address>,
        Reading { effects, live, leaving, refusals }: Reading,
    ) -> Result<Graph<Address, Value>, DeploymentError> {
        let (name, record, instances) = (&literal!(Name, LOCAL), &state.services, self.instances());
        let (Resources { containers, daemons, volumes, .. }, dependencies) = (&self.selected.resources, &self.selected.dependencies);
        let specifications = self.specifications(state, inputs)?;
        let engine = (!self.scopes().is_empty()).then(|| DesiredChange::step(here(None), Action::Check));
        let left = leaving.into_iter().map(|address| DesiredChange { part_of: Some(here(Some(Segment::Daemons))), ..DesiredChange::new(address, DesiredAction::Withdrawn, Value::Null) });
        let suppliers = self.suppliers(Reader::Program, state);
        let external = self.external().map(|bound| bound.change(self.values().view(), bound.describe(self.values(), &suppliers).ok().as_ref()));
        let supervised = changes::daemons(name, daemons, dependencies)?.into_iter().chain(engine).chain(left).chain(external);
        let kept = (!self.is_session()).then(|| DesiredChange::step(here(Some(Segment::Release)), Action::Check));
        let includes = |address: &Address| address.kind() == Kind::Instance || dependencies.declares(address);
        let served = is_docker_used.then(|| changes::services(name, &instances.iter().collect::<Vec<_>>(), containers, dependencies, record, &includes)).transpose()?;
        let runtime = is_docker_used.then(|| DesiredChange::step(here(Some(Segment::Runtime)), Action::Check));
        let relayed = instances.iter().filter(|instance| self.is_session() && uses_messaging(instance, record)).map(Instance::address).collect::<BTreeSet<_>>();
        let relay = (!relayed.is_empty()).then(|| DesiredChange::step(here(Some(Segment::Daemon(literal!(Name, OUTBOX_RELAY)))), Action::Run).needing(relayed));
        let apps = (self.is_session() && is_docker_used).then(|| self.app_changes(inputs, starting)).transpose()?;
        let volumes = volumes.iter().map(|volume| crate::containers::volumes::change(volume, here(Some(Segment::Runtime)))).collect::<Result<Vec<_>, _>>()?;
        let desired = supervised.chain(kept).chain(served.into_iter().flatten()).chain(runtime).chain(relay).chain(apps.into_iter().flatten()).chain(volumes).collect::<Vec<_>>();
        let parts = grouped::<_, _, BTreeSet<_>>(desired.iter().filter(|_| self.is_session()).filter_map(|change| Some((change.part_of.clone()?, [change.address.clone()]))));
        let desired = desired.into_iter().map(|change| match parts.get(&change.address) {
            Some(parts) => DesiredChange { work: json!({ "parts": parts }), ..change },
            None => change,
        });
        let desired = desired.collect::<Vec<_>>();
        let standing = state.standing().filter(|address| !effects.contains_key(*address)).cloned().collect();
        let decisions = Reconciliation { state, standing, specifications: &specifications, live: &live, protected: changes::protected(self.document, None), refusals, .. };
        let wholes = desired.iter().filter_map(|change| Some((&change.address, change.part_of.as_ref()?))).collect::<BTreeMap<_, _>>();
        let effects = grouped::<_, _, Vec<_>>(effects.into_iter().map(|(address, held)| (wholes.get(&address).copied().cloned().unwrap_or(address), held)));
        decisions.graph(
            name,
            desired,
            order,
            |_| false,
            |_| Vec::new(),
            |change| match effects.get(&change.address) {
                Some(held) => local::stated(change, held),
                None => change,
            },
        )
    }

    fn specifications(&self, state: &Snapshot, Inputs { schemas, prepared, tasks, .. }: &Inputs) -> Result<BTreeMap<Address, Value>, DeploymentError> {
        let (Self { document, selected, .. }, key, values) = (self, state.key().unwrap_or_else(Snapshot::fresh_key), self.values());
        let runtimes = self.instances().iter().map(|instance| {
            let settings = match instance.placed {
                ServiceEngine::Postgres => instance.startup(&document.local.postgres),
                _ => instance.settings.clone(),
            };
            Ok((instance.address().child(Segment::Runtime), json!({ "image": pinned(instance.placed.image()).reference.whole(), "settings": settings })))
        });
        let services = selected.resources.containers.iter().map(|container| values.container(container)).chain(selected.resources.daemons.iter().map(|daemon| values.daemon(daemon)));
        let services = services.map(|program| program.specification(&key).map(|work| (program.owner().clone(), work)));
        let apps = self.apps().flat_map(|app| app.processes().map(move |(name, process)| (app, name, process))).filter(|(_, _, process)| !matches!(process.run, Trigger::Seed(_)));
        let apps = apps.map(|(app, name, process)| {
            let program = values.process(app, (name, process));
            let inputs = tasks.get(program.owner()).map_or(Value::Null, |tree| json!({ "inputs": tree }));
            program.specification(&key).map(|work| (program.owner().clone(), overlay(work, inputs)))
        });
        let databases = schemas.digests().map(|schema| Ok((schema.owner, json!({ "schema": schema.digest }))));
        let sources = prepared.iter().map(|(artifact, prepared)| Ok((artifact.clone(), json!({ "source": prepared.source }))));
        runtimes.chain(services).chain(apps).chain(databases).chain(sources).collect::<Result<_, _>>().map_err(DeploymentError::from)
    }

    fn app_changes(&self, inputs: &Inputs, starting: &BTreeSet<Address>) -> Result<Vec<DesiredChange>, DeploymentError> {
        let apps = self.apps().filter(|app| inputs.prepared.contains_key(&artifacts(app))).collect::<Vec<_>>();
        let runs = self.selected.processes.iter().filter(|run| starting.contains(&(&run.process).into())).cloned().collect::<Vec<_>>();
        let desired = changes::apps(&self.selected.dependencies, apps.iter().copied(), &runs, |_| true)?;
        let released = apps.iter().map(|app| {
            let parts = app.processes().filter(|(_, process)| matches!(process.run, Trigger::Continuous)).map(|(name, _)| name).collect::<BTreeSet<_>>();
            DesiredChange { work: json!({ "parts": parts }), ..DesiredChange::step(Address::from(&app.id).child(Segment::Release), Action::Remove) }
        });
        Ok(desired.into_iter().chain(released).collect())
    }

    // --- [REPORTS]

    fn inputs(&self, state: &Snapshot) -> BTreeMap<Address, values::Inputs> {
        values::inputs(self.values(), |program| {
            let app = program.owner().root().try_as_app_ref().and_then(|name| self.document.app(name));
            let reader = if let Segment::Daemon(_) = program.owner().root() { Reader::Daemon } else { Reader::Container };
            let suppliers = app.map_or_else(|| self.suppliers(reader, state), |app| self.app_values(app, state));
            nev![Box::new(suppliers) as Box<dyn Suppliers + '_>]
        })
    }

    pub(super) async fn planned(&self, state: &Snapshot, withholds: bool) -> Result<Plan, DeploymentError> {
        let Self { document, host, stack: Stack { project, .. }, selected, bound, .. } = self;
        let observing = async {
            let docker = LocalEngine::find(EngineHome::User(&host.home))?;
            let (engine, runtime) = if self.needs_docker() { docker.plan(project, &document.local.docker).await? } else { (docker.observe().await?, Vec::new()) };
            let foreign = engine.as_ref().zip(state.checkout.as_ref()).and_then(|((_, daemon), checkout)| checkout.require(daemon.info.id.as_deref()).err());
            let engine = match foreign {
                None => Ok(engine),
                Some(_) if !self.needs_docker() => Ok(None),
                Some(foreign) => Err(foreign),
            }?;
            let observed = OptionFuture::from(engine.as_ref().map(|(docker, _)| docker.observe_project(project, *bound))).await.transpose()?;
            Ok::<_, DeploymentError>((runtime, engine.zip(observed)))
        };
        let (planned, reached, (schemas, uncaptured)) = tokio::join!(self.supervision(state), Box::pin(observing), self.schemas());
        let ((install, Supervised { live: daemons, leaving, failures: overridden, .. }), (runtime, engine)) = both(planned, reached)?;
        let is_docker_used = self.needs_docker() || engine.as_ref().is_some_and(|(_, observed)| self.owns_objects(observed));
        let is_unseen = withholds && engine.is_none() && runtime.is_empty() && self.has_started(state);
        let unseen = is_unseen.then(|| (here(Some(Segment::Runtime)), DeploymentError::Unresolved("Docker containers")));
        let (services, unresolved) = self.resolved(&schemas);
        let installed = install.iter().flat_map(local::installed).map(|effect| (here(None), effect));
        let prepared = installed.chain(runtime.into_iter().map(|effect| (here(Some(Segment::Runtime)), effect)));
        let operating = engine.as_ref().filter(|_| is_docker_used).map(async |((docker, daemon), observed)| {
            let mut found = state.clone();
            found.forget_gone(observed, |_| true);
            let owner = self.owner(docker, daemon)?;
            let (_, operations) = self.operations(&services, (docker, daemon, owner.as_ref()), observed.clone(), &found, None, &services.reserved_ports()).await?;
            Ok::<_, DeploymentError>((docker, observed, operations))
        });
        let operating = OptionFuture::from(operating).await.transpose()?;
        let (databases, unanswered) = self.databases(state, &schemas, operating.as_ref()).await;
        let lost = engine
            .as_ref()
            .into_iter()
            .flat_map(|(_, observed)| state.volumes.lost(observed, None))
            .filter(|(replica, _)| selected.resources.volumes.iter().any(|volume| Address::from(&volume.id) == replica.owner));
        let lost = lost.map(|(replica, reason)| (replica.owner.clone(), DeploymentError::Reported(reason)));
        let (contained, unplanned) = operating.map_or_default(|(.., Operations { plan, units, unread, .. })| {
            let effects = plan.steps.iter().flat_map(|step| {
                let owner = units.get(step.change.resources().first().name()).map_or_else(|| here(Some(Segment::Services)), part);
                Effect::of(&step.change).into_iter().map(move |effect| (owner.clone(), effect))
            });
            (effects.collect::<Vec<_>>(), unread)
        });
        let overridden = overridden.into_iter().map(|failure| match failure {
            DeploymentError::At { subject: Subject::Declared(daemon), source } => (daemon, *source),
            failure => (here(Some(Segment::Daemons)), failure),
        });
        let uncaptured = uncaptured.into_iter().map(|(owner, failure)| (owner, DeploymentError::from(failure)));
        let refused = uncaptured.chain(unresolved).chain(unplanned).chain(unanswered).chain(overridden).chain(unseen).chain(lost).collect::<Vec<_>>();
        let reasons = grouped::<_, _, Vec<_>>(refused.iter().map(|(owner, error)| (owner.clone(), [Report::new(error).to_string()])));
        let reasons = reasons.into_iter().map(|(owner, reasons)| (owner, reasons.join("\n"))).collect::<BTreeMap<_, _>>();
        let unread = reasons.iter().map(|(owner, reason)| (owner.clone(), ResourceObservation::unread(reason)));
        let reading = Reading {
            effects: grouped(prepared.chain(contained).map(|(address, effect)| (address, [effect]))),
            live: databases.into_iter().chain(daemons).chain(unread).collect(),
            leaving: leaving.into_iter().filter(|address| !self.declared.dependencies.declares(address)).collect(),
            refusals: if withholds { reasons } else { BTreeMap::new() },
        };
        let graph = self.graph(state, is_docker_used, &Inputs { schemas, ..Inputs::default() }, &BTreeSet::new(), reading)?;
        let failures = refused.into_iter().map(|(owner, error)| error.at(owner)).collect();
        Ok(Plan::local(document, &selected.resources, graph, engine.as_ref().map(|(_, observed)| observed), self.inputs(state)).unresolved(failures))
    }

    async fn databases(
        &self,
        state: &Snapshot,
        inputs: &SchemaInputs,
        reached: Option<&(&Docker, &Observation, Operations)>,
    ) -> (BTreeMap<Address, ResourceObservation>, Vec<(Address, DeploymentError)>) {
        let (Self { stack: Stack { project, .. }, bound, .. }, instances) = (self, self.instances());
        let read = instances.iter().filter(|instance| instance.placed == ServiceEngine::Postgres).map(async |instance| {
            let (stored, unit) = (state.services.stored(instance.name()).ok(), project.container_name(instance.name()));
            let named = instance.volume.as_ref().map(|volume| crate::containers::volumes::name(project, &state.volumes, volume));
            let replaces = |change: &Change| matches!(change, Change::Install(members) if members.iter().any(|member| member.spec.name == unit && member.reasons.contains(&Difference::IMAGE)));
            let is_compatible = reached.is_some_and(|(.., operations)| !operations.plan.steps.iter().any(|step| replaces(&step.change)));
            let is_serving = |observed: &Observation| observed.containers.iter().any(|held| name_of(held) == Some(unit.as_str()) && is_running(held));
            let server = match (reached, stored) {
                (_, None) => Reached::New,
                (None, Some(_)) => Reached::Silent("Docker does not answer"),
                (Some((docker, observed, _)), Some(stored)) if is_serving(observed) => Reached::Serving(ServiceTarget { docker, project, stored, bound: *bound }),
                (Some((_, observed, _)), _) if observed.lacks_volume(named.as_deref().unwrap_or(&unit)) => Reached::New,
                (Some(_), _) => Reached::Silent("its server does not run"),
            };
            let reviewed = Review::of(instance, instances, (inputs, state), is_compatible, |_| true, server).await;
            reviewed.unwrap_or_else(|error| Review { failures: vec![(instance.address(), error)], ..Review::default() })
        });
        let read = stream::iter(read).buffered(bound.get()).map(|Review { live, failures, .. }| (live, failures));
        let (live, failures): (Vec<_>, Vec<_>) = read.unzip().await;
        (live.into_iter().flatten().collect(), failures.into_iter().flatten().collect())
    }

    fn owns_objects(&self, Observation { containers, networks, volumes, .. }: &Observation) -> bool {
        let is_owned = |labels| self.stack.project.owns(labels);
        !containers.is_empty() || networks.iter().any(|network| is_owned(network.labels.as_ref())) || volumes.iter().any(|volume| is_owned(Some(&volume.labels)))
    }

    fn has_started(&self, state: &Snapshot) -> bool {
        let stands = |part: Address| state.record(&part).is_some_and(|record| record.current.is_some());
        self.selected.resources.containers.iter().any(|container| stands((&container.id).into())) || self.instances().iter().any(|instance| stands(instance.address().child(Segment::Runtime)))
    }
}
