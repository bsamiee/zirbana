use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use bollard::models::{ContainerStateStatusEnum, HealthStatusEnum};
use itertools::{Either, Itertools};
use serde::Serialize;
use serde_with::{DisplayFromStr, serde_as};
use zirbana::app::App;
use zirbana::app::process::{Lifecycle, Ready};
use zirbana::backups::Backups;
use zirbana::daemon::{Daemon, Supervision};
use zirbana::diagnostics::SourceMap;
use zirbana::environment::Environment;
use zirbana::names::{Name, VariableName};
use zirbana::overrides::{DataOwner, ExternalEndpoint, SchemaAuthority};
use zirbana::project::Document;
use zirbana::provider::ProviderName;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Producer, RecordedAddress, Segment};
use zirbana::route::Addressed;
use zirbana::values::View;
use zirbana::volume::Storage;
use zirbana::{app::source::Source, container::Container};
use zirbana::{errors::grouped, hosting::ServiceKind};
use zirbana_build::Sources;
use zirbana_docker::projects::Observation;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{ServiceEngine, interface};
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::dependencies::Dependencies;
use zirbana_placement::placement::{Intent, Placement};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::resources::{Resources, Run, runs};
use zirbana_placement::scheduling::Choice;
use zirbana_placement::selection::{Role, Selection};
use zirbana_placement::services::{Hosting, Instance, ServicePlacement, Share, ShareKind};
use zirbana_provisioning::graph::{Graph, Reason, Wait};
use zirbana_registry::PinnedImage;
use zirbana_service_manager::supervision::{Restart, Start};
use zirbana_state::records::Fingerprint;

use self::local::observed;
use crate::application::artifacts::{Artifact, Supply};
use crate::application::image::Builds;
use crate::continuity::{Coverage, Selector};
use crate::definition::disclosure::{Kept, Withheld};
use crate::definition::{Definition, EvaluationError};
use crate::errors::{ErrorReport, Recovery};
use crate::grants::imports::ImportReport;
use crate::host::ownership::ServiceRole;
use crate::plan::inventory::{Inventory, Unresolved};
use crate::plan::notes::{MissingArchive, Note};
use crate::plan::rollouts::Rollout;
use crate::plan::values::Inputs;
use crate::services::postgres::queues;
use crate::services::postgres::schemas::SchemaInputs;
use crate::services::readiness;
use crate::state::release::Schema;
use crate::state::work::sessions::HostAction;
use crate::state::work::{Disclosed, Infrastructure, Work};
use crate::{DeploymentError, FailureClass};

// --- [MODULES] -------------------------------------------------------------------------

mod display;
pub mod local;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PLANS]

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Plan {
    pub backend: Name,
    #[serde(skip)]
    pub executable: Option<Kept<Box<crate::plan::Executable>>>,
    pub environment: Name,
    #[serde(skip)]
    pub graph: Option<Kept<Graph<Infrastructure>>>,
    pub changes: Option<Graph<Disclosed>>,
    #[serde(rename = "awaitingRestore", skip_serializing_if = "BTreeMap::is_empty")]
    pub awaiting_restore: BTreeMap<Address, BTreeMap<Producer, Wait>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub imports: BTreeMap<RecordedAddress, ImportReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub drift: Option<crate::plan::drift::Report>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub rollouts: BTreeMap<Name, Rollout>,
    pub applications: BTreeMap<Name, Application>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub artifacts: BTreeMap<Name, AppImage>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<Address, Inputs>,
    pub instances: BTreeMap<Name, Service>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub volumes: Vec<Volume>,
    pub containers: Vec<Withheld<Container<Lifecycle<NonZero<u16>>, Option<Id<{ Kind::Machine }>>>>>,
    pub daemons: Vec<Withheld<Daemon<Supervision<Start, Restart, NonZero<u16>>, zirbana_service_manager::supervision::Scope, Option<Id<{ Kind::Machine }>>>>>,
    #[serde(flatten)]
    pub scope: Scope,
}

#[derive(Debug, thiserror::Error)]
#[error("the plan for `{}` has unresolved parts{}", _0.environment, _0.unsettled().format_with("", |reason, out| out(&format_args!("\n{reason}"))))]
pub struct PartialPlan(pub Box<Plan>);

impl From<PartialPlan> for DeploymentError {
    fn from(partial: PartialPlan) -> Self {
        let plan = &partial.0;
        let next = plan.inventory().and_then(|_| plan.failures().find_map(|failure| failure.advice_within(Some(&plan.environment))));
        let diagnostics = plan.failures().flat_map(Self::diagnostics).collect();
        let unresolved = plan.inventory().into_iter().flat_map(Inventory::unresolved).map(|unresolved| unresolved.class);
        let class = plan.failures().map(Self::class).chain(unresolved).min().unwrap_or(FailureClass::Refused);
        Self::raised(Recovery { class, next: next.map(Into::into), diagnostics }, partial)
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Volume {
    pub id: Id<{ Kind::Volume }>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub on: BTreeSet<ComputeTarget>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub storage: Option<Storage>,
}

#[serde_as]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(tag = "scope", rename_all = "lowercase")]
pub enum Scope {
    Local {
        exec: BTreeMap<Name, Vec<Name>>,
        observed: Option<BTreeMap<String, ObservedContainer>>,
        #[serde_as(as = "Vec<ErrorReport>")]
        #[serde(skip_serializing_if = "Vec::is_empty")]
        #[schemars(with = "Vec<String>")]
        failures: Vec<DeploymentError>,
    },
    Named {
        #[serde(skip_serializing_if = "Selection::is_empty")]
        selection: Selection,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        choices: BTreeMap<Address, Choice>,
        basis: Option<Fingerprint>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        schemas: Vec<Schema>,
        ingress: Option<Box<Withheld<zirbana::route::Ingress>>>,
        #[serde(flatten)]
        archiving: Option<Box<Archiving>>,
        routes: Vec<Addressed>,
        #[serde_as(as = "Vec<DisplayFromStr>")]
        #[schemars(with = "Vec<String>")]
        images: Vec<PinnedImage>,
        #[serde(flatten)]
        inventory: Box<Inventory>,
    },
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Archiving {
    pub backup: Withheld<Backups>,
    #[serde(rename = "backupCoverage")]
    pub coverage: Coverage,
}

impl Plan {
    #[must_use]
    pub const fn inventory(&self) -> Option<&Inventory> {
        match &self.scope {
            Scope::Named { inventory, .. } => Some(inventory),
            Scope::Local { .. } => None,
        }
    }

    #[must_use]
    pub fn notes(&self) -> &[Note] { self.inventory().map_or(&[], |inventory| &inventory.notes) }

    pub(crate) fn failures(&self) -> impl Iterator<Item = &DeploymentError> {
        let (unscheduled, failures) = match &self.scope {
            Scope::Local { failures, .. } => (None, failures),
            Scope::Named { inventory, .. } => (inventory.unscheduled.as_ref(), &inventory.failures),
        };
        unscheduled.into_iter().chain(failures)
    }

    pub(crate) fn map_failures(&mut self, map: impl Fn(DeploymentError, &Name) -> DeploymentError) {
        let apply = |failure| map(failure, &self.environment);
        let failures = match &mut self.scope {
            Scope::Local { failures, .. } => failures,
            Scope::Named { inventory, .. } => {
                inventory.unscheduled = inventory.unscheduled.take().map(apply);
                &mut inventory.failures
            }
        };
        *failures = core::mem::take(failures).into_iter().map(apply).collect();
    }

    #[must_use]
    pub fn is_partial(&self) -> bool { self.unsettled().next().is_some() }

    pub(crate) fn unsettled(&self) -> impl Iterator<Item = String> {
        let (failures, inventory) = match &self.scope {
            Scope::Local { failures, .. } => (failures.as_slice(), None),
            Scope::Named { inventory, .. } => (inventory.unscheduled.as_slice(), Some(inventory)),
        };
        let unread = inventory.into_iter().flat_map(|inventory| inventory.unresolved()).map(|Unresolved { address, reason, .. }| match address {
            Some(address) => format!("`{address}`: {reason}"),
            None => reason,
        });
        let is_local = inventory.is_none();
        let changes = self.graph.iter().filter(move |_| is_local).flat_map(|Kept(graph)| graph.iter());
        let overridden = changes.filter_map(|change| if let Work::Effects(effects) = &change.work { effects.0.get(&HostAction::Overridden) } else { None }).flatten();
        let overridden = overridden.map(|subject| format!("{subject} is {}", HostAction::Overridden));
        let archives = self.backup_unavailable().then(|| "scheduled backups need durable data on a machine of this environment".to_owned());
        let failures = failures.iter().map(|failure| Report::new(failure).to_string());
        failures.chain(unread).chain(overridden).chain(self.unconnected().map(|error| Report::new(error).to_string())).chain(archives)
    }

    pub(crate) fn resolved(self) -> Result<Self, DeploymentError> { if self.is_partial() { Err(PartialPlan(Box::new(self)).into()) } else { Ok(self) } }

    pub(crate) fn backup_unavailable(&self) -> bool { matches!(&self.scope, Scope::Named { archiving: Some(archiving), .. } if archiving.backup.schedule.is_some() && archiving.coverage.is_empty()) }

    fn selected_apps(&self) -> impl Iterator<Item = (&Name, &Application)> {
        match &self.scope {
            Scope::Named { selection, .. } if !selection.is_empty() => Either::Left(selection.0.iter().filter_map(|(address, member)| match address.segments() {
                [Segment::App(name)] if member.role == Role::Included => self.applications.get_key_value(name),
                _ => None,
            })),
            Scope::Named { .. } | Scope::Local { .. } => Either::Right(self.applications.iter()),
        }
    }

    fn described(&self) -> impl Iterator<Item = (&Address, &[Id<{ Kind::App }>])> {
        let changes = self.graph.iter().flat_map(|Kept(graph)| graph.changes()).filter(|change| matches!(&change.reason, Reason::Declared(fields) if fields.contains("api")));
        let described = changes.filter_map(|change| match change.address.segments() {
            [Segment::App(app), Segment::Process(process)] => Some((&change.address, self.applications.get(app)?.processes.get(process)?.callers.as_slice())),
            _ => None,
        });
        described.filter(|(_, callers)| !callers.is_empty())
    }

    fn unconnected(&self) -> impl Iterator<Item = &PlanError> {
        self.selected_apps().flat_map(|(_, app)| {
            let needs = app.resources.values().filter_map(|need| match &need.supplier {
                Supplier::Unresolved { unresolved } => Some(unresolved),
                Supplier::Service { .. } | Supplier::Process { .. } | Supplier::Endpoint { .. } | Supplier::Granted { .. } => None,
            });
            needs.chain(app.processes.values().filter_map(|process| process.unavailable.as_ref()))
        })
    }

    pub(crate) fn record_inputs(&mut self, state: Option<Fingerprint>, builds: &Builds<'_>, definitions: &SchemaInputs) {
        if let Scope::Named { basis, schemas, .. } = &mut self.scope {
            *basis = state;
            *schemas = definitions.digests().collect();
        }
        let stated = builds.artifacts.iter().filter(|(_, artifact)| !matches!(artifact, Artifact::Transfer { images, .. } if images.is_empty()));
        self.artifacts = stated.map(|(app, artifact)| (app.clone(), artifact.into())).collect();
    }

    pub(crate) fn expect(&mut self, rollouts: BTreeMap<Name, Rollout>, refused: Vec<DeploymentError>, unread: Vec<Note>) {
        if let Scope::Named { inventory, .. } = &mut self.scope {
            inventory.notes.extend(unread);
            inventory.failures.extend(rollouts.iter().filter_map(|(app, rollout)| rollout.refusal(app)).map(DeploymentError::from).chain(refused));
        }
        self.rollouts = rollouts;
    }

    pub(crate) fn joining_builders(&self) -> impl Iterator<Item = &Address> {
        let meshed = self.inventory().filter(|inventory| inventory.mesh.is_some());
        meshed.into_iter().flat_map(|inventory| &inventory.notes).filter_map(|note| if let Note::OrderedBuilder { pool, .. } = note { Some(pool) } else { None })
    }

    pub(crate) fn note(&mut self, notes: impl IntoIterator<Item = Note>) {
        if let Scope::Named { inventory, .. } = &mut self.scope {
            inventory.notes.extend(notes);
        }
    }

    pub(crate) fn propose(&mut self, proposed: Graph<Infrastructure>) { (self.changes, self.graph) = (Some(Disclosed::graph(proposed.clone())), Some(Kept(proposed))); }

    pub(crate) fn unresolved(mut self, unread: Vec<DeploymentError>) -> Self {
        if let Scope::Local { failures, .. } = &mut self.scope {
            *failures = unread;
        }
        self
    }

    pub fn local(document: &Document, (resources, dependencies): (&Resources, &Dependencies), changes: Graph<Infrastructure>, seen: Option<&Observation>, inputs: BTreeMap<Address, Inputs>) -> Self {
        let runs = runs(&document.apps).map(|run| Run { on: BTreeMap::new(), ..run });
        let needed = |app: &App| {
            let needed = dependencies.command_resources(app);
            resources.instances.iter().filter(|instance| needed.contains(&instance.address())).map(Instance::name).cloned().collect()
        };
        let exec = document.apps.iter().map(|app| (app.id.name().clone(), needed(app))).collect();
        let scope = Scope::Local { exec, observed: seen.map(observed), failures: Vec::new() };
        let hosting = |&engine: &_| Hosting::self_hosted(engine, BTreeSet::new());
        let mut plan = Self::new((document, None), resources, runs, (|()| None, |()| BTreeSet::new()), hosting, (scope, inputs));
        plan.propose(changes);
        plan
    }

    #[must_use]
    pub fn named<'image>(
        (document, environment): (&Document, &Environment),
        placement: &Placement,
        images: impl IntoIterator<Item = &'image PinnedImage>,
        inventory: Inventory,
        inputs: BTreeMap<Address, Inputs>,
    ) -> Self {
        let runs = placement.processes.iter().map(|run| Run { on: run.on.machines().map(|(machine, copies)| (machine.clone(), copies)).collect(), ..run.clone() });
        let decided = (placement.selection.clone(), placement.choices.clone());
        Self::project(
            (document, environment),
            (&placement.resources, &placement.routes),
            runs,
            decided,
            images,
            (inventory, inputs),
            (|on| Some(on.clone()), |on| on.iter().cloned().collect(), BTreeSet::clone),
        )
    }

    pub(crate) fn unplaced<'image>(
        (document, environment): (&Document, &Environment),
        intent: &Intent,
        images: impl IntoIterator<Item = &'image PinnedImage>,
        inventory: Inventory,
        inputs: BTreeMap<Address, Inputs>,
    ) -> Self {
        let runs = intent.processes.iter().map(|run| Run { on: BTreeMap::new(), ..run.clone() });
        Self::project((document, environment), (&intent.resources, &intent.routes), runs, <_>::default(), images, (inventory, inputs), (|_| None, |_| BTreeSet::new(), |_| BTreeSet::new()))
    }

    fn project<'image, M: Clone, Members: Clone, V>(
        (document, environment): (&Document, &Environment),
        (resources, routes): (&Resources<M, Hosting<Members>, V>, &[Addressed]),
        runs: impl IntoIterator<Item = Run<BTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>>>,
        (selection, choices): (Selection, BTreeMap<Address, Choice>),
        images: impl IntoIterator<Item = &'image PinnedImage>,
        (mut inventory, inputs): (Inventory, BTreeMap<Address, Inputs>),
        (machine, members, mounted): (impl Fn(&M) -> Option<Id<{ Kind::Machine }>>, impl Fn(&Members) -> BTreeSet<Id<{ Kind::Machine }>>, impl Fn(&V) -> BTreeSet<ComputeTarget>),
    ) -> Self {
        let excluded = inventory.excluded_operators().next().is_some();
        inventory.notes.extend(excluded.then_some(Note::ClosedSsh));
        let coverage = inventory.coverage.take().unwrap_or_else(|| Coverage::of(&resources.instances, environment, None));
        let missing = match &environment.backup {
            None => Some(MissingArchive::Destination),
            Some(policy) if policy.schedule.is_none() => Some(MissingArchive::Schedule),
            Some(_) => None,
        };
        let durable = coverage.databases.iter().cloned().map(Selector::Database).chain(coverage.resources.iter().cloned().map(Selector::Resource));
        inventory.notes.extend(missing.into_iter().flat_map(|archive| durable.clone().map(move |data| Note::Unarchived { data, archive })));
        inventory.notes.extend(coverage.excluded.iter().cloned().map(|data| Note::ExcludedData { data }));
        let no_retention = environment.backup.as_ref().is_some_and(|backup| backup.schedule.is_some() && backup.deletion.is_none());
        inventory.notes.extend(no_retention.then_some(Note::WithoutRetention));
        let scope = Scope::Named {
            selection,
            choices,
            routes: routes.to_vec(),
            images: images.into_iter().cloned().sorted_by_cached_key(PinnedImage::to_string).collect(),
            inventory: Box::new(inventory),
            ingress: environment.ingress.clone().map(|ingress| Box::new(ingress.into())),
            basis: None,
            schemas: Vec::new(),
            archiving: environment.backup.clone().map(|backups| Box::new(Archiving { backup: backups.into(), coverage })),
        };
        let hosting = |hosting: &_| match hosting {
            Hosting::Machines { engine, on } => Hosting::Machines { engine: *engine, on: members(on) },
            Hosting::Provider { offering, major } => Hosting::Provider { offering: offering.clone(), major: *major },
            Hosting::Unserved(engine) => Hosting::Unserved(*engine),
        };
        Self::new((document, Some(environment)), resources, runs, (machine, mounted), hosting, (scope, inputs))
    }

    fn new<M: Clone, H: Clone, V>(
        (document, environment): (&Document, Option<&Environment>),
        resources: &Resources<M, H, V>,
        runs: impl IntoIterator<Item = Run<BTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>>>,
        (machine, mounted): (impl Fn(&M) -> Option<Id<{ Kind::Machine }>>, impl Fn(&V) -> BTreeSet<ComputeTarget>),
        hosting: impl Fn(&H) -> Hosting<BTreeSet<Id<{ Kind::Machine }>>>,
        (scope, inputs): (Scope, BTreeMap<Address, Inputs>),
    ) -> Self {
        let bindings = Bindings::new(&resources.instances);
        let mut runs = grouped::<_, _, Vec<_>>(runs.into_iter().map(|run| (run.process.app.clone(), [run])));
        let view = View { document, environment };
        let applications = document.apps.iter().filter_map(|app| Some((app.id.name().clone(), application(view, app, runs.remove(&app.id)?, &bindings)))).collect();
        let proxy = resources.instances.iter().find(|instance| instance.category == ServiceKind::ReverseProxy).filter(|_| environment.is_none()).map(Instance::name);
        let instances = resources.instances.iter().map(|instance| (instance.name().clone(), service(instance, hosting(&instance.hosting), environment.is_none(), proxy)));
        let containers = resources.containers.iter().map(|container| Container { on: machine(&container.on), ..container.clone() }.into());
        let daemons = resources.daemons.iter().map(|daemon| Daemon { on: machine(&daemon.on), ..daemon.clone() }.into());
        let volumes = resources.volumes.iter().map(|volume| Volume { id: volume.id.clone(), on: mounted(&volume.on), storage: volume.storage.clone() });
        let volumes = volumes.collect();
        Self {
            backend: document.backend.clone(),
            executable: None,
            environment: environment.map_or_else(|| zirbana::literal!(Name, zirbana::reference::LOCAL), |environment| environment.id.name().clone()),
            graph: None,
            changes: None,
            awaiting_restore: BTreeMap::new(),
            imports: BTreeMap::new(),
            drift: None,
            rollouts: BTreeMap::new(),
            applications,
            artifacts: BTreeMap::new(),
            inputs,
            instances: instances.collect(),
            volumes,
            containers: containers.collect(),
            daemons: daemons.collect(),
            scope,
        }
    }
}

// --- [WORKLOADS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum AppImage {
    Build {
        capture: String,
        sources: BTreeMap<String, BuildSource>,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        builders: BTreeMap<String, String>,
    },
    Copy {
        from: String,
    },
    Image {
        image: String,
    },
    Open {
        reason: String,
    },
    Transfer {
        images: BTreeMap<Name, MachineImage>,
    },
}

impl From<&Artifact> for AppImage {
    fn from(artifact: &Artifact) -> Self {
        match artifact {
            Artifact::Build { sources: None, .. } => Self::Open { reason: "only a builder can say what its base images and remote files are, and none answers yet".to_owned() },
            Artifact::Build { capture, sources: Some(sources), former, choice, .. } => {
                let former = former.iter().flat_map(Sources::iter).collect::<BTreeMap<_, _>>();
                let sources = sources.iter().map(|(input, pin)| {
                    let former = former.get(input).filter(|former| **former != pin).map(ToString::to_string);
                    (input.to_owned(), BuildSource { pin: pin.to_string(), former })
                });
                Self::Build { capture: capture.digest().to_string(), sources: sources.collect(), builders: choice.builders.clone() }
            }
            Artifact::Copy { from, .. } => Self::Copy { from: from.to_string() },
            Artifact::Image { image, .. } => Self::Image { image: image.to_string() },
            Artifact::Open { waits_for, .. } => Self::Open { reason: waits_for.to_string() },
            Artifact::Transfer { images, .. } => Self::Transfer { images: images.iter().map(|(machine, supply)| (machine.clone(), supply.into())).collect() },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct BuildSource {
    pub pin: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub former: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct MachineImage {
    pub image: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<Name>,
}

impl From<&Supply> for MachineImage {
    fn from(supply: &Supply) -> Self { Self { image: supply.image.to_string(), from: supply.holder.as_ref().map(|holder| holder.machine.clone()) } }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Application {
    pub source: String,
    pub access: Option<&'static str>,
    pub resources: BTreeMap<String, Resource>,
    pub processes: BTreeMap<Name, Process>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Resource {
    pub address: Address,
    pub category: ServiceKind,
    pub role: Option<String>,
    pub variables: Vec<VariableName>,
    #[serde(flatten)]
    pub supplier: Supplier,
}

#[serde_as]
#[derive(Debug, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(untagged)]
pub enum Supplier {
    #[display("on {instance}")]
    Service { instance: Name, owner: Address },
    #[display("from {process}")]
    Process { process: ProcessReference },
    #[display("at an endpoint of {owner}")]
    Endpoint { owner: DataOwner, account: Option<ProviderName>, schema: SchemaAuthority },
    #[display("granted as {contract}")]
    Granted { contract: RecordedAddress },
    #[display("unresolved ({unresolved})")]
    Unresolved {
        #[serde_as(as = "ErrorReport")]
        #[schemars(with = "String")]
        unresolved: PlanError,
    },
}

#[serde_as]
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Process {
    #[serde(flatten)]
    pub run: Run<BTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub callers: Vec<Id<{ Kind::App }>>,
    #[serde_as(as = "Option<ErrorReport>")]
    #[schemars(with = "Option<String>")]
    pub unavailable: Option<PlanError>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ObservedContainer {
    #[schemars(with = "Option<String>")]
    pub status: Option<ContainerStateStatusEnum>,
    #[schemars(with = "Option<String>")]
    pub health: Option<HealthStatusEnum>,
    pub exit_code: Option<i64>,
    pub ports: BTreeMap<String, Vec<core::net::SocketAddr>>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct Service {
    #[serde(flatten)]
    pub instance: Instance<Hosting<BTreeSet<Id<{ Kind::Machine }>>>>,
    pub major: Option<NonZero<u16>>,
    pub bridge: BTreeMap<NonZero<u16>, String>,
    pub proxy: Option<Name>,
    pub ready: BTreeMap<NonZero<u16>, Ready<NonZero<u16>>>,
    pub roles: BTreeMap<String, BTreeMap<&'static str, Vec<String>>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn application<'definition, P>(view: View<'definition>, app: &'definition App, runs: Vec<Run<BTreeMap<Id<{ Kind::Machine }>, NonZero<usize>>>>, bindings: &Bindings<'definition, P>) -> Application {
    let (source, access) = match &app.source {
        Source::Files(files) => (format!("files at {}", files.folder.display()), "loopback"),
        Source::Base(base) => (format!("build at {}", base.folder().display()), "bridge"),
        Source::Dockerfile(source) => (format!("Dockerfile at {}", source.path.display()), "bridge"),
        Source::Image(image) => (image.reference.to_string(), "bridge"),
    };
    let resources = bindings.resolve(view, app).filter_map(|(key, need, binding)| {
        let supplier = match binding {
            Ok(Binding::Service(binding)) => Supplier::Service { instance: binding.instance.name().clone(), owner: binding.share.owner.clone() },
            Ok(Binding::Process(process)) => Supplier::Process { process: process.clone() },
            Ok(Binding::Endpoint(ExternalEndpoint { owner, account, schema, .. })) => Supplier::Endpoint { owner: owner.clone(), account: account.clone(), schema: *schema },
            Ok(Binding::Granted(contract)) => Supplier::Granted { contract: contract.clone() },
            Err(unresolved) => Supplier::Unresolved { unresolved },
        };
        let variables = need.fields.into_iter().map(|field| field.variable).collect();
        Some((key.to_string(), Resource { address: app.address(key)?, category: need.kind, role: need.interface.role().map(str::to_owned), variables, supplier }))
    });
    let processes = runs.into_iter().map(|run| {
        let (entry, unavailable) = run.command(&app.source).map_or_else(|error| (None, Some(error)), |entry| (entry, None));
        let callers = view.document.callers(&run.process).map(|app| app.id.clone()).collect();
        (run.process.process.clone(), Process { run: Run { entry, ..run }, callers, unavailable })
    });
    Application { source, access: view.environment.is_none().then_some(access), resources: resources.collect(), processes: processes.collect() }
}

// --- [POSITIONS]

impl Definition {
    #[must_use]
    pub fn with_source(&self, error: DeploymentError) -> DeploymentError { self.with_source_in(error, None) }

    pub(crate) fn with_source_in(&self, error: DeploymentError, environment: Option<&Name>) -> DeploymentError { locate(error, self.document(), self.positions(), environment) }
}

pub(crate) fn locate(error: DeploymentError, document: &Document, positions: &SourceMap, within: Option<&Name>) -> DeploymentError {
    error.map_leaves(within, &|leaf, within| match leaf.into_source::<PartialPlan>() {
        Ok(PartialPlan(mut plan)) => {
            plan.map_failures(|failure, environment| locate(failure, document, positions, Some(environment)));
            PartialPlan(plan).into()
        }
        Err(DeploymentError::Refused { refusals, environment }) => {
            let environment = environment.as_ref().or(within).and_then(|name| document.environment(name));
            EvaluationError::Refused(positions.locate(document, environment, refusals)).into()
        }
        Err(leaf) => leaf,
    })
}

// --- [REPORTS]

fn service<H: Clone>(instance: &Instance<H>, hosting: Hosting<BTreeSet<Id<{ Kind::Machine }>>>, local: bool, proxy: Option<&Name>) -> Service {
    let (name, engine) = (instance.name(), hosting.engine());
    let proxied = interface(instance.category).is_proxied;
    let bridge = engine.filter(|_| local && !proxied).into_iter().flat_map(|engine| iter::zip(engine.ports(), ServiceRole::of(engine))).map(|(&port, role)| (port, role.alias(name))).collect();
    let roles = instance.shares.iter().filter(|_| engine == Some(ServiceEngine::Postgres)).map(|share| (share.native_name.clone(), roles(share))).collect();
    let major = hosting.major();
    Service { instance: Instance { hosting, ..instance.clone() }, major, bridge, proxy: proxy.filter(|_| proxied).cloned(), ready: engine.map_or_else(BTreeMap::new, readiness), roles }
}

fn roles(share: &Share) -> BTreeMap<&'static str, Vec<String>> {
    let name = &share.native_name;
    let mut relays = queues::roles(share);
    let migrator = matches!(share.kind, ShareKind::Database { structure: Some(_), .. }).then(|| engine_role(name, EngineRole::Migrator));
    let single = [("writer", Some(name.clone())), ("reader", Some(engine_role(name, EngineRole::Reader))), ("migration", migrator), ("mover", relays.next())];
    single.map(|(purpose, role)| (purpose, role.into_iter().collect())).into_iter().chain([("senders", relays.collect::<Vec<_>>())]).filter(|(_, roles)| !roles.is_empty()).collect()
}
