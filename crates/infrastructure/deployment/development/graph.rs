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
use crate::changes::{self, Decisions, Order, Wanted, machine};
use crate::containers::pinned;
use crate::errors::both;
use crate::host::paths::EngineHome;
use crate::machines::daemons::service_prefix;
use crate::ownership::labelled;
use crate::report::Plan;
use crate::report::local::{self, Effect};
use crate::services::ports::part;
use crate::state::Snapshot;
use crate::worker::exchanges;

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

    pub(super) fn graph(&self, state: &Snapshot, is_docker_used: bool, effects: &BTreeMap<Address, Vec<Effect>>) -> Result<Graph<Address, Value>, DeploymentError> {
        let (name, resources, works, record) = (&literal!(Name, LOCAL), &self.resources, self.works()?, &state.contents.record);
        let instances = resources.instances.iter().filter(|_| is_docker_used).collect::<Vec<_>>();
        let engine = (!self.scopes().is_empty()).then(|| Wanted::step(here(None), Action::Check));
        let supervised = if self.lifetime == Lifetime::Command { Vec::new() } else { engine.into_iter().chain(changes::daemons(name, &resources.daemons)?).collect() };
        let kept = (self.lifetime == Lifetime::Kept).then(|| Wanted::step(here(Some(Segment::Release)), Action::Check));
        let served = if is_docker_used { changes::services(name, &instances, &resources.containers, record, &|_: &Address| true)? } else { Vec::new() };
        let runtime = is_docker_used.then(|| Wanted::step(here(Some(Segment::Runtime)), Action::Check));
        let relayed = instances.iter().filter(|instance| self.lifetime != Lifetime::Kept && exchanges(instance, record)).map(|instance| instance.address()).collect::<BTreeSet<_>>();
        let relay = (!relayed.is_empty()).then(|| Wanted::step(here(Some(Segment::Daemon(literal!(Name, OUTBOX_RELAY)))), Action::Run).needing(relayed));
        let apps = if self.lifetime == Lifetime::Session && is_docker_used { self.apps()? } else { Vec::new() };
        let wanted = supervised.into_iter().chain(kept).chain(served).chain(runtime).chain(relay).chain(apps);
        let standing = state.standing().filter(|address| !effects.contains_key(*address)).cloned().collect();
        let decisions = Decisions { state, standing, works: &works, protected: changes::protected(self.document, None), .. };
        let graph = decisions.graph(name, wanted, order, |_| false, |_| None)?;
        let wholes = graph.iter().filter_map(|change| Some((change.address.clone(), change.part_of.clone()?))).collect::<BTreeMap<_, _>>();
        let effects = grouped::<_, _, Vec<_>>(effects.iter().map(|(address, held)| (wholes.get(address).unwrap_or(address), held.iter().cloned())));
        let stated = graph.into_iter().map(|change| match effects.get(&change.address) {
            Some(held) => local::stated(change, held),
            None => change,
        });
        Graph::new(stated, []).map_err(|invalid| DeploymentError::Reported(invalid.to_string()))
    }

    fn works(&self) -> Result<BTreeMap<Address, Value>, DeploymentError> {
        let Self { document, resources, .. } = self;
        let runtimes = resources.instances.iter().map(|instance| {
            let settings = (instance.placed == ServiceEngine::Postgres).then_some(&document.local.postgres);
            Ok((instance.address().child(Segment::Runtime), json!({ "image": pinned(instance.placed.image()).reference, "settings": settings })))
        });
        let environments = resources.containers.iter().map(|container| ((&container.id).into(), fingerprint(&container.env)));
        let environments = environments.chain(resources.daemons.iter().map(|daemon| ((&daemon.id).into(), fingerprint(&daemon.env))));
        runtimes.chain(environments.map(|(address, environment)| Ok((address, json!({ "environment": environment? }))))).collect()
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
            let engine = guest::observe(home).await?;
            let observed = match &engine {
                Some((docker, _)) => Some(docker.observe_project(project, *bound).await?),
                None => None,
            };
            Ok::<_, DeploymentError>((local::guest(&needed, &restarted).into_iter().chain(local::supervised("daemon", &agent).map(|(_, effect)| effect)).collect::<Vec<_>>(), engine.zip(observed)))
        };
        let (planned, reached, inputs) = tokio::join!(self.supervision(state), Box::pin(observing), self.schemas());
        let ((install, supervision), (runtime, engine)) = both(planned, reached)?;
        let is_docker_used = self.needs_docker() || !runtime.is_empty() || engine.as_ref().is_some_and(|(_, observed)| self.owns_objects(observed));
        let (services, unresolved) = self.resolved(&inputs.0);
        let prefix = service_prefix(project);
        let supervised = local::supervised("daemon", &supervision).map(|(name, effect)| {
            let declared = self.resources.daemons.iter().find(|declared| name.strip_prefix(&prefix) == Some(declared.id.name().as_ref()));
            (declared.map_or_else(|| here(Some(Segment::Daemons)), |declared| (&declared.id).into()), effect)
        });
        let installed = install.iter().flat_map(local::installed).map(|effect| (here(None), effect));
        let prepared = installed.chain(runtime.into_iter().map(|effect| (here(Some(Segment::Runtime)), effect))).chain(supervised);
        let (contained, unread) = match engine.as_ref().filter(|_| is_docker_used) {
            None => (Vec::new(), Vec::new()),
            Some(((docker, daemon), observed)) => {
                let (record, disposable) = (state.contents.record.clone(), self.disposable(observed.clone(), state));
                let (_, _, operations) = self.operations(&services, docker, daemon, disposable, record, &services.reserved_ports()).await?;
                let owner = |name: &str| operations.units.get(name).map_or_else(|| here(Some(Segment::Services)), part);
                let effects = operations.plan.steps.iter().filter_map(|step| Some((owner(step.change.resources().first().name()), Effect::of(&step.change)?)));
                (effects.collect(), operations.unread)
            }
        };
        let effects = grouped(prepared.chain(contained).map(|(address, effect)| (address, [effect])));
        let graph = self.graph(state, is_docker_used, &effects)?;
        let refused = inputs.1.into_iter().chain(unresolved).chain(unread).collect();
        Ok((refused, Plan::local(document, &self.resources, graph, engine.as_ref().map(|(_, observed)| observed))?))
    }

    fn owns_objects(&self, observed: &Observation) -> bool {
        let networks = observed.networks.iter().map(|network| network.labels.as_ref());
        let mut labels = networks.chain(observed.volumes.iter().map(|volume| Some(&volume.labels)));
        !observed.containers.is_empty() || labels.any(|labels| labelled(labels, Label::Project) == Some(self.project.name.as_str()))
    }
}
