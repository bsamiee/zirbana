use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use zirbana::daemon::OUTBOX_RELAY;
use zirbana::errors::grouped;
use zirbana::literal;
use zirbana::reference::{Address, LOCAL, Segment};
use zirbana_docker::Label;
use zirbana_docker::projects::Observation;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_provisioning::graph::{Action, Graph};

use super::{Lifetime, LocalEnvironment, guest};
use crate::DeploymentError;
use crate::application::fingerprint;
use crate::changes::{self, Decisions, Goal, Order, Wanted, machine};
use crate::containers::pinned;
use crate::errors::both;
use crate::host::paths::{EngineHome, LIMA_INSTANCE};
use crate::machines::daemons::service_prefix;
use crate::ownership::labelled;
use crate::report::Plan;
use crate::report::local::{self, Effect, Resource};
use crate::services::ports::{Operations, part};
use crate::state::Snapshot;
use crate::worker::exchanges;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn here(part: Option<Segment>) -> Address { machine(&literal!(Name, LOCAL), part) }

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

    pub(super) fn graph(&self, state: &Snapshot, is_docker_used: bool, effects: &BTreeMap<Address, Vec<Effect>>) -> Result<Graph<Address, Value>, DeploymentError> {
        let (name, resources, works, record) = (&literal!(Name, LOCAL), &self.resources, self.works()?, &state.contents.record);
        let instances = resources.instances.iter().filter(|_| is_docker_used).collect::<Vec<_>>();
        let engine = (!self.scopes().is_empty()).then(|| Wanted::step(here(None), Action::Check));
        let supervised = if self.lifetime == Lifetime::Command { Vec::new() } else { engine.into_iter().chain(changes::daemons(name, &resources.daemons)?).collect() };
        let kept = (self.lifetime == Lifetime::Kept).then(|| Wanted::step(here(Some(Segment::Release)), Action::Check));
        let served = if is_docker_used { changes::services(name, &instances, &resources.containers, (record, &|_: &Address| true))? } else { Vec::new() };
        let runtime = is_docker_used.then(|| Wanted::step(here(Some(Segment::Runtime)), Action::Check));
        let relayed = instances.iter().filter(|instance| self.lifetime != Lifetime::Kept && exchanges(instance, record)).map(|instance| instance.address()).collect::<BTreeSet<_>>();
        let relay = (!relayed.is_empty()).then(|| Wanted::step(here(Some(Segment::Daemon(literal!(Name, OUTBOX_RELAY)))), Action::Run).needing(relayed));
        let apps = if self.lifetime == Lifetime::Session && is_docker_used { self.apps()? } else { Vec::new() };
        let wanted = supervised.into_iter().chain(kept).chain(served).chain(runtime).chain(relay).chain(apps).collect::<Vec<_>>();
        let whole = |address: &Address| wanted.iter().find(|wanted| wanted.address == *address).and_then(|wanted| wanted.part_of.clone()).unwrap_or_else(|| address.clone());
        let effects = grouped::<_, _, Vec<_>>(effects.iter().map(|(address, held)| (whole(address), held.iter().filter(|effect| effect.is_changing()))));
        let observed = |stated: Wanted| match effects.get(&stated.address).filter(|held| !held.is_empty()) {
            Some(held) => Wanted { goal: Goal::Step(Action::Update), work: local::work(held.iter().copied()), ..stated },
            None => stated,
        };
        let is_standing = |address: &&Address| effects.get(*address).is_none_or(Vec::is_empty);
        let decisions = Decisions { state, standing: state.standing().filter(is_standing).cloned().collect(), works: &works, protected: changes::protected(self.document, None), .. };
        decisions.graph(name, wanted.clone().into_iter().map(observed), order, |_| false, |_| None)
    }

    fn works(&self) -> Result<BTreeMap<Address, Value>, DeploymentError> {
        let Self { document, resources, .. } = self;
        let runtimes = resources.instances.iter().map(|instance| {
            let settings = (instance.placed == ServiceEngine::Postgres).then_some(&document.local.postgres);
            Ok((instance.address().child(Segment::Runtime), json!({ "image": pinned(instance.placed.image()).reference, "settings": settings })))
        });
        let containers = resources.containers.iter().map(|container| Ok(((&container.id).into(), json!({ "environment": fingerprint(&container.env)? }))));
        let daemons = resources.daemons.iter().map(|daemon| Ok(((&daemon.id).into(), json!({ "environment": fingerprint(&daemon.env)? }))));
        runtimes.chain(containers).chain(daemons).collect()
    }

    fn apps(&self) -> Result<Vec<Wanted>, DeploymentError> {
        let wanted = changes::apps(&self.resources.dependencies(self.document), &self.document.apps, &local::runs(self.document)?, |_| Ok(true))?;
        let released = self.document.apps.iter().map(|app| Address::from(&app.id).child(Segment::Release)).chain([here(Some(Segment::Release))]);
        Ok(wanted.into_iter().chain(released.map(|address| Wanted::step(address, Action::Remove))).collect())
    }

    // --- [REPORTS]

    pub(super) async fn planned(&self, state: &Snapshot) -> Result<(Vec<(Address, DeploymentError)>, Plan), DeploymentError> {
        let Self { document, host, project, bound, .. } = self;
        let home = EngineHome::User(&host.home);
        let observing = async {
            let needed = guest::needed(document, host, self.needs_docker()).await?;
            let restarted = guest::restarted(home, needed.change.as_ref()).await?;
            let agent = guest::agent(host, document.local.docker.start).await?;
            let engine = match guest::observe(home).await? {
                Some((docker, daemon)) => {
                    let observed = docker.observe_project(project, *bound).await?;
                    Some((docker, daemon, observed))
                }
                None => None,
            };
            Ok::<_, DeploymentError>((needed, restarted, agent, engine))
        };
        let (planned, reached, inputs) = tokio::join!(self.supervision(state), Box::pin(observing), self.schemas());
        let ((install, supervision), (needed, restarted, agent, engine)) = both(planned, reached)?;
        let runtime = local::guest(LIMA_INSTANCE, &needed, &restarted).into_iter().chain(local::supervised(Resource::Daemon, &agent)).collect::<Vec<_>>();
        let is_docker_used = self.needs_docker() || runtime.iter().any(Effect::is_changing) || engine.as_ref().is_some_and(|(.., observed)| self.owns_objects(observed));
        let (services, unresolved) = self.resolved(&inputs.0);
        let mut refused = inputs.1.into_iter().chain(unresolved).collect::<Vec<_>>();
        let prefix = service_prefix(project);
        let supervised = local::supervised(Resource::Daemon, &supervision).into_iter().map(|effect| {
            let declared = self.resources.daemons.iter().find(|declared| effect.name.strip_prefix(&prefix) == Some(declared.id.name().as_ref()));
            (declared.map_or_else(|| here(Some(Segment::Daemons)), |declared| (&declared.id).into()), vec![effect])
        });
        let prepared = [(here(None), install.iter().flat_map(local::installed).collect()), (here(Some(Segment::Runtime)), runtime)];
        let mut effects = prepared.into_iter().chain(supervised).collect::<Vec<_>>();
        if let Some((docker, daemon, observed)) = engine.as_ref().filter(|_| is_docker_used) {
            let record = state.contents.record.clone();
            let (_, _, Operations { plan, units, unread, .. }) = self.operations(&services, (docker, daemon), self.disposable(observed.clone(), state), record, &services.reserved_ports()).await?;
            refused.extend(unread);
            let owner = |name: &str| units.get(name).map_or_else(|| here(Some(Segment::Services)), part);
            effects.extend(plan.steps.iter().map(|step| (owner(step.change.resources().first().name()), vec![Effect::from(&step.change)])));
        }
        let graph = self.graph(state, is_docker_used, &grouped(effects))?;
        Ok((refused, Plan::local(document, &self.resources, graph, engine.as_ref().map(|(.., observed)| observed))?))
    }

    fn owns_objects(&self, observed: &Observation) -> bool {
        let networks = observed.networks.iter().map(|network| network.labels.as_ref());
        let mut labels = networks.chain(observed.volumes.iter().map(|volume| Some(&volume.labels)));
        !observed.containers.is_empty() || labels.any(|labels| labelled(labels, Label::Project) == Some(self.project.name.as_str()))
    }
}
