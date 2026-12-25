use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{OptionFuture, join_all};
use serde_json::{Value, json};
use zirbana::daemon::OUTBOX_RELAY;
use zirbana::errors::{Subject, grouped};
use zirbana::literal;
use zirbana::reference::{Address, LOCAL, Segment};
use zirbana_docker::Docker;
use zirbana_docker::containers::comparison::Difference;
use zirbana_docker::containers::{is_running, name_of};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::Change;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::resources::{Resources, runs};
use zirbana_provisioning::graph::{Action, Graph};

use super::{Lifetime, LocalEnvironment, guest};
use crate::DeploymentError;
use crate::changes::{self, Decisions, Goal, Live, Order, Wanted, machine};
use crate::containers::pinned;
use crate::errors::both;
use crate::host::paths::EngineHome;
use crate::inventory::supervision::Supervised;
use crate::report::Plan;
use crate::report::local::{self, Effect};
use crate::services::ServiceTarget;
use crate::services::ports::{Operations, part};
use crate::services::postgres::schemas::SchemaInputs;
use crate::services::postgres::{Reached, Review};
use crate::state::{Snapshot, sealed};
use crate::worker::exchanges;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default)]
pub(super) struct Reading {
    effects: BTreeMap<Address, Vec<Effect>>,
    live: BTreeMap<Address, Live>,
    leaving: BTreeSet<Address>,
    refusals: BTreeMap<Address, String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn here(part: Option<Segment>) -> Address { machine(&literal!(Name, LOCAL), part) }

fn order(of: &Wanted, on: &Wanted) -> Option<Order> {
    match (of.address.segments(), on.address.segments()) {
        ([Segment::Machine(_), Segment::Daemons], [Segment::Machine(_)]) | ([Segment::App(_), Segment::Artifacts], [Segment::Machine(_), Segment::Runtime]) => Some(Order::Needs),
        ([Segment::App(app), Segment::Release], [Segment::App(held), Segment::Process(_)]) if app == held => Some(Order::Needs),
        ([Segment::Machine(_), Segment::Release], [Segment::Machine(_), Segment::Runtime]) if of.is_leaving() => Some(Order::Needs),
        ([Segment::Machine(_), Segment::Release], [Segment::App(_), Segment::Release]) => Some(Order::After),
        _ => None,
    }
}

impl LocalEnvironment<'_> {
    // --- [CHANGES]

    pub(super) fn graph(&self, state: &Snapshot, is_docker_used: bool, Reading { effects, live, leaving, refusals }: Reading) -> Result<Graph<Address, Value>, DeploymentError> {
        let (name, resources, record) = (&literal!(Name, LOCAL), &self.resources, &state.services);
        let works = self.works(state)?;
        let instances = resources.instances.iter().filter(|_| is_docker_used).collect::<Vec<_>>();
        let engine = (!self.scopes().is_empty()).then(|| Wanted::step(here(None), Action::Check));
        let left = leaving.into_iter().map(|address| Wanted { part_of: Some(here(Some(Segment::Daemons))), ..Wanted::new(address, Goal::Withdrawn, Value::Null) });
        let supervised = if self.lifetime == Lifetime::Command { Vec::new() } else { engine.into_iter().chain(changes::daemons(name, &resources.daemons)?).chain(left).collect() };
        let kept = (self.lifetime == Lifetime::Kept).then(|| Wanted::step(here(Some(Segment::Release)), Action::Check));
        let served = if is_docker_used { changes::services(name, &instances, &resources.containers, record, &|_: &Address| true)? } else { Vec::new() };
        let runtime = is_docker_used.then(|| Wanted::step(here(Some(Segment::Runtime)), Action::Check));
        let relayed = instances.iter().filter(|instance| self.lifetime != Lifetime::Kept && exchanges(instance, record)).map(|instance| instance.address()).collect::<BTreeSet<_>>();
        let relay = (!relayed.is_empty()).then(|| Wanted::step(here(Some(Segment::Daemon(literal!(Name, OUTBOX_RELAY)))), Action::Run).needing(relayed));
        let apps = if self.lifetime == Lifetime::Session && is_docker_used { self.apps()? } else { Vec::new() };
        let wanted = supervised.into_iter().chain(kept).chain(served).chain(runtime).chain(relay).chain(apps);
        let standing = state.standing().filter(|address| !effects.contains_key(*address)).cloned().collect();
        let decisions = Decisions { state, standing, works: &works, live: &live, protected: changes::protected(self.document, None), refusals, .. };
        let graph = decisions.graph(name, wanted, order, |_| false, |_| None)?;
        let wholes = graph.iter().filter_map(|change| Some((change.address.clone(), change.part_of.clone()?))).collect::<BTreeMap<_, _>>();
        let effects = grouped::<_, _, Vec<_>>(effects.into_iter().map(|(address, held)| (wholes.get(&address).cloned().unwrap_or(address), held)));
        let stated = graph.into_iter().map(|change| match effects.get(&change.address) {
            Some(held) => local::stated(change, held),
            None => change,
        });
        Ok(Graph::new(stated, [])?)
    }

    fn works(&self, state: &Snapshot) -> Result<BTreeMap<Address, Value>, DeploymentError> {
        let (Self { document, resources, .. }, key) = (self, state.key().unwrap_or_else(Snapshot::fresh_key));
        let runtimes = resources.instances.iter().map(|instance| {
            let settings = (instance.placed == ServiceEngine::Postgres).then_some(&document.local.postgres);
            Ok((instance.address().child(Segment::Runtime), json!({ "image": pinned(instance.placed.image()).reference, "settings": settings })))
        });
        let environments = resources.containers.iter().map(|container| ((&container.id).into(), sealed(&key, &container.env)));
        let environments = environments.chain(resources.daemons.iter().map(|daemon| ((&daemon.id).into(), sealed(&key, &daemon.env))));
        runtimes.chain(environments.map(|(address, environment)| Ok((address, json!({ "environment": environment? }))))).collect()
    }

    fn apps(&self) -> Result<Vec<Wanted>, DeploymentError> {
        let wanted = changes::apps(&self.resources.dependencies(self.document), &self.document.apps, &runs(&self.document.apps).collect::<Vec<_>>(), |_| true)?;
        let released = self.document.apps.iter().map(|app| Address::from(&app.id).child(Segment::Release)).chain([here(Some(Segment::Release))]);
        Ok(wanted.into_iter().chain(released.map(|address| Wanted::step(address, Action::Remove))).collect())
    }

    // --- [REPORTS]

    pub(super) async fn planned(&self, state: &Snapshot, withholds: bool) -> Result<Plan, DeploymentError> {
        let Self { document, host, project, resources, bound, .. } = self;
        let observing = async {
            let (runtime, engine) = tokio::join!(self.runtime(), guest::observe(EngineHome::User(&host.home)));
            let (runtime, engine) = both(runtime, engine)?;
            let (engine, missing) = engine.either(|reached| (Some(reached), Vec::new()), |missing| (None, missing));
            let foreign = engine.as_ref().zip(state.checkout.as_ref()).and_then(|((_, daemon), checkout)| checkout.require(daemon.info.id.as_deref()).err());
            let engine = match foreign {
                None => Ok(engine),
                Some(_) if !self.needs_docker() => Ok(None),
                Some(foreign) => Err(foreign),
            }?;
            let observed = OptionFuture::from(engine.as_ref().map(|(docker, _)| docker.observe_project(project, *bound))).await.transpose()?;
            Ok::<_, DeploymentError>((runtime, engine.zip(observed), missing))
        };
        let (planned, reached, inputs) = tokio::join!(self.supervision(state), Box::pin(observing), self.schemas());
        let ((install, Supervised { live: daemons, leaving, failures: overridden, .. }), (runtime, engine, missing)) = both(planned, reached)?;
        let is_docker_used = self.needs_docker() || !runtime.is_empty() || engine.as_ref().is_some_and(|(_, observed)| self.owns_objects(observed));
        let is_unseen = withholds && engine.is_none() && runtime.is_empty() && self.has_started(state);
        let unseen = is_unseen.then(|| (here(Some(Segment::Runtime)), DeploymentError::Unresolved("Docker containers")));
        let (services, unresolved) = self.resolved(&inputs.0);
        let installed = install.iter().flat_map(local::installed).map(|effect| (here(None), effect));
        let runtime = runtime.into_iter().chain(local::engine(&missing).filter(|_| self.needs_docker()));
        let prepared = installed.chain(runtime.map(|effect| (here(Some(Segment::Runtime)), effect)));
        let (contained, unplanned, (databases, unanswered)) = match engine.as_ref().filter(|_| is_docker_used) {
            None => (Vec::new(), Vec::new(), self.databases(state, &inputs.0, None).await),
            Some(((docker, daemon), observed)) => {
                let (mut seen, disposable) = (Snapshot::clone(state), self.disposable(docker, observed.clone(), state).await?);
                seen.forget_gone(observed, |point| point.machine.is_none());
                let (_, _, operations) = self.operations(&services, docker, daemon, disposable, (seen.services, &seen.volumes, None), &services.reserved_ports()).await?;
                let read = self.databases(state, &inputs.0, Some((docker, observed, &operations))).await;
                let effects = operations.plan.steps.iter().flat_map(|step| {
                    let owner = operations.units.get(step.change.resources().first().name()).map_or_else(|| here(Some(Segment::Services)), part);
                    Effect::of(&step.change).into_iter().map(move |effect| (owner.clone(), effect))
                });
                (effects.collect(), operations.unread, read)
            }
        };
        let overridden = overridden.into_iter().map(|failure| match failure {
            DeploymentError::At { subject: Subject::Declared(daemon), source } => (daemon, *source),
            failure => (here(Some(Segment::Daemons)), failure),
        });
        let refused = inputs.1.into_iter().chain(unresolved).chain(unplanned).chain(unanswered).chain(overridden).chain(unseen).collect::<Vec<_>>();
        let reasons = grouped::<_, _, Vec<_>>(refused.iter().map(|(owner, error)| (owner.clone(), [Report::new(error).to_string()])));
        let reasons = reasons.into_iter().map(|(owner, reasons)| (owner, reasons.join("\n"))).collect::<BTreeMap<_, _>>();
        let unread = reasons.iter().map(|(owner, reason)| (owner.clone(), Live::unread(reason)));
        let declared = resources.dependencies(document);
        let reading = Reading {
            effects: grouped(prepared.chain(contained).map(|(address, effect)| (address, [effect]))),
            live: databases.into_iter().chain(daemons).chain(unread).collect(),
            leaving: leaving.into_iter().filter(|address| !declared.declares(address)).collect(),
            refusals: if withholds { reasons } else { BTreeMap::new() },
        };
        let graph = self.graph(state, is_docker_used, reading)?;
        let failures = refused.into_iter().map(|(owner, error)| error.at(owner)).collect();
        Ok(Plan::local(document, resources, graph, engine.as_ref().map(|(_, observed)| observed)).unresolved(failures))
    }

    async fn runtime(&self) -> Result<Vec<Effect>, DeploymentError> {
        let Self { document, host, .. } = self;
        let guest = async {
            let needed = guest::needed(document, host, self.needs_docker()).await?;
            let restarted = guest::restarted(EngineHome::User(&host.home), needed.change.as_ref()).await?;
            Ok::<_, DeploymentError>(local::guest(&needed, &restarted))
        };
        let (guest, agent) = tokio::join!(guest, guest::agent(document, host, self.needs_docker()));
        let (guest, agent) = both(guest, agent)?;
        Ok(guest.into_iter().chain(local::supervised("daemon", &agent)).collect())
    }

    async fn databases(&self, state: &Snapshot, inputs: &SchemaInputs, reached: Option<(&Docker, &Observation, &Operations)>) -> (BTreeMap<Address, Live>, Vec<(Address, DeploymentError)>) {
        let Self { resources, project, bound, .. } = self;
        let read = resources.instances.iter().filter(|instance| instance.placed == ServiceEngine::Postgres).map(async |instance| {
            let (stored, unit) = (state.services.stored(instance.name()).ok(), project.container_name(instance.name()));
            let replaces = |change: &Change| matches!(change, Change::Install(members) if members.iter().any(|member| member.spec.name == unit && member.reasons.contains(&Difference::IMAGE)));
            let is_compatible = reached.is_some_and(|(.., operations)| !operations.plan.steps.iter().any(|step| replaces(&step.change)));
            let is_serving = |observed: &Observation| observed.containers.iter().any(|held| name_of(held) == Some(unit.as_str()) && is_running(held));
            let server = match (reached, stored) {
                (_, None) => Reached::New,
                (None, Some(_)) => Reached::Silent("Docker does not answer"),
                (Some((docker, observed, _)), Some(stored)) if is_serving(observed) => Reached::Serving(ServiceTarget { docker, project, stored, bound: *bound }),
                (Some((_, observed, _)), _) if observed.lacks_volume(&unit) => Reached::New,
                (Some(_), _) => Reached::Silent("its server does not run"),
            };
            let reviewed = Review::of(instance, (inputs, state), is_compatible, |_| true, server).await;
            reviewed.unwrap_or_else(|error| Review { failures: vec![(instance.address(), error)], ..Review::default() })
        });
        let read = join_all(read).await.into_iter().map(|Review { live, failures, .. }| (live, failures));
        let (live, failures): (Vec<_>, Vec<_>) = read.unzip();
        (live.into_iter().flatten().collect(), failures.into_iter().flatten().collect())
    }

    fn owns_objects(&self, Observation { containers, networks, volumes, .. }: &Observation) -> bool {
        let is_owned = |labels| self.project.owns(labels);
        !containers.is_empty() || networks.iter().any(|network| is_owned(network.labels.as_ref())) || volumes.iter().any(|volume| is_owned(Some(&volume.labels)))
    }

    fn has_started(&self, state: &Snapshot) -> bool {
        let Self { resources: Resources { containers, instances, .. }, .. } = self;
        let stands = |part: Address| state.record(&part).is_some_and(|record| record.standing.is_some());
        containers.iter().any(|container| stands((&container.id).into())) || instances.iter().any(|instance| stands(instance.address().child(Segment::Runtime)))
    }
}
