use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use serde_json::{Value, json};
use zirbana::app::process::Trigger;
use zirbana::daemon::OUTBOX_RELAY;
use zirbana::errors::{Subject, grouped};
use zirbana::literal;
use zirbana::reference::{Address, LOCAL, Segment};
use zirbana_docker::containers::{is_running, name_of};
use zirbana_docker::{Docker, containers::comparison::Difference};
use zirbana_docker::{projects::Observation, projects::plan::Change};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::dependencies::Dependencies;
use zirbana_placement::resources::{Resources, runs};
use zirbana_placement::services::Instance;
use zirbana_provisioning::graph::{Action, Graph};

use super::guest::{self, Guest};
use super::{Lifetime, LocalEnvironment};
use crate::DeploymentError;
use crate::changes::{self, DesiredAction, DesiredChange, Order, Reconciliation, ResourceObservation, machine_address};
use crate::report::local::{self, Effect};
use crate::services::ServiceTarget;
use crate::services::ports::{Operations, part};
use crate::services::postgres::schemas::SchemaInputs;
use crate::services::postgres::{Reached, Review};
use crate::state::Snapshot;
use crate::values::Values;
use crate::worker::uses_messaging;
use crate::{containers::pinned, errors::both, host::paths::EngineHome, inventory::supervision::Supervised, report::Plan};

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

fn order(of: &DesiredChange, on: &DesiredChange) -> Option<Order> {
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
        let dependencies = resources.dependencies(self.document);
        let specifications = self.specifications(state)?;
        let supervised = (self.lifetime != Lifetime::Command)
            .then(|| {
                let engine = (!self.scopes().is_empty()).then(|| DesiredChange::step(here(None), Action::Check));
                let left = leaving.into_iter().map(|address| DesiredChange { part_of: Some(here(Some(Segment::Daemons))), ..DesiredChange::new(address, DesiredAction::Withdrawn, Value::Null) });
                changes::daemons(name, &resources.daemons, &dependencies).map(|daemons| engine.into_iter().chain(daemons).chain(left))
            })
            .transpose()?;
        let kept = (self.lifetime == Lifetime::Kept).then(|| DesiredChange::step(here(Some(Segment::Release)), Action::Check));
        let served = is_docker_used.then(|| changes::services(name, &resources.instances.iter().collect::<Vec<_>>(), &resources.containers, &dependencies, record, &|_| true)).transpose()?;
        let runtime = is_docker_used.then(|| DesiredChange::step(here(Some(Segment::Runtime)), Action::Check));
        let relayed = resources.instances.iter().filter(|instance| self.lifetime != Lifetime::Kept && uses_messaging(instance, record)).map(Instance::address).collect::<BTreeSet<_>>();
        let relay = (!relayed.is_empty()).then(|| DesiredChange::step(here(Some(Segment::Daemon(literal!(Name, OUTBOX_RELAY)))), Action::Run).needing(relayed));
        let apps = (self.lifetime == Lifetime::Session && is_docker_used).then(|| self.app_changes(&dependencies)).transpose()?;
        let volumes = resources.volumes.iter().map(|volume| crate::volumes::change(volume, here(Some(Segment::Runtime)))).collect::<Result<Vec<_>, _>>()?;
        let wanted = supervised.into_iter().flatten().chain(kept).chain(served.into_iter().flatten()).chain(runtime).chain(relay).chain(apps.into_iter().flatten()).chain(volumes).collect::<Vec<_>>();
        let standing = state.standing().filter(|address| !effects.contains_key(*address)).cloned().collect();
        let decisions = Reconciliation { state, standing, specifications: &specifications, live: &live, protected: changes::protected(self.document, None), refusals, .. };
        let wholes = wanted.iter().filter_map(|change| Some((&change.address, change.part_of.as_ref()?))).collect::<BTreeMap<_, _>>();
        let effects = grouped::<_, _, Vec<_>>(effects.into_iter().map(|(address, held)| (wholes.get(&address).copied().cloned().unwrap_or(address), held)));
        decisions.graph(
            name,
            wanted,
            order,
            |_| false,
            |_| None,
            |change| match effects.get(&change.address) {
                Some(held) => local::stated(change, held),
                None => change,
            },
        )
    }

    fn specifications(&self, state: &Snapshot) -> Result<BTreeMap<Address, Value>, DeploymentError> {
        let (Self { document, resources, .. }, key) = (self, state.key().unwrap_or_else(Snapshot::fresh_key));
        let runtimes = resources.instances.iter().map(|instance| {
            let settings = match instance.placed {
                ServiceEngine::Postgres => instance.startup(&document.local.postgres),
                _ => instance.settings.clone(),
            };
            Ok((instance.address().child(Segment::Runtime), json!({ "image": pinned(instance.placed.image()).reference, "settings": settings })))
        });
        let values = Values { document, environment: None, secrets: &self.held.names };
        let containers = resources.containers.iter().map(|container| {
            let address = Address::from(&container.id);
            values.specification(&address, &key, &container.env).map(|env| (address, env))
        });
        let daemons = resources.daemons.iter().map(|daemon| {
            let address = Address::from(&daemon.id);
            values.specification(&address, &key, &daemon.env).map(|env| (address, env))
        });
        let apps = self.apps().iter().flat_map(|app| app.processes().map(move |(name, process)| (app, name, process)));
        let apps = apps.filter(|(_, _, process)| !matches!(process.run, Trigger::Seed(_))).map(|(app, name, process)| {
            let address = Address::from(&app.id).child(Segment::Process(name.clone()));
            values.specification(&address, &key, app.environment(Some(process))).map(|env| (address, env))
        });
        runtimes.chain(containers).chain(daemons).chain(apps).collect::<Result<_, _>>().map_err(DeploymentError::from)
    }

    fn app_changes(&self, dependencies: &Dependencies) -> Result<Vec<DesiredChange>, DeploymentError> {
        let apps = self.apps();
        let wanted = changes::apps(dependencies, apps, &runs(apps).collect::<Vec<_>>(), |_| true)?;
        let released = apps.iter().map(|app| Address::from(&app.id).child(Segment::Release)).chain([here(Some(Segment::Release))]);
        Ok(wanted.into_iter().chain(released.map(|address| DesiredChange::step(address, Action::Remove))).collect())
    }

    // --- [REPORTS]

    pub(super) async fn planned(&self, state: &Snapshot, withholds: bool) -> Result<Plan, DeploymentError> {
        let Self { document, host, project, resources, bound, .. } = self;
        let observing = async {
            let guest = self.guest().await?;
            let effects = OptionFuture::from(guest.as_ref().map(Guest::effects));
            let (runtime, engine) = tokio::join!(effects, guest::observe(EngineHome::User(&host.home)));
            let (runtime, (engine, missing)) = both(runtime.unwrap_or_else(|| Ok(Vec::new())), engine)?;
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
        let operating = engine.as_ref().filter(|_| is_docker_used).map(async |((docker, daemon), observed)| {
            let mut found = state.clone();
            found.forget_gone(observed, |_| true);
            let owner = self.owner(docker, daemon)?;
            let (_, _, operations) = self.operations(&services, (docker, daemon, owner.as_ref()), observed.clone(), &found, None, &services.reserved_ports()).await?;
            Ok::<_, DeploymentError>((docker, observed, operations))
        });
        let operating = OptionFuture::from(operating).await.transpose()?;
        let (databases, unanswered) = self.databases(state, &inputs.0, operating.as_ref()).await;
        let lost = engine
            .as_ref()
            .into_iter()
            .flat_map(|(_, observed)| state.volumes.lost(observed, None))
            .filter(|(replica, _)| resources.volumes.iter().any(|volume| Address::from(&volume.id) == replica.owner));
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
        let refused = inputs.1.into_iter().chain(unresolved).chain(unplanned).chain(unanswered).chain(overridden).chain(unseen).chain(lost).collect::<Vec<_>>();
        let reasons = grouped::<_, _, Vec<_>>(refused.iter().map(|(owner, error)| (owner.clone(), [Report::new(error).to_string()])));
        let reasons = reasons.into_iter().map(|(owner, reasons)| (owner, reasons.join("\n"))).collect::<BTreeMap<_, _>>();
        let unread = reasons.iter().map(|(owner, reason)| (owner.clone(), ResourceObservation::unread(reason)));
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

    async fn databases(
        &self,
        state: &Snapshot,
        inputs: &SchemaInputs,
        reached: Option<&(&Docker, &Observation, Operations)>,
    ) -> (BTreeMap<Address, ResourceObservation>, Vec<(Address, DeploymentError)>) {
        let Self { resources, project, bound, .. } = self;
        let read = resources.instances.iter().filter(|instance| instance.placed == ServiceEngine::Postgres).map(async |instance| {
            let (stored, unit) = (state.services.stored(instance.name()).ok(), project.container_name(instance.name()));
            let named = instance.volume.as_ref().map(|volume| crate::volumes::name(project, &state.volumes, volume));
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
            let reviewed = Review::of(instance, &resources.instances, (inputs, state), is_compatible, |_| true, server).await;
            reviewed.unwrap_or_else(|error| Review { failures: vec![(instance.address(), error)], ..Review::default() })
        });
        let read = stream::iter(read).buffered(bound.get()).map(|Review { live, failures, .. }| (live, failures));
        let (live, failures): (Vec<_>, Vec<_>) = read.unzip().await;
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
