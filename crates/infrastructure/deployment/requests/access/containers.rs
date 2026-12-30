use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use bollard::models::{ContainerSummary, ContainerSummaryStateEnum};
use futures::{StreamExt, stream};
use itertools::Itertools;
use zirbana::errors::grouped;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana::values::View;
use zirbana_docker::containers::names;
use zirbana_docker::{Docker, Label};
use zirbana_kubernetes::Namespace;
use zirbana_kubernetes::tasks::Progress;
use zirbana_kubernetes::versions::PodState;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::services::{Instance, ServicePlacement};

use crate::DeploymentError;
use crate::application::container::process_name;
use crate::application::is_over;
use crate::clusters::service_name;
use crate::definition::target::{Target, local_resources, placement};
use crate::errors::both;
use crate::host::ownership::{Component, ServiceRole, labelled};
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::retention::OpenJobs;
use crate::state::work::workloads::TaskRun;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Lookup<'run> {
    pub address: &'run Address,
    pub subject: &'run [Segment],
    pub operator: Operator<'run>,
    pub state: Snapshot,
    pub machines: Vec<(Name, Option<&'run Machine>)>,
    clusters: Vec<Id<{ Kind::Cluster }>>,
}

pub(super) struct Container {
    pub address: Address,
    pub runtime: Runtime,
    pub is_running: bool,
    pub created: Option<i64>,
    pub service: Option<Service>,
}

pub(super) enum Runtime {
    Docker { docker: Docker, id: String },
    Pod { namespace: Namespace, program: String, name: String },
}

impl<'run> Lookup<'run> {
    pub(super) async fn open(run: &Run, address: &'run Address, document: &'run Document, target: &Target, host: &'run Host) -> Result<Self, DeploymentError> {
        let environment = target.environment(document)?;
        let (selected, subject) = address.on_machine();
        let (cluster, subject) = if let [Segment::Cluster(name), subject @ ..] = subject { (Some(name), subject) } else { (None, subject) };
        let operator = Operator::connecting(run, document, environment, host);
        let machines = match environment {
            Some(named) =>
                named.hosts().filter(|machine| cluster.is_none() && selected.is_none_or(|name| machine.id.name() == name)).map(|machine| (machine.id.name().clone(), Some(machine))).collect(),
            None => {
                let local = operator.name();
                (cluster.is_none() && selected.is_none_or(|name| name == &local)).then_some((local, None)).into_iter().collect::<Vec<_>>()
            }
        };
        selected.filter(|_| machines.is_empty()).map_or(Ok(()), |name| Err(unavailable(address, format!("the environment holds no server `{name}`"))))?;
        let state = match (environment, operator.state().await) {
            (None, Err(error)) => {
                tracing::warn!(error = %Report::new(error), "could not read the records of local services, so they answer without their credentials");
                Snapshot::default()
            }
            (_, state) => state?,
        };
        let recorded = state.records.iter().filter(|(_, record)| !record.is_vacant()).filter_map(|(address, _)| Id::<{ Kind::Cluster }>::try_from(address).ok());
        let clusters = recorded.filter(|id| selected.is_none() && cluster.is_none_or(|name| id.name() == name)).collect::<Vec<_>>();
        cluster.filter(|_| clusters.is_empty()).map_or(Ok(()), |name| Err(unavailable(address, format!("the environment has nothing in a cluster `{name}`"))))?;
        Ok(Self { address, subject, operator, state, machines, clusters })
    }

    pub(super) async fn containers(&self) -> Result<(Vec<Container>, Vec<DeploymentError>), DeploymentError> {
        let Self { address, subject, operator, state, machines, clusters } = self;
        let document = operator.document;
        let services = match (subject, operator.environment) {
            ([Segment::App(_) | Segment::Container(_)] | [Segment::App(_), Segment::Process(_), ..], _) => Vec::new(),
            (_, Some(named)) => self.services(&placement(document, named, &state.native())?.resources.instances)?,
            (_, None) => self.services(&local_resources(document, &state.native())?.instances)?,
        };
        let connections = operator.environment.map(|named| operator.connections(named));
        let retained = state.retained(&OpenJobs::Read(Vec::new()));
        let tasks = state.records.values().filter_map(|record| TaskRun::latest(record).map(|task| task.id)).collect::<Vec<_>>();
        let (found, unread): (Vec<_>, Vec<_>) = stream::iter(machines)
            .map(async |(name, machine)| {
                let listing = async {
                    let docker = match connections.as_ref().zip(*machine) {
                        Some((connections, machine)) => connections.docker(machine, state).await?,
                        None => operator.docker(None, state).await?,
                    };
                    let held = docker.project_containers(&operator.project).await?;
                    let running = retained.iter().filter(|release| release.runs()).flat_map(|release| release.containers(name));
                    let current = running.chain(tasks.iter().map(String::as_str)).collect::<BTreeSet<_>>();
                    Ok::<_, DeploymentError>(held.into_iter().filter_map(|held| self.found(held, name, &docker, &services, &current)).collect::<Vec<_>>())
                };
                listing.await.map_err(|error| error.at(Segment::Machine(name.clone())))
            })
            .buffered(operator.parallel.get())
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .partition_result();
        let pods = stream::iter(clusters).map(async |cluster| self.pods(cluster).await.map_err(|error| error.at(Address::from(cluster)))).buffered(operator.parallel.get()).collect::<Vec<_>>().await;
        let (pods, unreached): (Vec<_>, Vec<_>) = pods.into_iter().partition_result();
        let found = found.into_iter().chain(pods).flatten().collect::<Vec<_>>();
        let unread = unread.into_iter().chain(unreached).collect::<Vec<_>>();
        match found.as_slice() {
            [] => {
                DeploymentError::all(unread)?;
                Err(unavailable(address, format!("no matching deployed resource in {}", operator.project)))
            }
            [_, ..] => Ok((found, unread)),
        }
    }

    async fn pods(&self, cluster: &Id<{ Kind::Cluster }>) -> Result<Vec<Container>, DeploymentError> {
        let Self { subject, operator, state, .. } = self;
        let (process, number) = match *subject {
            [process @ .., Segment::Replica(number)] => (process, Some(number.get())),
            process => (process, None),
        };
        let Some(environment) = operator.environment.filter(|_| matches!(process, [Segment::App(_)] | [Segment::App(_), Segment::Process(_)])) else { return Ok(Vec::new()) };
        let declared = operator.document.apps.iter().flat_map(|app| app.processes().map(|(process, _)| Address::from(&app.id).child(Segment::Process(process.clone()))));
        let recorded = state.records.keys().chain(state.replicas.keys()).cloned();
        let processes =
            declared.chain(recorded).filter(|address| address.segments().starts_with(process)).filter_map(|address| Some((service_name(&ProcessReference::try_from(&address).ok()?), address)));
        let processes = processes.collect::<BTreeMap<_, _>>();
        let namespace = operator.connections(environment).namespace_on(cluster, state, None).await?;
        let (versions, tasks) = tokio::join!(namespace.versions(), namespace.tasks());
        let (versions, tasks) = both(versions.map_err(DeploymentError::from), tasks.map_err(DeploymentError::from))?;
        let on = Address::from(cluster);
        let container = |address: Address, program: &str, name: String, is_running: bool, created: Option<i64>| Container {
            address,
            runtime: Runtime::Pod { namespace: namespace.clone(), program: program.to_owned(), name },
            is_running,
            created,
            service: None,
        };
        let copies = versions.into_iter().flat_map(|rollout| rollout.pods.into_iter().map(move |pod| (rollout.version.program().to_owned(), [pod])));
        let copies = grouped::<_, _, Vec<_>>(copies).into_iter().filter_map(|(program, pods)| Some((processes.get(&program)?, program, pods)));
        let copies = copies.flat_map(|(process, program, pods)| {
            let numbered =
                pods.into_iter().sorted_by(|left, right| (left.created, &left.name).cmp(&(right.created, &right.name))).zip(1..).filter(|(_, copy)| number.is_none_or(|number| number == *copy));
            let copies = numbered.filter_map(|(pod, copy)| {
                let address = on.join(process.segments().iter().cloned()).child(Segment::Replica(NonZero::new(copy)?));
                Some(container(address, &program, pod.name, pod.state != PodState::Ending, Some(pod.created.as_second())))
            });
            copies.collect::<Vec<_>>()
        });
        let current = state.records.iter().filter(|(address, _)| number.is_none() && processes.values().any(|process| process == *address));
        let current = current
            .filter_map(|(address, record)| Some((TaskRun::latest(record).filter(|run| run.target.as_ref().and_then(ComputeTarget::try_as_cluster_ref) == Some(cluster))?.id, address)))
            .collect::<BTreeMap<_, _>>();
        let tasks = tasks.into_iter().filter_map(|(task, progress)| {
            let address = current.get(&task.attempt().to_string())?;
            let (program, _) = processes.iter().find(|(_, process)| process == address)?;
            Some(container(on.join(address.segments().iter().cloned()), program, task.attempt().name.clone(), !matches!(progress, Progress::Ended(_)), None))
        });
        Ok(copies.chain(tasks).collect())
    }

    fn services<P: ServicePlacement>(&self, instances: &[Instance<P>]) -> Result<Vec<Service>, DeploymentError> {
        let Self { address, subject, operator, .. } = self;
        let describe = |instance: &Instance<P>, account| {
            let hosted = || DeploymentError::Unsupported { target: instance.name().clone(), reason: "the service runs at its provider".to_owned() };
            let engine = instance.hosting.engine().ok_or_else(hosted)?;
            Ok::<_, DeploymentError>(Service { instance: instance.name().clone(), engine, account })
        };
        match subject {
            [Segment::App(app), resource] => {
                let absent = || unavailable(address, "the app declares no resource of this kind with this key");
                let app = operator.document.app(app).ok_or_else(absent)?;
                let key = match resource {
                    Segment::Database(key) | Segment::Cache(key) | Segment::Kv(key) | Segment::Stream(key) | Segment::Identity(key) => key.as_ref(),
                    Segment::Bucket(label) | Segment::Queue(label) => label.as_ref(),
                    _ => return Err(absent()),
                };
                let (key, _) = app.resources.get_key_value(key).filter(|(key, request)| request.address(&app.id, key).kind() == Kind::from(resource)).ok_or_else(absent)?;
                match Bindings::new(instances).get(View { document: operator.document, environment: operator.environment }, app, key)? {
                    Some(Binding::Service(binding)) => Ok(vec![describe(binding.instance, Some((binding.login.to_owned(), binding.share.object().to_owned())))?]),
                    Some(Binding::Endpoint(endpoint)) => Err(unavailable(address, format!("it is bound to a server of `{}`, which runs in none of this project's containers", endpoint.owner))),
                    Some(Binding::Granted(contract)) => Err(unavailable(address, format!("`{contract}` satisfies it, and `{}` runs its server", contract.producer))),
                    Some(Binding::Process(_)) | None => Ok(Vec::new()),
                }
            }
            [Segment::Instance(_)] => instances.iter().filter(|instance| instance.address().segments() == *subject).map(|instance| describe(instance, None)).collect(),
            _ => instances
                .iter()
                .filter_map(|instance| {
                    let share = instance.shares.iter().find(|share| share.owner.segments() == *subject)?;
                    Some(describe(instance, Some((share.native_name.clone(), share.object().to_owned()))))
                })
                .collect(),
        }
    }

    fn found(&self, held: ContainerSummary, machine: &Name, docker: &Docker, services: &[Service], current: &BTreeSet<&str>) -> Option<Container> {
        let labels = held.labels.as_ref();
        let (component, name) = (Component::read(labels)?, names(&held).next()?);
        let is_named = labelled(labels, Label::Name) == Some(name);
        let is_recorded = iter::chain(held.id.as_deref(), [name]).any(|known| current.contains(known));
        let is_current = match &component {
            Component::Process { replica: Some(_), .. } => is_named || is_recorded || !is_over(&held),
            Component::Process { process, replica: None } => is_named && (is_recorded || name == process_name(&self.operator.project, process.app.name(), &process.process, None)),
            Component::Container(_) | Component::Service { .. } | Component::Ingress | Component::Tunnel(_) => is_named,
        };
        is_current.then_some(())?;
        let own = Address::from(&component);
        let (address, service) = match &component {
            Component::Process { .. } => own.segments().starts_with(self.subject).then_some((own.segments(), None))?,
            Component::Service { instance, role: ServiceRole::Server } if let Some(service) = services.iter().find(|service| service.instance == *instance) => (self.subject, Some(service.clone())),
            Component::Container(_) | Component::Service { .. } | Component::Ingress | Component::Tunnel(_) => (own.segments() == self.subject).then_some((self.subject, None))?,
        };
        let address = Address::from(Segment::Machine(machine.clone())).join(address.iter().cloned());
        let is_running = held.state == Some(ContainerSummaryStateEnum::RUNNING);
        Some(Container { address, runtime: Runtime::Docker { docker: docker.clone(), id: held.id? }, is_running, created: held.created, service })
    }
}

#[derive(Clone)]
pub(super) struct Service {
    pub instance: Name,
    pub engine: ServiceEngine,
    pub account: Option<(String, String)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn unavailable(address: &Address, reason: impl Into<String>) -> DeploymentError { DeploymentError::Destination { name: address.to_string(), reason: reason.into() } }
