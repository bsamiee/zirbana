use std::collections::BTreeMap;

use serde_json::{Value, json};
use zirbana::daemon::OUTBOX_RELAY;
use zirbana::errors::grouped;
use zirbana::literal;
use zirbana::reference::{Address, LOCAL, Segment};
use zirbana_docker::Label;
use zirbana_docker::projects::Observation;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::services::Instance;
use zirbana_provisioning::graph::{Action, Graph, Reason};

use super::{Lifetime, LocalEnvironment, guest};
use crate::DeploymentError;
use crate::application::fingerprint;
use crate::changes::{Changes, app, machine};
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

impl LocalEnvironment<'_> {
    // --- [CHANGES]

    pub(super) fn graph(&self, state: &Snapshot, is_docker_used: bool, effects: &BTreeMap<Address, Vec<Effect>>) -> Result<Graph<Address, Value>, DeploymentError> {
        let (name, resources, works) = (&literal!(Name, LOCAL), &self.resources, self.works()?);
        let is_standing = |address: &&Address| effects.get(*address).is_none_or(|held| !held.iter().any(Effect::is_changing));
        let protected = crate::changes::protected(self.document, None);
        let mut changes =
            Changes { ordered: BTreeMap::new(), standing: state.standing().filter(is_standing).cloned().collect(), state, works: &works, refusals: BTreeMap::new(), protected: &protected };
        if self.lifetime != Lifetime::Command {
            let engine = (!self.scopes().is_empty()).then(|| here(None));
            engine.iter().for_each(|engine| _ = changes.add(engine.clone(), Action::Check, []));
            changes.daemons(name, engine, &resources.daemons)?;
        }
        if self.lifetime == Lifetime::Kept {
            changes.add(here(Some(Segment::Release)), Action::Check, []);
        }
        if is_docker_used {
            let instances = resources.instances.iter().collect::<Vec<_>>();
            changes.add(here(Some(Segment::Runtime)), Action::Check, []);
            changes.services(name, &instances, &resources.containers, |_| true)?;
            let relayed = instances.into_iter().filter(|instance| self.lifetime != Lifetime::Kept && exchanges(instance, &state.contents.record)).map(Instance::address).collect::<Vec<_>>();
            if !relayed.is_empty() {
                changes.add(here(Some(Segment::Daemon(literal!(Name, OUTBOX_RELAY)))), Action::Run, relayed);
            }
        }
        if self.lifetime == Lifetime::Session && is_docker_used {
            self.apps(&mut changes)?;
        }
        let whole = |address: &Address| changes.ordered.get(address).and_then(|change| change.part_of.clone()).unwrap_or_else(|| address.clone());
        for (address, held) in grouped::<_, _, Vec<_>>(effects.iter().map(|(address, held)| (whole(address), held.iter().filter(|effect| effect.is_changing())))) {
            if let Some(change) = changes.ordered.get_mut(&address).filter(|_| !held.is_empty()) {
                (change.action, change.reason, change.work) = (Action::Update, Reason::Requested, local::work(held));
            }
        }
        Ok(changes.graph(name, |_| true, |_| None)?.0)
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

    fn apps(&self, changes: &mut Changes<'_>) -> Result<(), DeploymentError> {
        let runtime = here(Some(Segment::Runtime));
        changes.apps(&self.resources.dependencies(self.document), &self.document.apps, &local::runs(self.document)?, |()| vec![runtime.clone()], |_, _| Ok(true))?;
        for declared in &self.document.apps {
            let processes = declared.processes().map(|(name, _)| app(declared, Segment::Process(name.clone())));
            changes.add(app(declared, Segment::Release), Action::Remove, processes);
        }
        changes.add(here(Some(Segment::Release)), Action::Remove, [runtime]);
        let released = changes.all(|segments| matches!(segments, [Segment::App(_), Segment::Release]));
        changes.follow(&here(Some(Segment::Release)), released);
        Ok(())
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
