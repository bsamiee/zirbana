use core::{iter, mem};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, LazyLock};

use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use zirbana::app::process::Trigger;
use zirbana::daemon::HostDuty;
use zirbana::declaration::Lookup;
use zirbana::errors::grouped;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Address, Kind, LOCAL, Segment};
use zirbana_build::BuildInputs;
use zirbana_docker::{ProjectClient, containers::comparison::Difference, projects::Observation};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::placement::Intent;
use zirbana_placement::resources::Resources;
use zirbana_placement::services::Instance;
use zirbana_provisioning::desired::{Desired, Management, ObservedState};
use zirbana_provisioning::graph::{self, Action, Reason};

use super::builds::Files;
use super::environment::{Inputs, LocalEnvironment};
use super::values::Reader;
use crate::changes::observation::ResourceObservation;
use crate::changes::{Protections, Reconciliation, Refusals};
use crate::definition::values::Suppliers;
use crate::errors::both;
use crate::host::docker::LocalEngine;
use crate::host::each;
use crate::notes::Note;
use crate::plan::inventory::{Findings, Inventory};
use crate::plan::report::local::{self, Effect};
use crate::plan::report::{Changes, Plan};
use crate::plan::resources::Workloads;
use crate::plan::{resources, values};
use crate::services::hosts::{Operations, Services, part};
use crate::services::postgres::queues::{MessageExchange, uses_messaging};
use crate::services::postgres::schemas::SchemaInputs;
use crate::services::postgres::{Reached, Review};
use crate::services::{RecordSource, ServiceTarget};
use crate::state::Snapshot;
use crate::state::work::databases::Message;
use crate::state::work::sessions::{HostAction, Parts};
use crate::state::work::steps::StepKind;
use crate::state::work::workloads::{Artifacts, Process};
use crate::state::work::{Infrastructure, Work};
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

static HERE: LazyLock<Name> = LazyLock::new(|| literal!(Name, LOCAL));

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn here(kind: fn(&'static Name) -> StepKind<'static>) -> Address { kind(&HERE).into() }

pub(super) fn remover(address: &Address, is_declared: impl Fn(&Address) -> bool) -> Option<Address> {
    match StepKind::of(address) {
        Some(StepKind::Process(app, _)) if is_declared(&Segment::App(app.clone()).into()) => Some(StepKind::Release(app).into()),
        Some(StepKind::Process(..) | StepKind::Container(_)) => Some(here(StepKind::Runtime)),
        Some(StepKind::Daemon(_)) => Some(here(StepKind::Daemons)),
        _ => None,
    }
}

impl LocalEnvironment<'_> {
    pub(super) fn desired(&self, state: &Snapshot, is_docker_used: bool, inputs: &Inputs) -> Result<Vec<Desired<Infrastructure>>, DeploymentError> {
        let (record, instances, selected) = (&state.services, self.instances(), &self.selection.selected);
        let (Resources { volumes, .. }, dependencies) = (&selected.resources, &selected.dependencies);
        let works = self.works(state, inputs)?;
        let workloads = Workloads { dependencies, works: &works, services: record };
        let engine = (!self.scopes().is_empty()).then(|| Desired::step(here(StepKind::Machine), Action::Check));
        let suppliers = self.suppliers(Reader::Program, state);
        let external = self.external().map(|bound| bound.change(self, &suppliers, &inputs.files.schemas).needing(bound.reconciled().map(|_| here(StepKind::Runtime))));
        let includes = |address: &Address| address.kind() == Kind::Instance || dependencies.declares(address);
        let installed = workloads.installed(&HERE, &instances.iter().collect::<Vec<_>>(), &includes);
        let supervised = installed.into_iter().filter(|step| is_docker_used || step.address.kind() != Kind::Services).chain(engine).chain(external);
        let kept = (!self.is_session()).then(|| Desired::step(here(StepKind::MachineRelease), Action::Check));
        let hosted = is_docker_used.then(|| iter::once(Desired::step(here(StepKind::Runtime), Action::Check)).chain(self.app_changes(inputs, workloads)));
        let relayed = instances.iter().filter(|instance| self.is_session() && uses_messaging(instance, record)).map(Instance::address).collect::<BTreeSet<_>>();
        let queues = instances
            .iter()
            .flat_map(|instance| &instance.shares)
            .flat_map(|share| share.kind.messages())
            .map(|message| &message.name)
            .chain(state.open_works::<Message>().filter(|(_, request, _)| request.receipt.is_some()).map(|(queue, ..)| queue))
            .cloned();
        let relay = (!relayed.is_empty()).then(|| Desired::step(here(StepKind::Machine).child(HostDuty::OutboxRelay.into()), Action::Run).needing(relayed).following(queues));
        let volumes = volumes.iter().map(|volume| crate::containers::volumes::change(volume).needing([here(StepKind::Runtime)]));
        let desired = supervised.chain(kept).chain(hosted.into_iter().flatten()).chain(relay).chain(volumes).collect::<Vec<_>>();
        let parts = grouped::<_, _, BTreeSet<_>>(desired.iter().filter(|_| self.is_session()).filter_map(|change| Some((change.part_of.clone()?, [change.address.clone()]))));
        let desired = desired.into_iter().map(|change| match parts.get(&change.address) {
            Some(parts) => Desired { work: Parts(parts.clone()).into(), ..change },
            None => change,
        });
        Ok(desired.collect())
    }

    pub(super) async fn planned(&self, records: RecordSource<'_>) -> Result<(Plan, Arc<Files>), DeploymentError> {
        let (current, selected, needs_docker) = (records.state(), &self.selection.selected, self.needs_docker());
        let (state, checkout) = (&*current, current.checkout.as_ref());
        let observing = async {
            let local = LocalEngine::find(self.home())?;
            let (engine, effects) = if needs_docker { local.plan(self).await? } else { (local.observe().await?, Vec::new()) };
            let own = engine.as_ref().zip(checkout).map_or(Ok(()), |((_, daemon), checkout)| checkout.require(Some(&daemon.id)));
            let observing = engine.filter(|_| needs_docker || own.is_ok()).map(async |(docker, daemon)| {
                own?;
                let docker = self.client(docker)?;
                let observed = docker.observe().await?;
                Ok::<_, DeploymentError>((docker, daemon, observed))
            });
            let is_owned = |labels: Option<&_>| self.project.owns(labels);
            let owns_objects = |Observation { containers, networks, volumes, .. }: &Observation| {
                !containers.is_empty() || networks.iter().any(|network| is_owned(network.labels.as_ref())) || volumes.iter().any(|volume| is_owned(Some(&volume.labels)))
            };
            let engine = OptionFuture::from(observing).await.transpose()?;
            Ok::<_, DeploymentError>((effects, engine.filter(|(.., observed)| needs_docker || owns_objects(observed))))
        };
        let (supervised, reached, files) = tokio::join!(self.supervision(state), Box::pin(observing), self.schemas());
        let ((install, (mut findings, leaving)), (runtime, engine)) = both(supervised, reached)?;
        let (observed, is_silent) = (engine.as_ref().map(|(.., observed)| observed), needs_docker && engine.is_none());
        let is_unseen = is_silent && runtime.is_empty() && records.try_as_claim().is_none() && checkout.is_some_and(|checkout| checkout.docker.is_some());
        findings.extend(is_unseen.then(|| (here(StepKind::Runtime), DeploymentError::unresolved("Docker containers"))));
        findings.extend(files.unread.clone());
        let inputs = Inputs { files: files.into(), ..Inputs::default() };
        let schemas = &inputs.files.schemas;
        let installed = install.iter().flat_map(local::installed).collect::<Vec<_>>();
        let overridden = installed.iter().filter(|effect| effect.action == HostAction::Overridden);
        findings.extend(overridden.map(|Effect { action, subject, .. }| (here(StepKind::Machine), DeploymentError::reported(FailureClass::Refused, format!("{subject} is {action}")))));
        let prepared = installed.into_iter().map(|effect| (here(StepKind::Machine), effect)).chain(runtime.into_iter().map(|effect| (here(StepKind::Runtime), effect)));
        let exchange = self.exchange(state, |server| observed.is_some_and(|observed| self.runs(observed, server))).await.reviewed(self, state.into()).await;
        let operating = engine.as_ref().map(async |(docker, daemon, observed)| {
            let mut current = state.clone();
            current.forget_gone(observed, |_| true);
            let kept = self.kept_containers(&current, &exchange);
            let services = Services { kept: &kept, ..self.services(docker, daemon, schemas) };
            let operations = services.operations((&current).into(), observed, &BTreeSet::new(), |_| true).await?;
            Ok::<_, DeploymentError>((docker, observed, operations))
        });
        let operating = OptionFuture::from(operating).await.transpose()?;
        findings.extend([self.databases(state, &exchange, schemas, operating.as_ref()).await]);
        let suppliers = self.suppliers(Reader::Program, state);
        let comparing = self.external().filter(|bound| bound.reconciled().is_some() && !schemas.is_unread(&bound.address)).map(async |bound| {
            let compared = match &engine {
                Some((docker, ..)) => Box::pin(async { bound.resolve(self, &suppliers)?.compare(docker, schemas, state).await }).await,
                None => Err(DeploymentError::unresolved("a local Docker engine, which compares the declared schema")),
            };
            (bound.address, compared)
        });
        findings.extend([Findings::read(join_all(comparing).await)]);
        findings.extend(exchange.observations(state));
        let recorded = selected.resources.volumes.iter().filter_map(|volume| state.volumes.at(&(&volume.id).into()));
        findings.extend(recorded.filter_map(|volume| Some((volume.owner(), DeploymentError::reported(FailureClass::Refused, volume.lost(observed?)?)))));
        let contained = operating.map_or_default(|(.., Operations { plan, parts })| {
            let effects = plan.steps.iter().flat_map(|step| {
                let owner = step.resources.first().container().and_then(|container| parts.get(container)).map(|held| part(&held.owner));
                Effect::of(step).into_iter().map(move |effect| (owner.clone(), effect))
            });
            let effects = effects.collect::<Vec<_>>();
            findings.extend(parts.into_values().flat_map(|held| held.failures.into_iter().map(move |failure| (held.owner.clone(), failure))));
            effects
        });
        let changed = grouped::<_, _, BTreeSet<_>>(contained.iter().filter_map(|(owner, effect)| Some((owner.clone()?, [format!("{} {}", effect.action, effect.subject)]))));
        findings.extend(changed.into_iter().map(|(owner, changes)| (owner, ResourceObservation::from(ObservedState::from(changes)))));
        findings.extend(is_silent.then_some(Note::SilentDocker));
        let mut inventory = Inventory::from(findings).located(self);
        let (observations, refusals) = (mem::take(&mut inventory.observations), inventory.unresolved().filter_map(|cause| Some((cause.part()?, cause.into()))).collect::<Refusals>());
        let (observations, refusals) = match records.try_as_claim() {
            None => (observations, refusals),
            Some(_) => (observations.into_iter().chain(refusals.observations().map(|(owner, unread)| (owner.clone(), unread))).collect(), Refusals::default()),
        };

        let left = leaving.into_iter().filter(|address| !self.selection.declared.dependencies.declares(address));
        let left = left.map(|address| Desired::withdrawn(address).within(&here(StepKind::Daemons)));
        let desired = self.desired(state, is_silent || engine.is_some(), &inputs)?.into_iter().chain(left).map(|change| {
            let differs = observations.get(&change.address).is_some_and(|observation| matches!(observation.state, ObservedState::Differs(_)));
            let is_due = differs && matches!(change.management, Management::Performed(Action::Check, _));
            if is_due { Desired { management: Management::Performed(Action::Update, Reason::Requested), ..change } } else { change }
        });
        let effects = prepared.chain(contained.into_iter().map(|(_, effect)| (here(StepKind::Services), effect))).into_group_map();
        let decisions = Reconciliation { state, observations: &observations, protections: Protections::from(&self.view), refusals, .. };
        let graph = decisions.graph(desired, |change| {
            let effects = effects.get(&change.address).map_or(&[][..], Vec::as_slice);
            local::stated(graph::Change { cost: Some(Vec::new()), ..change }, effects)
        })?;
        let plan = Plan {
            changes: Some(Changes(graph)),
            observed: observed.map_or_default(local::observed),
            inputs: self.inputs(state),
            inventory: Box::new(inventory),
            ..Plan::new(&self.view, &Intent { processes: self.selection.declared.processes.clone(), ..selected.clone() })
        };
        Ok((plan, inputs.files))
    }

    fn works(&self, state: &Snapshot, inputs: &Inputs) -> Result<BTreeMap<Address, Work>, DeploymentError> {
        DeploymentError::all(resources::unstartable(&self.selection.selected.processes, self.document))?;
        let key = state.key().unwrap_or_else(Snapshot::fresh_key);
        let works = resources::declared(&self.selection.selected, self.values(), &key, &inputs.files.schemas)?.into_iter().map(|(address, work)| match work {
            Work::Process(process) => {
                let image = self.image(inputs, &process.run.process).filter(|_| process.run.trigger != Trigger::Release);
                let artifacts = image.and_then(|(build, _)| Some(Artifacts::Captured(BuildInputs { capture: build.source.digest.clone()?, .. })));
                let inputs = inputs.task(&address).cloned();
                (address, Process { artifacts, inputs, ..process }.into())
            }
            work => (address, work),
        });
        Ok(works.collect())
    }

    fn app_changes(&self, inputs: &Inputs, workloads: Workloads<'_>) -> Vec<Desired<Infrastructure>> {
        let shares = self.instances().iter().flat_map(|instance| &instance.shares).map(|share| share.owner.clone()).chain(self.external().map(|bound| bound.address)).collect_vec();
        let changes = self.document.apps.iter().flat_map(|app| {
            let (address, release) = (Address::from(&app.id), Address::from(StepKind::Release(app.id.name())));
            let needed = shares.iter().filter(|share| address.contains(share)).cloned().chain([here(StepKind::Runtime)]).collect_vec();
            let processes = workloads.processes(app, &self.selection.selected.processes, |_| true).map(|change| change.needing(needed.iter().cloned())).collect_vec();
            let released = inputs.builds.iter().any(|(artifact, build)| artifact.app == app.id && build.image().is_some()).then(|| {
                let lasting = app.processes().filter(|process| matches!(process.run, Trigger::Continuous)).map(|process| StepKind::Process(app.id.name(), process.name).into());
                let release = Desired::<Infrastructure>::step(release, Action::Remove).needing(processes.iter().map(|change| change.address.clone()));
                Desired { work: Parts(lasting.collect()).into(), ..release }
            });
            processes.into_iter().chain(released)
        });
        changes.collect()
    }

    fn inputs(&self, state: &Snapshot) -> BTreeMap<Address, values::Inputs> {
        values::inputs(self.values(), |program| {
            let suppliers = match program.owner().root() {
                Segment::App(name) if let Some(app) = self.document.apps.find(name) => self.app_values(app, state),
                Segment::Daemon(name) if let Some(daemon) = self.selection.declared.resources.daemons.find(name) => self.daemon_values(daemon, state),
                _ => self.suppliers(Reader::Container, state),
            };
            vec![Box::new(suppliers) as Box<dyn Suppliers + '_>]
        })
    }

    async fn databases(&self, state: &Snapshot, exchange: &MessageExchange, inputs: &SchemaInputs, reached: Option<&(&ProjectClient, &Observation, Operations)>) -> Findings {
        let project = &self.project;
        let servers = self.instances().iter().filter(|instance| instance.hosting == ServiceEngine::Postgres);
        let reading = each(servers, self.run.parallel, async |instance| {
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
            let reviewed = Review::of(instance, exchange, inputs, state, |_| true, server).await;
            reviewed.map(|review| review.findings.into_iter().collect::<Findings>()).map_err(|failure| failure.at(instance.address()))
        });
        reading.await.into_iter().collect()
    }
}
