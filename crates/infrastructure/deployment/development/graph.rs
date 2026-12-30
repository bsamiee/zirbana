use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::nev;
use zirbana::app::process::Trigger;
use zirbana::daemon::HostDuty;
use zirbana::errors::{Subject, grouped};
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Address, Kind, LOCAL, ProcessReference, Producer, Segment};
use zirbana_docker::{Docker, containers::comparison::Difference};
use zirbana_docker::{projects::Observation, projects::plan::Change};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::dependencies::Dependencies;
use zirbana_placement::resources::Resources;
use zirbana_placement::services::Instance;
use zirbana_provisioning::graph::{Action, Graph, Wait};
use zirbana_provisioning::history::History;

use super::checkouts::Stack;
use super::environment::{Inputs, LocalEnvironment, runs};
use crate::changes::observation::{ObservedState, ResourceObservation};
use crate::changes::{self, DesiredAction, DesiredChange, Reconciliation, machine_address};
use crate::definition::values::{Reader, Suppliers};
use crate::errors::both;
use crate::host::Run;
use crate::host::docker::LocalEngine;
use crate::host::paths::EngineHome;
use crate::operator::Operator;
use crate::plan::inventory::supervision::Supervised;
use crate::plan::report::Plan;
use crate::plan::report::local::{self, Effect};
use crate::plan::{resources, values};
use crate::services::ServiceTarget;
use crate::services::ports::{Operations, part};
use crate::services::postgres::queues::exchange::{MessageExchange, uses_messaging};
use crate::services::postgres::schemas::SchemaInputs;
use crate::services::postgres::{Reached, Review};
use crate::state::Snapshot;
use crate::state::release::BuildInputs;
use crate::state::volumes::VolumeEntry;
use crate::state::work::servers::Server;
use crate::state::work::sessions::Parts;
use crate::state::work::workloads::{Artifacts, Process};
use crate::state::work::{Infrastructure, Work};
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default)]
pub(super) struct Reading {
    effects: BTreeMap<Address, Vec<Effect>>,
    observations: BTreeMap<Address, ResourceObservation>,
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

fn ordered(change: &DesiredChange, declared: &BTreeMap<Address, DesiredChange>) -> DesiredChange {
    let parts = |app: &Segment, is_needed: fn(&Segment) -> bool| {
        let parts = declared.keys().filter(|address| matches!(address.segments(), [owner, part] if owner == app && is_needed(part)));
        parts.cloned().collect::<Vec<_>>()
    };
    let needs = match change.address.segments() {
        [Segment::Machine(_), Segment::Daemons] => vec![here(None)],
        [app @ Segment::App(_), Segment::Release] => parts(app, |part| matches!(part, Segment::Process(_))),
        [app @ Segment::App(_), Segment::Process(_)] => parts(app, |part| matches!(part, Segment::Database(_) | Segment::Bucket(_) | Segment::Cache(_) | Segment::Kv(_) | Segment::Identity(_))),
        _ => Vec::new(),
    };
    let is_relay = matches!(change.address.segments(), [Segment::Machine(_), Segment::Daemon(_)]);
    let queues = declared.keys().filter(|address| is_relay && matches!(address.kind(), Kind::Queue | Kind::Stream)).cloned();
    change.clone().needing(needs).following(queues)
}

impl LocalEnvironment<'_> {
    // --- [CHANGES]

    pub(super) fn startable(
        &self,
        inputs: &Inputs,
        history: &History<Infrastructure, DeploymentError>,
        substituted: &BTreeSet<Address>,
    ) -> (BTreeSet<Address>, Vec<(Address, BTreeMap<Producer, Wait>)>) {
        let is_built = |process: &ProcessReference| {
            let app = self.document.app(process.app.name())?;
            Some(inputs.prepared.contains_key(&self.artifact(app, app.process(&process.process)?)))
        };
        let processes = self.selected.processes.iter().filter(|run| is_built(&run.process).unwrap_or_default()).map(|run| {
            let address = Address::from(&run.process);
            let needs = self.selected.dependencies.awaited(&address).filter(|needed| needed.kind() == Kind::Process).cloned().collect::<BTreeSet<_>>();
            (address, needs)
        });
        let refused = self.external().flat_map(|bound| bound.refused_tasks().map(|(task, _)| task).collect::<Vec<_>>()).collect::<BTreeSet<_>>();
        let is_excluded = |address: &Address| substituted.contains(address) || refused.contains(address);
        let processes = processes.filter(|(address, _)| !is_excluded(address)).collect::<BTreeMap<_, _>>();
        let is_met = |starting: &BTreeSet<Address>, needed: &Address| starting.contains(needed) || is_excluded(needed) || history.has_completed(needed) && !inputs.unbuilt_tasks.contains(needed);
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
        Reading { effects, observations, leaving, refusals }: Reading,
    ) -> Result<Graph<Infrastructure>, DeploymentError> {
        let (name, record, instances) = (&literal!(Name, LOCAL), &state.services, self.instances());
        let (Resources { containers, daemons, volumes, .. }, dependencies) = (&self.selected.resources, &self.selected.dependencies);
        let works = self.works(state, inputs)?;
        let declared = (dependencies, &works);
        let engine = (!self.scopes().is_empty()).then(|| DesiredChange::step(here(None), Action::Check));
        let left = leaving.into_iter().map(|address| DesiredChange { part_of: Some(here(Some(Segment::Daemons))), ..DesiredChange::new(address, DesiredAction::Withdrawn, Work::None) });
        let suppliers = self.suppliers(Reader::Program, state);
        let external = self.external().map(|bound| {
            let differs = observations.get(&bound.address).is_some_and(|observation| matches!(observation.state, ObservedState::Differs(_)));
            let change = bound.change(self.values().view(), bound.describe(self.values(), &suppliers).ok().as_ref(), &inputs.schemas);
            let intent = if differs { DesiredAction::Step(Action::Update) } else { change.intent };
            DesiredChange { intent, ..change }.needing(bound.reconciled().map(|_| here(Some(Segment::Runtime))))
        });
        let supervised = changes::daemons(name, daemons, declared).into_iter().chain(engine).chain(left).chain(external);
        let kept = (!self.is_session()).then(|| DesiredChange::step(here(Some(Segment::Release)), Action::Check));
        let includes = |address: &Address| address.kind() == Kind::Instance || dependencies.declares(address);
        let served = is_docker_used.then(|| changes::services(name, &instances.iter().collect::<Vec<_>>(), containers, declared, record, &includes));
        let runtime = is_docker_used.then(|| DesiredChange::step(here(Some(Segment::Runtime)), Action::Check));
        let relayed = instances.iter().filter(|instance| self.is_session() && uses_messaging(instance, record)).map(Instance::address).collect::<BTreeSet<_>>();
        let relay = (!relayed.is_empty()).then(|| DesiredChange::step(here(Some(HostDuty::OutboxRelay.into())), Action::Run).needing(relayed));
        let apps = (self.is_session() && is_docker_used).then(|| self.app_changes(inputs, declared, starting));
        let volumes = volumes.iter().map(|volume| crate::containers::volumes::change(volume, here(Some(Segment::Runtime))));
        let desired = supervised.chain(kept).chain(served.into_iter().flatten()).chain(runtime).chain(relay).chain(apps.into_iter().flatten()).chain(volumes).collect::<Vec<_>>();
        let parts = grouped::<_, _, BTreeSet<_>>(desired.iter().filter(|_| self.is_session()).filter_map(|change| Some((change.part_of.clone()?, [change.address.clone()]))));
        let desired = desired.into_iter().map(|change| match parts.get(&change.address) {
            Some(parts) => DesiredChange { work: Parts(parts.clone()).into(), ..change },
            None => change,
        });
        let desired = desired.collect::<Vec<_>>();
        let observations = effects.iter().fold(observations, |mut observations, (address, held)| {
            let observation = observations.entry(address.clone()).or_insert_with(|| ObservedState::Current.into());
            if observation.state == ObservedState::Current {
                observation.state = held.iter().map(|effect| format!("{} {}", effect.action, effect.subject)).collect::<BTreeSet<_>>().into();
            }
            observations
        });
        let decisions = Reconciliation { state, observations: &observations, protected: changes::protected(self.document, None), refusals, .. };
        let wholes = desired.iter().filter_map(|change| Some((&change.address, change.part_of.as_ref()?))).collect::<BTreeMap<_, _>>();
        let effects = grouped::<_, _, Vec<_>>(effects.into_iter().map(|(address, held)| (wholes.get(&address).copied().cloned().unwrap_or(address), held)));
        decisions.graph(
            name,
            desired,
            ordered,
            |_| false,
            |_| Vec::new(),
            |change| match effects.get(&change.address) {
                Some(held) => local::stated(change, held),
                None => change,
            },
        )
    }

    fn works(&self, state: &Snapshot, Inputs { schemas, prepared, tasks, .. }: &Inputs) -> Result<BTreeMap<Address, Work>, DeploymentError> {
        let (Self { document, selected, .. }, key, values) = (self, state.key().unwrap_or_else(Snapshot::fresh_key), self.values());
        let servers = self.instances().iter().map(|instance| {
            let settings = match instance.hosting {
                ServiceEngine::Postgres => instance.startup(&document.local.postgres),
                _ => instance.settings.clone(),
            };
            let server = Server { settings, ..resources::server(instance, BTreeSet::new(), instance.hosting.image().clone()) };
            (instance.address().child(Segment::Runtime), server.into())
        });
        let shares = resources::shares(self.instances(), schemas.digests().map(|schema| (schema.owner, schema.digest)).collect());
        let containers = selected.resources.containers.iter().map(|container| {
            let program = values.container(container).specification(&key)?;
            Ok(((&container.id).into(), resources::container(container, program).into()))
        });
        let daemons = selected.resources.daemons.iter().map(|daemon| {
            let program = values.daemon(daemon).specification(&key)?;
            Ok(((&daemon.id).into(), resources::daemon(daemon, None, program).into()))
        });
        let runs = selected.processes.iter().filter(|run| !matches!(run.trigger, Trigger::Seed(_))).filter_map(|run| {
            let app = document.app(run.process.app.name())?;
            Some((run, app, app.process(&run.process.process)?))
        });
        let processes = runs.map(|(run, app, declared)| {
            let address = Address::from(&run.process);
            let program = values.process(app, (&run.process.process, declared)).specification(&key)?;
            let source = prepared
                .get(&self.artifact(app, declared))
                .filter(|_| run.trigger != Trigger::Release)
                .map(|prepared| Artifacts::Captured(BuildInputs { capture: prepared.source.clone(), sources: zirbana_build::Sources::default() }));
            let process = Process { artifacts: source, inputs: tasks.get(&address).cloned(), ..resources::process(app, run, BTreeMap::new(), program)? };
            Ok((address, process.into()))
        });
        let programs = containers.chain(daemons).chain(processes).collect::<Result<Vec<(Address, Work)>, DeploymentError>>()?;
        Ok(servers.chain(shares).chain(programs).collect())
    }

    fn app_changes(&self, inputs: &Inputs, declared: (&Dependencies, &BTreeMap<Address, Work>), starting: &BTreeSet<Address>) -> Vec<DesiredChange> {
        let apps = self.apps().filter(|app| inputs.prepared.keys().any(|artifact| artifact.app == app.id)).collect::<Vec<_>>();
        let runs = self.selected.processes.iter().filter(|run| starting.contains(&(&run.process).into())).cloned().collect::<Vec<_>>();
        let released = apps.iter().map(|app| {
            let lasting = app.processes().filter(|(_, process)| matches!(process.run, Trigger::Continuous)).map(|(name, _)| Address::from(&app.id).child(Segment::Process(name.clone())));
            DesiredChange { work: Parts(lasting.collect()).into(), ..DesiredChange::step(Address::from(&app.id).child(Segment::Release), Action::Remove) }
        });
        let processes = changes::apps(declared, apps.iter().copied(), &runs, |_| true).into_iter().filter(|change| change.address.kind() == Kind::Process);
        let processes = processes.map(|change| {
            let needs = change.needs.into_iter().filter(|needed| needed.kind() != Kind::Artifacts).chain([here(Some(Segment::Runtime))]).collect();
            DesiredChange { needs, ..change }
        });
        processes.chain(released).collect()
    }

    // --- [REPORTS]

    fn inputs(&self, state: &Snapshot) -> BTreeMap<Address, values::Inputs> {
        values::inputs(self.values(), |program| {
            let suppliers = match program.owner().root() {
                Segment::App(name) if let Some(app) = self.document.app(name) => self.app_values(app, state),
                Segment::Daemon(name) if let Some(daemon) = self.declared.resources.daemons.iter().find(|daemon| daemon.id.name() == name) => self.daemon_values(daemon, state),
                _ => self.suppliers(Reader::Container, state),
            };
            nev![Box::new(suppliers) as Box<dyn Suppliers + '_>]
        })
    }

    pub(super) async fn planned(&self, run: &Run, state: &Snapshot, withholds: bool) -> Result<Plan, DeploymentError> {
        let Self { document, host, stack: Stack { project, .. }, selected, bound, .. } = self;
        let observing = async {
            let docker = LocalEngine::find(EngineHome::User(&host.home))?;
            let (engine, runtime) = if self.needs_docker() { docker.plan(project, document).await? } else { (docker.observe().await?, Vec::new()) };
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
        let ((install, Supervised { observations: daemons, leaving, failures: overridden, .. }), (runtime, engine)) = both(planned, reached)?;
        let is_docker_used = self.needs_docker() || engine.as_ref().is_some_and(|(_, observed)| self.owns_objects(observed));
        let is_unseen = withholds && engine.is_none() && runtime.is_empty() && self.has_started(state);
        let unseen = is_unseen.then(|| (here(Some(Segment::Runtime)), DeploymentError::Unresolved("Docker containers")));
        let (services, unresolved) = self.resolved(&schemas);
        let installed = install.iter().flat_map(local::installed).map(|effect| (here(None), effect));
        let prepared = installed.chain(runtime.into_iter().map(|effect| (here(Some(Segment::Runtime)), effect)));
        let is_running = |server: &Name| engine.as_ref().is_some_and(|(_, observed)| runs(project, observed, server));
        let exchange = self.exchange(run, state, is_running).await.reviewed(&Operator::connecting(run, document, None, host), run, state.into()).await;
        let awaited = exchange.awaited();
        let operating = engine.as_ref().filter(|_| is_docker_used).map(async |((docker, daemon), observed)| {
            let mut found = state.clone();
            found.forget_gone(observed, |_| true);
            let owner = self.owner(docker, daemon)?;
            let (_, operations) = self.operations(&services, (docker, daemon, owner.as_ref()), (observed, &awaited), &found, None, &services.reserved_ports()).await?;
            Ok::<_, DeploymentError>((docker, observed, operations))
        });
        let operating = OptionFuture::from(operating).await.transpose()?;
        let (databases, unanswered) = self.databases(state, &exchange, &schemas, operating.as_ref()).await;
        let suppliers = self.suppliers(Reader::Program, state);
        let comparing = self.external().filter(|bound| bound.reconciled().is_some() && !schemas.is_unread(&bound.address)).map(async |bound| {
            let compared = match &engine {
                Some(((docker, _), _)) => Box::pin(bound.compare(self.values(), &suppliers, (docker, &project.namespace), (&schemas, state))).await,
                None => Err(DeploymentError::Unresolved("a local Docker engine, which compares the declared schema")),
            };
            compared.map(|(_, observation)| (bound.address.clone(), observation)).map_err(|failure| (bound.address, failure))
        });
        let (compared, incomparable): (Vec<_>, Vec<_>) = join_all(comparing).await.into_iter().partition_result();
        let (queues, misplaced) = exchange.observations(state);
        let recorded = selected.resources.volumes.iter().filter_map(|volume| state.volumes.named.get_key_value(&volume.id)).map(VolumeEntry::from);
        let lost = engine.iter().flat_map(|(_, observed)| recorded.clone().filter_map(move |volume| Some((volume.owner(), DeploymentError::reported(FailureClass::Refused, volume.lost(observed)?)))));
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
        let refused = uncaptured.chain(unresolved).chain(unplanned).chain(unanswered).chain(incomparable).chain(misplaced).chain(overridden).chain(unseen).chain(lost).collect::<Vec<_>>();
        let reasons = grouped::<_, _, Vec<_>>(refused.iter().map(|(owner, error)| (owner.clone(), [Report::new(error).to_string()])));
        let reasons = reasons.into_iter().map(|(owner, reasons)| (owner, reasons.join("\n"))).collect::<BTreeMap<_, _>>();
        let unread = reasons.iter().map(|(owner, reason)| (owner.clone(), ResourceObservation::unread(reason.clone())));
        let reading = Reading {
            effects: grouped(prepared.chain(contained).map(|(address, effect)| (address, [effect]))),
            observations: databases.into_iter().chain(compared).chain(queues).chain(daemons).chain(unread).collect(),
            leaving: leaving.into_iter().filter(|address| !self.declared.dependencies.declares(address)).collect(),
            refusals: if withholds { reasons } else { BTreeMap::new() },
        };
        let graph = self.graph(state, is_docker_used, &Inputs { schemas, ..Inputs::default() }, &BTreeSet::new(), reading)?;
        let failures = refused.into_iter().map(|(owner, error)| error.at(owner)).collect();
        Ok(Plan::local(document, (&selected.resources, &self.declared.dependencies), graph, engine.as_ref().map(|(_, observed)| observed), self.inputs(state)).unresolved(failures))
    }

    async fn databases(
        &self,
        state: &Snapshot,
        exchange: &MessageExchange,
        inputs: &SchemaInputs,
        reached: Option<&(&Docker, &Observation, Operations)>,
    ) -> (BTreeMap<Address, ResourceObservation>, Vec<(Address, DeploymentError)>) {
        let (Self { stack: Stack { project, .. }, bound, .. }, instances) = (self, self.instances());
        let read = instances.iter().filter(|instance| instance.hosting == ServiceEngine::Postgres).map(async |instance| {
            let (stored, unit) = (state.services.member(instance.name(), None).ok(), project.container_name(instance.name()));
            let named = instance.volume.as_ref().map(|volume| crate::containers::volumes::name(project, &state.volumes, volume));
            let replaces = |change: &Change| matches!(change, Change::Install(members) if members.iter().any(|member| member.spec.name == unit && member.reasons.contains(&Difference::IMAGE)));
            let is_compatible = reached.is_some_and(|(.., operations)| !operations.plan.steps.iter().any(|step| replaces(&step.change)));
            let is_serving = |observed: &Observation| observed.containers.iter().any(|held| held.name == unit.as_str() && held.is_running());
            let server = match (reached, stored) {
                (_, None) => Reached::New,
                (None, Some(_)) => Reached::Silent("Docker does not answer"),
                (Some((docker, observed, _)), Some(stored)) if is_serving(observed) => Reached::Serving(ServiceTarget { docker, project, stored, bound: *bound }),
                (Some((_, observed, _)), _) if observed.lacks_volume(named.as_deref().unwrap_or(&unit)) => Reached::New,
                (Some(_), _) => Reached::Silent("its server does not run"),
            };
            let reviewed = Review::of(instance, exchange.server(instance.name()), (inputs, state), is_compatible, |_| true, server).await;
            reviewed.unwrap_or_else(|error| Review { failures: vec![(instance.address(), error)], ..Review::default() })
        });
        let read = stream::iter(read).buffered(bound.get()).map(|Review { observations, failures, .. }| (observations, failures));
        let (observations, failures): (Vec<_>, Vec<_>) = read.unzip().await;
        (observations.into_iter().flatten().collect(), failures.into_iter().flatten().collect())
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
