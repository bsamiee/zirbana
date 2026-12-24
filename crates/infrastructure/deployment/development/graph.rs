use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::sync::Arc;

use serde_json::Value;
use zirbana::app::App;
use zirbana::app::process::{Process, Trigger};
use zirbana::daemon::OUTBOX_RELAY;
use zirbana::errors::grouped;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Address, LOCAL, Segment};
use zirbana_docker::Label;
use zirbana_docker::projects::Observation;
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::dependencies::{Dependencies, Relation};
use zirbana_placement::services::Instance;
use zirbana_provisioning::graph::{Action, Change, Graph, Input, Output};
use zirbana_provisioning::record::Record as Requests;

use super::{Lifetime, LocalEnvironment, guest};
use crate::DeploymentError;
use crate::application::configuration::inherited;
use crate::application::fingerprint;
use crate::apply::graph::{Changes, app, machine};
use crate::errors::both;
use crate::host::paths::{EngineHome, LIMA_INSTANCE};
use crate::ownership::labelled;
use crate::report::Plan;
use crate::report::local::{self, Effect, Resource};
use crate::services::ports::{Operations, part};
use crate::state::Snapshot;
use crate::worker::exchanges;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const IMAGE: &str = "image";

pub(super) const IDENTITY: &str = "identity";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Planned {
    pub refused: Vec<(Address, DeploymentError)>,
    pub is_docker_used: bool,
    pub report: Plan,
    unchanged: BTreeSet<Address>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn here(part: Option<Segment>) -> Address { machine(&literal!(Name, LOCAL), part) }

impl LocalEnvironment<'_> {
    // --- [CHANGES]

    pub(super) fn graph(&self, state: &Arc<Snapshot>, is_docker_used: bool, unchanged: &BTreeSet<Address>) -> Result<Graph<Address, Value>, DeploymentError> {
        let nothing = BTreeSet::new();
        let mut changes = Changes::new(&nothing, Arc::clone(state));
        if self.lifetime != Lifetime::Command {
            let engine = (!self.scopes().is_empty()).then(|| here(None));
            engine.iter().for_each(|engine| _ = changes.add(engine.clone(), Action::Update, []));
            changes.add(here(Some(Segment::Daemons)), Action::Update, engine);
        }
        if self.lifetime == Lifetime::Kept {
            changes.add(here(Some(Segment::Release)), Action::Remove, []);
        }
        if is_docker_used {
            self.services(&mut changes, state);
        }
        if self.lifetime == Lifetime::Session && is_docker_used {
            self.apps(&mut changes, state)?;
        }
        let kept = changes.ordered.values_mut().filter(|change| unchanged.contains(&change.address));
        kept.for_each(|change| change.action = Action::Keep);
        let (graph, _) = changes.graph().map_err(|invalid| DeploymentError::Unsupported { target: literal!(Name, LOCAL), reason: invalid.to_string() })?;
        Ok(graph)
    }

    fn services(&self, changes: &mut Changes<'_>, state: &Snapshot) {
        let (runtime, services, instances) = (here(Some(Segment::Runtime)), here(Some(Segment::Services)), &self.resources.instances);
        changes.add(runtime.clone(), Action::Update, []);
        changes.add(services.clone(), Action::Update, [runtime]);
        let parts = instances.iter().map(|instance| instance.address().child(Segment::Runtime)).chain(self.resources.containers.iter().map(|container| (&container.id).into()));
        parts.for_each(|part| changes.add(part, Action::Update, []).part_of = Some(services.clone()));
        instances.iter().for_each(|instance| changes.contents(instance, instances));
        let relayed = instances.iter().filter(|instance| self.lifetime != Lifetime::Kept && exchanges(*instance, &state.contents.record)).map(Instance::address).collect::<Vec<_>>();
        if !relayed.is_empty() {
            changes.add(Segment::Daemon(literal!(Name, OUTBOX_RELAY)).into(), Action::Run, relayed);
        }
    }

    fn apps(&self, changes: &mut Changes<'_>, state: &Snapshot) -> Result<(), DeploymentError> {
        let dependencies = self.resources.dependencies(self.document);
        let runtime = here(Some(Segment::Runtime));
        changes.apps(&dependencies, self.document.apps.iter().map(|app| (app, vec![runtime.clone()], |_: &Name| true)));
        for declared in &self.document.apps {
            let artifacts = app(declared, Segment::Artifacts);
            changes.ordered.get_mut(&artifacts).into_iter().for_each(|change| drop(change.outputs.insert(IMAGE.to_owned(), Output::of::<String>())));
            for (name, process) in declared.processes().filter(|(_, process)| process.run.is_task()) {
                let (work, producers) = self.task(declared, process, &dependencies)?;
                let identities = producers.into_iter().filter(|producer| changes.ordered.contains_key(producer)).collect::<Vec<_>>();
                for producer in &identities {
                    changes.ordered.get_mut(producer).into_iter().for_each(|change| drop(change.outputs.insert(IDENTITY.to_owned(), Output::of::<String>())));
                }
                let image = matches!(process.run, Trigger::Release).then(|| (IMAGE.to_owned(), Input::of::<String>(artifacts.clone(), IMAGE)));
                let inputs = identities.into_iter().map(|producer| (producer.to_string(), Input::of::<String>(producer, IDENTITY))).chain(image).collect();
                let address = app(declared, Segment::Process(name.clone()));
                if let Some(change) = changes.ordered.remove(&address) {
                    let basis = state.record(&address).and_then(Requests::basis);
                    changes.ordered.insert(address, Change { work, inputs, basis, recorded: true, ..change });
                }
            }
            let processes = declared.processes().map(|(name, _)| app(declared, Segment::Process(name.clone())));
            changes.add(app(declared, Segment::Release), Action::Remove, processes);
        }
        changes.add(here(Some(Segment::Release)), Action::Remove, [runtime]);
        let released = changes.all(|segments| matches!(segments, [Segment::App(_), Segment::Release]));
        changes.follow(&here(Some(Segment::Release)), released);
        Ok(())
    }

    fn task(&self, app: &App, process: &Process, dependencies: &Dependencies) -> Result<(Value, Vec<Address>), DeploymentError> {
        let instances = &self.resources.instances;
        if let Trigger::Seed(key) = &process.run {
            let bound = Bindings::new(instances);
            let bound = bound.get(app, key).ok().flatten().and_then(|binding| if let Binding::Service(row) = binding { Some(row.share.owner.clone()) } else { None });
            return Ok((Value::Null, Vec::from_iter(bound)));
        }
        let settings = inherited(app).ok().map(|settings| settings.into_iter().map(|(name, value)| (name.to_string(), OsString::into_encoded_bytes(value))).collect::<BTreeMap<_, _>>());
        let owners = instances.iter().flat_map(|instance| &instance.shares).map(|share| &share.owner).collect::<BTreeSet<_>>();
        let needed = dependencies.links().iter().filter(|link| link.relation == Relation::Needs && link.from == Address::from(&app.id) && owners.contains(&link.to));
        Ok((fingerprint(&(process, settings))?.into(), needed.map(|link| link.to.clone()).collect()))
    }

    // --- [REPORTS]

    pub(super) async fn planned(&self, state: &Arc<Snapshot>) -> Result<Planned, DeploymentError> {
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
        let (supervised, reached, inputs) = tokio::join!(self.supervision(), Box::pin(observing), self.schemas());
        let ((install, daemons), (needed, restarted, agent, engine)) = both(supervised, reached)?;
        let runtime = local::guest(LIMA_INSTANCE, &needed, &restarted).into_iter().chain(local::supervised(Resource::Daemon, &agent)).collect::<Vec<_>>();
        let is_docker_used = self.needs_docker() || runtime.iter().any(Effect::is_changing) || engine.as_ref().is_some_and(|(.., observed)| self.owns_objects(observed));
        let (services, unresolved) = self.resolved(&inputs.0);
        let mut refused = inputs.1.into_iter().chain(unresolved).collect::<Vec<_>>();
        let mut effects = BTreeMap::from([(here(None), install.iter().flat_map(local::installed).collect()), (here(Some(Segment::Daemons)), local::supervised(Resource::Daemon, &daemons))]);
        if is_docker_used {
            effects.insert(here(Some(Segment::Runtime)), runtime);
        }
        if let Some((docker, daemon, observed)) = engine.as_ref().filter(|_| is_docker_used) {
            let record = state.contents.record.clone();
            let (_, _, Operations { plan, units, unread, .. }) = self.operations(&services, (docker, daemon), observed.clone(), record, &services.reserved_ports()).await?;
            refused.extend(unread);
            let owner = |name: &str| units.get(name).map_or_else(|| here(Some(Segment::Services)), part);
            effects.extend(grouped::<_, _, Vec<_>>(plan.steps.iter().map(|step| (owner(step.change.resources().first().name()), [Effect::from(&step.change)]))));
        }
        effects.retain(|_, held| !held.is_empty());
        let unchanged = effects.iter().filter(|(_, held)| !held.iter().any(Effect::is_changing)).map(|(address, _)| address.clone()).collect();
        let shown = self.graph(state, is_docker_used, &unchanged)?;
        let report = Plan::local(document, &self.resources, (shown, effects), engine.as_ref().map(|(.., observed)| observed))?;
        Ok(Planned { refused, is_docker_used, report, unchanged })
    }

    fn owns_objects(&self, observed: &Observation) -> bool {
        let networks = observed.networks.iter().map(|network| network.labels.as_ref());
        let mut labels = networks.chain(observed.volumes.iter().map(|volume| Some(&volume.labels)));
        !observed.containers.is_empty() || labels.any(|labels| labelled(labels, Label::Project) == Some(self.project.name.as_str()))
    }
}

impl Planned {
    pub(super) fn idle(&self) -> BTreeSet<Address> { self.unchanged.iter().filter(|address| [here(None), here(Some(Segment::Daemons))].contains(address)).cloned().collect() }
}
