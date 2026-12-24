use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;

use bollard::models::{ContainerSummary, ContainerSummaryStateEnum};
use futures::TryStreamExt;
use hmac_sha256::Hash;
use oci_spec::image::Digest;
use serde::{Deserialize, Serialize};
use tokio_util::io::ReaderStream;
use zirbana::app::source::Source;
use zirbana::machine::Capacity;
use zirbana::names::Name;
use zirbana::project::{Document, Version};
use zirbana::reference::ProcessReference;
use zirbana_docker::Project;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::postgres::POOLER;
use zirbana_placement::services::ServicePlacement;
use zirbana_state::records::Fingerprint;

use super::{Deployment, Proposal, Review, environment, observe};
use crate::application::container::process_name;
use crate::host::{Host, Run};
use crate::inventory::ssh::current;
use crate::journal::{NativeReceipt, OperationOutcome, OperationTarget};
use crate::ownership::{project, unit};
use crate::report::{Plan, Process, Schema, Supplier};
use crate::rollout::Applied;
use crate::state::Snapshot;
use crate::{DeploymentError, hosted};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Executable {
    backend: Name,
    pub(crate) environment: Name,
    engine: String,
    definition: Fingerprint,
    basis: Fingerprint,
    machines: BTreeMap<Name, Machine>,
    managed: BTreeMap<Name, hosted::Change>,
    schemas: Vec<Schema>,
    applications: BTreeMap<Name, Application>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Machine {
    host: String,
    engine: String,
    containers: BTreeMap<String, String>,
    services: BTreeMap<Name, Service>,
    units: BTreeMap<String, Option<String>>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Service {
    image: String,
    volume: Option<String>,
    created: Option<jiff::Timestamp>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Application {
    #[serde(skip_serializing_if = "Option::is_none")]
    capture: Option<Digest>,
    #[serde(skip_serializing_if = "Option::is_none")]
    image: Option<String>,
    connections: BTreeMap<String, Name>,
    dependencies: BTreeMap<String, ProcessReference>,
    processes: BTreeMap<Name, BTreeMap<Name, NonZero<usize>>>,
}

impl Application {
    fn accepts(&self, current: &Self) -> bool {
        self.capture == current.capture
            && self.image.as_ref().is_none_or(|image| current.image.as_ref() == Some(image))
            && (&self.connections, &self.dependencies, &self.processes) == (&current.connections, &current.dependencies, &current.processes)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Executable {
    pub(super) async fn capture(deployment: &Deployment<'_>, plan: &Plan, state: &Snapshot) -> Result<Option<Self>, DeploymentError> {
        let Deployment { operator, named, images, placement, builds, basis, .. } = deployment;
        let (document, host) = (operator.document, operator.host);
        let Some(inventory) = plan.inventory() else { return Ok(None) };
        if document.network.is_some()
            || !named.networks.is_empty()
            || named.assets().next().is_some()
            || !named.retire_machines.is_empty()
            || named.machines.iter().any(|machine| !matches!(machine.capacity, Capacity::Ssh(_)))
            || placement.resources.instances.iter().flat_map(|instance| &instance.shares).any(|share| share.kind.messages().next().is_some())
            || !placement.routes.is_empty()
            || placement.ingress.is_some()
            || state.journal().unsettled().any(|(id, _)| matches!(id.target, OperationTarget::Route(_) | OperationTarget::Ingress { .. } | OperationTarget::Tunnel { .. }))
            || !crate::ingress::retained_backends(state)?.is_empty()
            || !plan.containers.is_empty()
            || !plan.daemons.is_empty()
            || named.backup.is_some()
            || plan.instances.values().any(|service| service.instance.placed.engine().is_some_and(|engine| engine != ServiceEngine::Postgres))
        {
            return Ok(None);
        }
        let project = project(&plan.backend, &plan.environment);
        let machines = inventory
            .machines
            .iter()
            .map(|(name, machine)| {
                let observation = machine.host.as_ref()?;
                let engine = observation.engine()?.to_owned();
                let observed = observation.containers()?;
                let units = machine
                    .services
                    .keys()
                    .flat_map(|id| [None, Some(POOLER)].map(|role| unit(&project, id, role).ok()))
                    .map(|candidate| {
                        let unit = candidate?;
                        let id = observed.get(&unit).map(|held| held.id.clone());
                        Some((unit, id))
                    })
                    .collect::<Option<_>>()?;
                let containers = observed.iter().filter(|(_, container)| container.process.is_some()).map(|(unit, container)| (unit.clone(), container.id.clone())).collect();
                let services = machine.services.iter().map(|(id, service)| (id.clone(), Service { image: service.image.clone(), volume: service.volume.clone(), created: service.created })).collect();
                let key = deployment.machines.get(name)?.connection.host_key().to_openssh().ok()?;
                Some((name.clone(), Machine { host: key, engine, containers, services, units }))
            })
            .collect::<Option<BTreeMap<_, _>>>();
        let Some(machines) = machines else { return Ok(None) };
        let applications = document
            .apps
            .iter()
            .filter_map(|app| Some((app, plan.applications.get(app.id.name())?)))
            .map(|(app, report)| {
                let (capture, image) = match &app.source {
                    Source::Image(source) => (None, Some(images.get(source.reference())?)),
                    Source::Base(_) | Source::Files(_) => builds.planned.get(app.id.name())?.as_ref().map(|planned| (Some(planned.capture.clone()), planned.image()))?,
                };
                let image = image.map(|image| image.reference.clone());
                let connections = report.resources.iter().filter_map(|(key, need)| if let Supplier::Service { instance, .. } = &need.supplier { Some((key.clone(), instance.clone())) } else { None });
                let dependencies = report.resources.iter().filter_map(|(key, need)| if let Supplier::Process { process } = &need.supplier { Some((key.clone(), process.clone())) } else { None });
                let on = |process: &Process| process.run.on.iter().map(|(machine, &copies)| (machine.name().clone(), copies)).collect();
                let processes = report.processes.iter().map(|(id, process)| (id.clone(), on(process))).collect();
                Some((app.id.name().clone(), Application { capture, image, connections: connections.collect(), dependencies: dependencies.collect(), processes }))
            })
            .collect::<Option<BTreeMap<_, _>>>();
        let Some(applications) = applications else { return Ok(None) };
        Ok(Some(Self {
            backend: plan.backend.clone(),
            environment: plan.environment.clone(),
            engine: engine(host).await?,
            definition: Fingerprint::of(document)?,
            basis: *basis,
            machines,
            managed: inventory.managed.clone(),
            schemas: plan.schemas().to_vec(),
            applications,
        }))
    }

    pub async fn apply(&self, run: &Run, document: &Document, host: &Host) -> Result<Applied, DeploymentError> {
        if self.backend != document.backend || self.definition != Fingerprint::of(document)? {
            return Err(self.stale("the backend definition changed"));
        }
        let named = environment(document, &self.environment)?;
        let Proposal { plan, deployment, .. } = run.bounded(async || Box::pin(observe(run, document, named, host, Review::Execute(self))).await).await?;
        match deployment {
            Some(deployment) => Box::pin(crate::apply::apply(run, plan, deployment, None)).await,
            None => Err(DeploymentError::PartialPlan(Box::new(plan))),
        }
    }

    pub(super) fn capture_of(&self, app: &Name) -> Option<Digest> { self.applications.get(app)?.capture.clone() }

    fn stale(&self, reason: impl core::fmt::Display) -> DeploymentError {
        DeploymentError::Unsupported { target: self.environment.clone(), reason: format!("the saved plan no longer applies because {reason}") }
    }

    pub(crate) fn require_ssh(&self, machine: &Name, host_key: &str) -> Result<(), DeploymentError> {
        self.machines.get(machine).is_some_and(|held| held.host == host_key).ok_or_else(|| self.stale(format_args!("the SSH host for {machine} changed")))
    }

    pub(crate) fn require_machine(&self, machine: &Name, identity: Option<&str>) -> Result<(), DeploymentError> {
        self.machines.get(machine).is_some_and(|held| Some(held.engine.as_str()) == identity).ok_or_else(|| self.stale(format_args!("the Docker engine on {machine} changed")))
    }

    pub(crate) fn running_services(&self, machine: &Name, project: &Project, containers: &[ContainerSummary]) -> Result<BTreeMap<String, String>, DeploymentError> {
        let expected = &self.machines.get(machine).ok_or_else(|| self.stale(format_args!("machine {machine} is missing")))?.units;
        let running = current(project, containers)
            .filter(|(name, held)| expected.contains_key(name.as_ref()) && held.state == Some(ContainerSummaryStateEnum::RUNNING))
            .filter_map(|(name, held)| Some((name.into_owned(), held.id.clone()?)))
            .collect::<BTreeMap<_, _>>();
        if let Some(name) = expected.keys().find(|name| !running.contains_key(*name)) {
            return Err(self.stale(format_args!("{name} on {machine} is missing or stopped")));
        }
        Ok(running)
    }

    pub(super) fn compare(&self, plan: &Plan, state: &Snapshot) -> Result<Fingerprint, DeploymentError> {
        let current = plan.executable.as_deref().ok_or_else(|| self.stale("the observed deployment cannot be saved"))?;
        let identity = Fingerprint::of(self)?;
        let resuming = state.execution == Some(identity);
        if self.engine != current.engine {
            return Err(self.stale("the engine version changed"));
        }
        if !resuming && self.basis != current.basis {
            return Err(self.stale("the environment state changed"));
        }
        let accepts = |(reviewed, now): ((&Name, &Application), (&Name, &Application))| reviewed.0 == now.0 && reviewed.1.accepts(now.1);
        if self.applications.len() != current.applications.len()
            || !iter::zip(&self.applications, &current.applications).all(accepts)
            || self.schemas != current.schemas
            || self.machines.keys().ne(current.machines.keys())
        {
            return Err(self.stale("the application sources or images, schema inputs, dependencies or placement changed"));
        }
        if self.managed.keys().ne(current.managed.keys()) {
            return Err(self.stale("the set of managed databases changed"));
        }
        for (name, change) in &self.managed {
            if !current.managed.get(name).is_some_and(|now| change.accepts(now, resuming)) {
                return Err(self.stale(format_args!("the account, owner, identity, version or capacity of {name} changed")));
            }
        }
        let project = project(&self.backend, &self.environment);
        for (name, reviewed) in &self.machines {
            let live = current.machines.get(name).ok_or_else(|| self.stale(format_args!("machine {name} is missing")))?;
            self.require_ssh(name, &live.host)?;
            self.require_machine(name, Some(&live.engine))?;
            if reviewed.services.keys().ne(live.services.keys()) {
                return Err(self.stale(format_args!("the services on {name} changed")));
            }
            for (id, service) in &reviewed.services {
                let created = resuming && service.volume.is_none() && state.contents.volumes.get(id) == Some(name);
                if !live.services.get(id).is_some_and(|held| held.image == service.image && (created || (held.created, &held.volume) == (service.created, &service.volume))) {
                    return Err(self.stale(format_args!("the image or data volume of {id} on {name} changed")));
                }
            }
            let observed =
                plan.inventory().and_then(|inventory| inventory.machines.get(name)?.host.as_ref()?.containers()).ok_or_else(|| self.stale(format_args!("containers on {name} are unobserved")))?;
            if !resuming && reviewed.units != live.units {
                return Err(self.stale(format_args!("the service containers on {name} changed")));
            }
            if resuming && state.pending().is_none() {
                let require_running = |unit: &str| observed.get(unit).is_some_and(|container| container.running).ok_or_else(|| self.stale(format_args!("{unit} on {name} is missing or stopped")));
                for (unit, observed_id) in &live.units {
                    require_running(unit)?;
                    if state.contents.service_containers.get(unit) != observed_id.as_ref() {
                        return Err(self.stale(format_args!("{unit} on {name} was replaced")));
                    }
                }
                for unit in live.containers.keys() {
                    require_running(unit)?;
                }
            }
            let mut expected = reviewed.containers.clone();
            if let Some(release) = state.releases().next().filter(|_| resuming) {
                let operations = || state.journal().for_revision(release.revision);
                if operations().any(|(operation, entry)| matches!(&operation.target, OperationTarget::Machine(id) if id.name() == name) && entry.outcome() == Some(&OperationOutcome::Applied)) {
                    expected.clear();
                }
                for (operation, entry) in operations() {
                    let OperationTarget::Process { machine, app, process, replica } = &operation.target else { continue };
                    if machine.name() != name {
                        continue;
                    }
                    let unit = process_name(&project, app.name(), process, *replica);
                    let deployed = match entry.receipts().last() {
                        _ if matches!(entry.outcome(), Some(OperationOutcome::Rejected { .. })) => None,
                        Some(NativeReceipt::Process { id, .. }) => Some(id),
                        None => observed.get(&unit).filter(|held| held.release == Some(release.revision.id)).map(|held| &held.id),
                        _ => None,
                    };
                    if let Some(id) = deployed {
                        expected.insert(unit, id.clone());
                    }
                }
            }
            if expected != live.containers {
                return Err(self.stale(format_args!("the deployed containers on {name} changed")));
            }
        }
        Ok(identity)
    }
}

async fn engine(host: &Host) -> Result<String, DeploymentError> {
    match Version::VERSION {
        version @ "0.0.0" => {
            let binary = fs_err::tokio::File::open(&host.engine.path).await?;
            let hash = ReaderStream::new(binary)
                .try_fold(Hash::new(), async |mut hash, bytes| {
                    hash.update(bytes);
                    Ok::<_, std::io::Error>(hash)
                })
                .await?;
            Ok(format!("{version}+{}", hex::encode(hash.finalize())))
        }
        version => Ok(version.to_owned()),
    }
}
