use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, LazyLock};

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use nonempty_collections::nev;
use zirbana::app::process::Trigger;
use zirbana::daemon::HostDuty;
use zirbana::declaration::Lookup;
use zirbana::errors::grouped;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Address, Kind, LOCAL, Producer, Segment};
use zirbana_docker::{ProjectClient, containers::comparison::Difference, projects::Observation};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::placement::Intent;
use zirbana_placement::resources::Resources;
use zirbana_placement::services::Instance;
use zirbana_provisioning::desired::{Desired, Management, ObservedState};
use zirbana_provisioning::graph::{self, Action, Graph, Reason, Wait};
use zirbana_provisioning::history::History;

use super::builds::Files;
use super::environment::{Inputs, LocalEnvironment};
use crate::changes::observation::ResourceObservation;
use crate::changes::{Reconciliation, Workloads};
use crate::definition::disclosure::Kept;
use crate::definition::values::{Reader, Suppliers};
use crate::errors::both;
use crate::host::docker::LocalEngine;
use crate::plan::inventory::{Findings, reasons};
use crate::plan::notes::Note;
use crate::plan::report::Plan;
use crate::plan::report::local::{self, Effect};
use crate::plan::{resources, values};
use crate::services::ServiceTarget;
use crate::services::hosts::Services;
use crate::services::operations::{Operations, part};
use crate::services::postgres::queues::exchange::{MessageExchange, uses_messaging};
use crate::services::postgres::schemas::SchemaInputs;
use crate::services::postgres::{Reached, Review};
use crate::state::Snapshot;
use crate::state::release::BuildInputs;
use crate::state::volumes::VolumeEntry;
use crate::state::work::sessions::{HostAction, Parts};
use crate::state::work::steps::StepKind;
use crate::state::work::workloads::{Artifacts, Process};
use crate::state::work::{Disclosed, Infrastructure, Work};
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

static HERE: LazyLock<Name> = LazyLock::new(|| literal!(Name, LOCAL));

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default)]
pub(super) struct Reading {
    effects: BTreeMap<Address, Vec<Effect>>,
    observations: BTreeMap<Address, ResourceObservation>,
    leaving: BTreeSet<Address>,
    refusals: BTreeMap<Address, String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [STEPS]

pub(super) fn here(kind: fn(&'static Name) -> StepKind<'static>) -> Address { kind(&HERE).into() }

pub(super) fn remover(address: &Address, is_declared: impl Fn(&Address) -> bool) -> Option<Address> {
    match StepKind::of(address) {
        Some(StepKind::Process(app, _)) if is_declared(&Segment::App(app.clone()).into()) => Some(StepKind::Release(app).into()),
        Some(StepKind::Process(..)) => Some(here(StepKind::Runtime)),
        Some(StepKind::Container(_)) => Some(here(StepKind::Services)),
        Some(StepKind::Daemon(_)) => Some(here(StepKind::Daemons)),
        _ => None,
    }
}

fn ordered(change: &Desired<Infrastructure>, declared: &BTreeMap<Address, Desired<Infrastructure>>) -> Desired<Infrastructure> {
    let steps = |is_earlier: &dyn Fn(StepKind<'_>) -> bool| declared.keys().filter(|address| StepKind::of(address).is_some_and(is_earlier)).cloned().collect::<Vec<_>>();
    let change = change.clone();
    match StepKind::of(&change.address) {
        Some(StepKind::Daemons(_)) => change.needing([here(StepKind::Machine)]),
        Some(StepKind::Release(app)) => {
            let processes = steps(&|kind| matches!(kind, StepKind::Process(owner, _) if owner == app));
            change.needing(processes)
        }
        Some(StepKind::Process(app, _)) => {
            let shares = steps(&|kind| matches!(kind, StepKind::Share(share) if share.root().try_as_app_ref() == Some(app)));
            change.needing(shares)
        }
        Some(StepKind::Duty(..)) => change.following(steps(&|kind| matches!(kind, StepKind::Queue(_)))),
        _ => change,
    }
}

impl LocalEnvironment<'_> {
    // --- [CHANGES]

    pub(super) fn startable(
        &self,
        inputs: &Inputs,
        history: &History<Infrastructure, DeploymentError>,
        substituted: &BTreeSet<Address>,
    ) -> (BTreeSet<Address>, Vec<(Address, BTreeMap<Producer, Wait>)>) {
        let selected = &self.selection.selected;
        let refused = self.external().flat_map(|bound| bound.refused_tasks().map(|(task, _)| task).collect::<Vec<_>>()).collect::<BTreeSet<_>>();
        let is_excluded = |address: &Address| substituted.contains(address) || refused.contains(address);
        let processes = selected.processes.iter().filter(|run| self.image(inputs, &run.process).is_some()).map(|run| Address::from(&run.process)).filter(|address| !is_excluded(address));
        let processes = processes.map(|address| {
            let needs = selected.dependencies.awaited(&address).filter(|needed| needed.kind() == Kind::Process).cloned().collect::<BTreeSet<_>>();
            (address, needs)
        });
        let processes = processes.collect::<BTreeMap<_, _>>();
        let is_met = |starting: &BTreeSet<Address>, needed: &Address| {
            let has_completed = history.completed(needed).is_some() && !inputs.unbuilt_tasks.contains(needed);
            starting.contains(needed) || is_excluded(needed) || has_completed
        };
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
        let (record, instances, selected) = (&state.services, self.instances(), &self.selection.selected);
        let (Resources { containers, daemons, volumes, .. }, dependencies) = (&selected.resources, &selected.dependencies);
        let works = self.works(state, inputs)?;
        let workloads = Workloads { dependencies, works: &works, services: record };
        let engine = (!self.scopes().is_empty()).then(|| Desired::step(here(StepKind::Machine), Action::Check));
        let left = leaving.into_iter().map(|address| Desired::withdrawn(address).within(&here(StepKind::Daemons)));
        let suppliers = self.suppliers(Reader::Program, state);
        let external = self.external().map(|bound| {
            let differs = observations.get(&bound.address).is_some_and(|observation| matches!(observation.state, ObservedState::Differs(_)));
            let change = bound.change(bound.resolve(self, &suppliers).and_then(|endpoint| endpoint.describe()).ok().as_ref(), &inputs.files.schemas);
            let change = if differs { Desired { management: Management::Performed(Action::Update, Reason::Requested), ..change } } else { change };
            change.needing(bound.reconciled().map(|_| here(StepKind::Runtime)))
        });
        let supervised = workloads.daemons(&HERE, daemons).chain(engine).chain(left).chain(external);
        let kept = (!self.is_session()).then(|| Desired::step(here(StepKind::MachineRelease), Action::Check));
        let includes = |address: &Address| address.kind() == Kind::Instance || dependencies.declares(address);
        let served = is_docker_used.then(|| workloads.servers(&HERE, &instances.iter().collect::<Vec<_>>(), containers, &includes));
        let runtime = is_docker_used.then(|| Desired::step(here(StepKind::Runtime), Action::Check));
        let relayed = instances.iter().filter(|instance| self.is_session() && uses_messaging(instance, record)).map(Instance::address).collect::<BTreeSet<_>>();
        let relay = (!relayed.is_empty()).then(|| Desired::step(here(StepKind::Machine).child(HostDuty::OutboxRelay.into()), Action::Run).needing(relayed));
        let apps = (self.is_session() && is_docker_used).then(|| self.app_changes(inputs, workloads, starting));
        let volumes = volumes.iter().map(|volume| crate::containers::volumes::change(volume).needing([here(StepKind::Runtime)]));
        let desired = supervised.chain(kept).chain(served.into_iter().flatten()).chain(runtime).chain(relay).chain(apps.into_iter().flatten()).chain(volumes).collect::<Vec<_>>();
        let parts = grouped::<_, _, BTreeSet<_>>(desired.iter().filter(|_| self.is_session()).filter_map(|change| Some((change.part_of.clone()?, [change.address.clone()]))));
        let desired = desired.into_iter().map(|change| match parts.get(&change.address) {
            Some(parts) => Desired { work: Parts(parts.clone()).into(), ..change },
            None => change,
        });
        let decisions = Reconciliation { state, observations: &observations, protections: self.view.into(), refusals, .. };
        decisions.graph(desired, ordered, |change| {
            let effects = effects.get(&change.address).map_or(&[][..], Vec::as_slice);
            local::stated(graph::Change { cost: Some(Vec::new()), ..change }, effects)
        })
    }

    fn works(&self, state: &Snapshot, inputs: &Inputs) -> Result<BTreeMap<Address, Work>, DeploymentError> {
        let (selected, key, values) = (&self.selection.selected, state.key().unwrap_or_else(Snapshot::fresh_key), self.values());
        let servers = self.instances().iter().map(|instance| {
            let server = resources::server(instance, instance.hosting.image().clone());
            (instance.address().child(Segment::Runtime), server.into())
        });
        let shares = resources::shares(self.instances(), inputs.files.schemas.digests().map(|schema| (schema.owner, schema.digest)).collect());
        let containers = selected.resources.containers.iter().map(|container| {
            let program = values.container(container).specification(&key)?;
            Ok(((&container.id).into(), resources::container(container, program).into()))
        });
        let daemons = selected.resources.daemons.iter().map(|daemon| {
            let program = values.daemon(daemon).specification(&key)?;
            Ok(((&daemon.id).into(), resources::daemon(daemon, None, program).into()))
        });
        let runs = selected.processes.iter().filter(|run| !matches!(run.trigger, Trigger::Seed(_))).filter_map(|run| {
            let app = self.document.apps.find(run.process.app.name())?;
            Some((run, app, app.process(&run.process.process)?))
        });
        let processes = runs.map(|(run, app, declared)| {
            let address = Address::from(&run.process);
            let program = values.process(app, (&run.process.process, declared)).specification(&key)?;
            let image = self.image(inputs, &run.process).filter(|_| run.trigger != Trigger::Release);
            let artifacts = image.map(|image| Artifacts::Captured(BuildInputs { capture: image.prepared.source.clone(), sources: zirbana_build::Sources::default() }));
            let process = Process { artifacts, inputs: inputs.task(&address).cloned(), ..resources::process(app, run, program)? };
            Ok((address, process.into()))
        });
        let programs = containers.chain(daemons).chain(processes).collect::<Result<Vec<(Address, Work)>, DeploymentError>>()?;
        Ok(servers.chain(shares).chain(programs).collect())
    }

    fn app_changes(&self, inputs: &Inputs, workloads: Workloads<'_>, starting: &BTreeSet<Address>) -> Vec<Desired<Infrastructure>> {
        let apps = self.apps().filter(|app| inputs.images.keys().any(|artifact| artifact.app == app.id)).collect::<Vec<_>>();
        let runs = self.selection.selected.processes.iter().filter(|run| starting.contains(&(&run.process).into())).cloned().collect::<Vec<_>>();
        let released = apps.iter().map(|app| {
            let lasting = app.processes().filter(|(_, process)| matches!(process.run, Trigger::Continuous)).map(|(name, _)| StepKind::Process(app.id.name(), name).into());
            Desired { work: Parts(lasting.collect()).into(), ..Desired::<Infrastructure>::step(StepKind::Release(app.id.name()).into(), Action::Remove) }
        });
        let processes = apps.iter().flat_map(|app| workloads.processes(app, &runs, |_| true)).map(|change| change.needing([here(StepKind::Runtime)]));
        processes.chain(released).collect()
    }

    // --- [REPORTS]

    fn inputs(&self, state: &Snapshot) -> BTreeMap<Address, values::Inputs> {
        values::inputs(self.values(), |program| {
            let suppliers = match program.owner().root() {
                Segment::App(name) if let Some(app) = self.document.apps.find(name) => self.app_values(app, state),
                Segment::Daemon(name) if let Some(daemon) = self.selection.declared.resources.daemons.find(name) => self.daemon_values(daemon, state),
                _ => self.suppliers(Reader::Container, state),
            };
            nev![Box::new(suppliers) as Box<dyn Suppliers + '_>]
        })
    }

    pub(super) async fn planned(&self, state: &Snapshot, withholds: bool) -> Result<(Plan, Arc<Files>), DeploymentError> {
        let (selected, needs_docker) = (&self.selection.selected, self.needs_docker());
        let observing = async {
            let docker = LocalEngine::find(self.home())?;
            let (engine, runtime) = if needs_docker { docker.plan(self).await? } else { (docker.observe().await?, Vec::new()) };
            let foreign = engine.as_ref().zip(state.checkout.as_ref()).and_then(|((_, daemon), checkout)| checkout.require(Some(&daemon.id)).err());
            let engine = match foreign {
                None => engine,
                Some(_) if !needs_docker => None,
                Some(foreign) => return Err(foreign.into()),
            };
            let engine = engine.map(|(docker, daemon)| Ok::<_, DeploymentError>((self.client(docker)?, daemon))).transpose()?;
            let observed = OptionFuture::from(engine.as_ref().map(|(docker, _)| docker.observe())).await.transpose()?;
            Ok::<_, DeploymentError>((runtime, engine.zip(observed)))
        };
        let (supervised, reached, files) = tokio::join!(self.supervision(state), Box::pin(observing), self.schemas());
        let ((install, (mut findings, leaving)), (runtime, engine)) = both(supervised, reached)?;
        let observed = engine.as_ref().map(|(_, observed)| observed);
        let is_docker_used = needs_docker || observed.is_some_and(|observed| self.owns_objects(observed));
        let is_unseen = withholds && engine.is_none() && runtime.is_empty() && self.has_started(state);
        findings.extend(is_unseen.then(|| (here(StepKind::Runtime), DeploymentError::Unresolved("Docker containers"))));
        findings.extend(files.refused(|_| true));
        let inputs = Inputs { files: files.into(), ..Inputs::default() };
        let schemas = &inputs.files.schemas;
        let installed = install.iter().flat_map(local::installed).map(|effect| (here(StepKind::Machine), effect));
        let prepared = installed.chain(runtime.into_iter().map(|effect| (here(StepKind::Runtime), effect)));
        let exchange = self.exchange(state, |server| observed.is_some_and(|observed| self.runs(observed, server))).await.reviewed(self, state.into()).await;
        let operating = engine.as_ref().filter(|_| is_docker_used).map(async |((docker, daemon), observed)| {
            let mut current = state.clone();
            current.forget_gone(observed, |_| true);
            let kept = self.kept_containers(&current, &exchange);
            let services = Services { session: self.project.owner.as_ref(), kept: &kept, ..self.services(docker, daemon, self.requests(schemas).0) };
            let operations = services.operations((&current).into(), observed, &BTreeSet::new(), |_| true).await?;
            Ok::<_, DeploymentError>((docker, observed, operations))
        });
        let operating = OptionFuture::from(operating).await.transpose()?;
        findings.extend([self.databases(state, &exchange, schemas, operating.as_ref()).await]);
        let suppliers = self.suppliers(Reader::Program, state);
        let comparing = self.external().filter(|bound| bound.reconciled().is_some() && !schemas.is_unread(&bound.address)).map(async |bound| {
            let compared = match &engine {
                Some(((docker, _), _)) => Box::pin(async { bound.resolve(self, &suppliers)?.compare(docker, schemas, state).await }).await,
                None => Err(DeploymentError::Unresolved("a local Docker engine, which compares the declared schema")),
            };
            (bound.address, compared.map(|(_, observation)| observation))
        });
        findings.extend([Findings::read(join_all(comparing).await)]);
        let (queues, misplaced) = exchange.observations(state);
        findings.extend(queues);
        findings.extend(misplaced);
        let recorded = selected.resources.volumes.iter().filter_map(|volume| state.volumes.named.get_key_value(&volume.id)).map(VolumeEntry::from);
        let lost = |observed| recorded.clone().filter_map(move |volume| Some((volume.owner(), DeploymentError::reported(FailureClass::Refused, volume.lost(observed)?))));
        findings.extend(observed.into_iter().flat_map(lost));
        let (contained, unplanned) = operating.map_or_default(|(.., Operations { plan, units, parts })| {
            let effects = plan.steps.iter().flat_map(|step| {
                let owner = units.get(step.resources.first().name()).map(part);
                Effect::of(step).into_iter().map(move |effect| (owner.clone(), effect))
            });
            let unread = parts.into_iter().flat_map(|(owner, part)| part.failures.into_iter().map(move |failure| (owner.clone(), failure)));
            (effects.collect::<Vec<_>>(), unread.collect::<Vec<_>>())
        });
        findings.extend(unplanned);
        let Findings { observations, failures, .. } = findings;
        let failures = failures.into_iter().map(|failure| self.located(failure)).collect::<Vec<_>>();
        let reasons = reasons(&failures);
        let unread = reasons.iter().map(|(owner, reason)| (owner.clone(), ResourceObservation::unread(reason.clone())));
        let mut observations = observations.into_iter().chain(unread).collect::<BTreeMap<_, _>>();
        let changed = grouped::<_, _, BTreeSet<_>>(contained.iter().filter_map(|(owner, effect)| Some((owner.clone()?, [format!("{} {}", effect.action, effect.subject)]))));
        for (owner, changes) in changed {
            let observation = observations.entry(owner).or_insert_with(|| ObservedState::Current.into());
            if observation.state == ObservedState::Current {
                observation.state = changes.into();
            }
        }
        let contained = contained.into_iter().map(|(_, effect)| (here(StepKind::Services), effect));
        let reading = Reading {
            effects: grouped(prepared.chain(contained).map(|(address, effect)| (address, [effect]))),
            observations,
            leaving: leaving.into_iter().filter(|address| !self.selection.declared.dependencies.declares(address)).collect(),
            refusals: if withholds { reasons } else { BTreeMap::new() },
        };
        let overridden = reading.effects.iter().flat_map(|(address, effects)| {
            let overridden = effects.iter().filter(|effect| effect.action == HostAction::Overridden);
            overridden.map(|effect| DeploymentError::reported(FailureClass::Refused, format!("{} is {}", effect.subject, effect.action)).at(address.clone()))
        });
        let mut findings = failures.into_iter().chain(overridden).collect::<Findings>();
        let is_silent = engine.is_none() && !(self.instances().is_empty() && selected.resources.containers.is_empty());
        findings.extend(is_silent.then_some(Note::SilentDocker));
        let graph = self.graph(state, is_docker_used, &inputs, &BTreeSet::new(), reading)?;
        let plan = Plan {
            changes: Some(Disclosed::graph(graph.clone())),
            graph: Some(Kept(graph)),
            observed: observed.map_or_default(local::observed),
            inputs: self.inputs(state),
            inventory: Box::new(findings.into()),
            ..Plan::new(self.view, &Intent { processes: self.selection.declared.processes.clone(), ..selected.clone() })
        };
        Ok((plan, inputs.files))
    }

    async fn databases(&self, state: &Snapshot, exchange: &MessageExchange, inputs: &SchemaInputs, reached: Option<&(&ProjectClient, &Observation, Operations)>) -> Findings {
        let (project, bound) = (&self.project, self.run.parallel);
        let read = self.instances().iter().filter(|instance| instance.hosting == ServiceEngine::Postgres).map(async |instance| {
            let (stored, unit) = (state.services.member(instance.name(), None).ok(), project.container_name(instance.name()));
            let volume = instance.volume.as_ref().map(|volume| crate::containers::volumes::name(project, &state.volumes, volume));
            let is_compatible = reached.is_some_and(|(.., operations)| operations.plan.replacement(&unit).is_none_or(|member| !member.reasons.contains(&Difference::IMAGE)));
            let server = match (reached, stored) {
                (_, None) => Reached::New,
                (None, Some(_)) => Reached::Silent("Docker does not answer"),
                (Some((docker, observed, _)), Some(stored)) if self.runs(observed, instance.name()) => Reached::Serving { target: ServiceTarget { docker, stored }, is_compatible },
                (Some((_, observed, _)), _) if observed.lacks_volume(volume.as_deref().unwrap_or(&unit)) => Reached::New,
                (Some(_), _) => Reached::Silent("its server does not run"),
            };
            (instance.address(), Review::of(instance, exchange, inputs, state, |_| true, server).await)
        });
        let mut findings = Findings::default();
        for (address, reviewed) in stream::iter(read).buffered(bound.get()).collect::<Vec<_>>().await {
            let Review { observations, failures, .. } = findings.settle(address, reviewed).unwrap_or_default();
            findings.extend(observations);
            findings.extend(failures);
        }
        findings
    }

    fn owns_objects(&self, Observation { containers, networks, volumes, .. }: &Observation) -> bool {
        let is_owned = |labels| self.project.owns(labels);
        !containers.is_empty() || networks.iter().any(|network| is_owned(network.labels.as_ref())) || volumes.iter().any(|volume| is_owned(Some(&volume.labels)))
    }

    fn has_started(&self, state: &Snapshot) -> bool {
        let containers = self.selection.selected.resources.containers.iter().map(|container| Address::from(&container.id));
        let mut started = containers.chain(self.instances().iter().map(|instance| instance.address().child(Segment::Runtime)));
        started.any(|part| state.record(&part).is_some_and(|record| record.current.is_some()))
    }
}
