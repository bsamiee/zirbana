use core::iter;
use core::num::NonZero;
use std::collections::BTreeSet;
use std::error::Report;

use bollard::models::{ContainerSummary, ContainerSummaryStateEnum};
use itertools::{Itertools, chain};
use zirbana::app::App;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::containers::names;
use zirbana_docker::{Label, ProjectClient};
use zirbana_kubernetes::Namespace;
use zirbana_kubernetes::tasks::Progress;
use zirbana_kubernetes::versions::PodState;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::services::{Instance, ServicePlacement};

use crate::DeploymentError;
use crate::application::container::is_over;
use crate::clusters::namespaces::{ProgramTask, Programs};
use crate::definition::target::{local_intent, placement};
use crate::host::each;
use crate::host::ownership::{Component, ServiceRole, labelled, process_name};
use crate::operator::{Context, Operator};
use crate::state::Snapshot;
use crate::state::retention::OpenJobs;
use crate::state::work::workloads::TaskRun;

// --- [MODULES] -------------------------------------------------------------------------

mod connection;
mod logs;

// --- [TYPES] ---------------------------------------------------------------------------

struct Lookup<'run> {
    context: &'run Context<'run>,
    address: &'run Address,
    host: Option<&'run Segment>,
    subject: &'run [Segment],
    state: Snapshot,
    machines: Vec<Name>,
    clusters: Vec<Id<{ Kind::Cluster }>>,
}

struct Container {
    address: Address,
    runtime: Runtime,
    is_running: bool,
    created: Option<i64>,
    service: Option<Service>,
}

enum Runtime {
    Docker { docker: ProjectClient, id: String },
    Pod { namespace: Namespace, program: Option<String>, name: String },
}

#[derive(Clone)]
struct Service {
    instance: Name,
    engine: ServiceEngine,
    account: Option<(String, String)>,
}

impl<'run> Lookup<'run> {
    async fn open(context: &'run Context<'run>, address: &'run Address) -> Result<Self, DeploymentError> {
        let (host, subject) = match address.segments() {
            [host @ (Segment::Machine(_) | Segment::Cluster(_)), subject @ ..] => (Some(host), subject),
            subject => (None, subject),
        };
        let is_selected = |candidate: Segment| host.is_none_or(|host| *host == candidate);
        let state = match (context.environment, context.state().await) {
            (None, Err(error)) => {
                tracing::warn!(error = %Report::new(error), "could not read the records of local services, so they answer without their credentials");
                Snapshot::default()
            }
            (_, state) => state?,
        };
        let machines = context.environment.map_or_else(|| vec![context.name()], |environment| environment.hosts().map(|machine| machine.id.name().clone()).collect());
        let machines = machines.into_iter().filter(|name| is_selected(Segment::Machine(name.clone()))).collect::<Vec<_>>();
        let recorded = state.records.iter().filter(|(_, record)| !record.is_vacant()).filter_map(|(address, _)| Id::<{ Kind::Cluster }>::try_from(address).ok());
        let clusters = recorded.filter(|id| is_selected(Segment::Cluster(id.name().clone()))).collect::<Vec<_>>();
        host.filter(|_| machines.is_empty() && clusters.is_empty()).map_or(Ok(()), |host| Err(unavailable(address, format!("the environment runs nothing on {host}"))))?;
        Ok(Self { context, address, host, subject, state, machines, clusters })
    }

    async fn containers(&self) -> Result<(Vec<Container>, Vec<DeploymentError>), DeploymentError> {
        let Self { context, address, subject, state, machines, clusters, .. } = self;
        let is_program = matches!(subject, [Segment::App(_)] | [Segment::App(_), Segment::Process(_), ..]);
        let services = match context.environment {
            _ if is_program || matches!(subject, [Segment::Container(_)]) => Vec::new(),
            Some(named) => self.services(&placement(context.document, named, &state.native())?.resources.instances)?,
            None => self.services(&local_intent(context.document, &state.native())?.resources.instances)?,
        };
        let retained = state.retained(&OpenJobs::Read(Vec::new()));
        let tasks = state.records.values().filter_map(TaskRun::latest).map(|task| task.id).collect::<Vec<_>>();
        let on_machines = each(machines, context.run.parallel, async |name| {
            let listing = async {
                let docker = context.docker(Some(name), state).await?;
                let running = retained.iter().filter(|release| release.runs()).flat_map(|release| release.containers(name));
                let current = running.chain(tasks.iter().map(String::as_str)).collect::<BTreeSet<_>>();
                let listed = docker.summaries().await?;
                Ok::<_, DeploymentError>(listed.into_iter().filter_map(|summary| self.on_machine(summary, name, &docker, &services, &current)).collect::<Vec<_>>())
            };
            listing.await.map_err(|error| error.at(Segment::Machine(name.clone())))
        });
        let operator = context.to_operator().filter(|_| is_program);
        let programs = operator.iter().flat_map(|operator| clusters.iter().map(move |cluster| (operator, cluster)));
        let in_clusters = each(programs, context.run.parallel, async |(operator, cluster)| self.in_cluster(operator, cluster).await.map_err(|error| error.at(Address::from(cluster))));
        let (found, unread): (Vec<_>, Vec<_>) = chain!(on_machines.await, in_clusters.await).partition_result();
        let found = found.into_iter().flatten().collect::<Vec<_>>();
        if found.is_empty() {
            DeploymentError::all(unread)?;
            return Err(unavailable(address, format!("no matching deployed resource in {}", context.project)));
        }
        Ok((found, unread))
    }

    fn on_machine(&self, summary: ContainerSummary, machine: &Name, docker: &ProjectClient, services: &[Service], current: &BTreeSet<&str>) -> Option<Container> {
        let labels = summary.labels.as_ref();
        let (component, name) = (Component::read(labels)?, names(&summary).next()?);
        let is_named = labelled(labels, Label::Name) == Some(name);
        let is_recorded = iter::chain(summary.id.as_deref(), [name]).any(|known| current.contains(known));
        let is_current = match &component {
            Component::Process { replica: Some(_), .. } => is_named || is_recorded || !is_over(&summary),
            Component::Process { process, replica: None } => is_named && (is_recorded || name == process_name(&self.context.project, process, None)),
            Component::Container(_) | Component::Service { .. } | Component::Ingress | Component::Tunnel(_) => is_named,
        };
        let own = Address::from(&component);
        let service = match &component {
            Component::Service { instance, role: ServiceRole::Server } => services.iter().find(|service| service.instance == *instance).cloned(),
            Component::Process { .. } | Component::Container(_) | Component::Service { .. } | Component::Ingress | Component::Tunnel(_) => None,
        };
        let subject = match &component {
            _ if service.is_some() => self.subject,
            Component::Process { .. } => Some(own.segments()).filter(|own| own.starts_with(self.subject))?,
            Component::Container(_) | Component::Service { .. } | Component::Ingress | Component::Tunnel(_) => Some(own.segments()).filter(|own| *own == self.subject)?,
        };
        let address = Address::from(Segment::Machine(machine.clone())).join(subject.iter().cloned());
        let is_running = summary.state == Some(ContainerSummaryStateEnum::RUNNING);
        let runtime = Runtime::Docker { docker: docker.clone(), id: summary.id.filter(|_| is_current)? };
        Some(Container { address, runtime, is_running, created: summary.created, service })
    }

    async fn in_cluster(&self, operator: &Operator<'_>, cluster: &Id<{ Kind::Cluster }>) -> Result<Vec<Container>, DeploymentError> {
        let Programs { namespace, versions, tasks } = operator.programs_in(cluster, &self.state).await?;
        let on = Address::from(cluster);
        let container = |own: Address, program: Option<String>, name: String, is_running: bool, created: Option<i64>| {
            let runtime = Runtime::Pod { namespace: namespace.clone(), program, name };
            own.segments().starts_with(self.subject).then(|| Container { address: on.join(own.segments().iter().cloned()), runtime, is_running, created, service: None })
        };
        let pods = versions.into_iter().filter_map(|(process, rollout)| Some(((process?, rollout.version.program().to_owned()), rollout.pods)));
        let copies = grouped::<_, _, Vec<_>>(pods).into_iter().flat_map(|((process, program), pods)| {
            let oldest_first = pods.into_iter().sorted_by(|left, right| (left.created, &left.name).cmp(&(right.created, &right.name)));
            let copies = oldest_first.zip(1..).filter_map(|(pod, copy)| {
                container(process.child(Segment::Replica(NonZero::new(copy)?)), Some(program.clone()), pod.name, pod.state != PodState::Ending, Some(pod.created.as_second()))
            });
            copies.collect::<Vec<_>>()
        });
        let latest = tasks.into_iter().filter(|task| task.is_latest);
        let tasks = latest.filter_map(|ProgramTask { process, attempt, progress, .. }| container(process?, None, attempt.name, !matches!(progress, Progress::Ended(_)), None));
        Ok(copies.chain(tasks).collect())
    }

    fn services<P: ServicePlacement>(&self, instances: &[Instance<P>]) -> Result<Vec<Service>, DeploymentError> {
        let Self { context, address, subject, .. } = self;
        let describe = |instance: &Instance<P>, account| {
            let hosted = || DeploymentError::Unsupported { target: instance.name().clone(), reason: "the service runs at its provider".to_owned() };
            Ok::<_, DeploymentError>(Service { instance: instance.name().clone(), engine: instance.hosting.engine().ok_or_else(hosted)?, account })
        };
        let [Segment::App(app), resource] = subject else {
            let accounts = instances.iter().filter_map(|instance| match subject {
                [Segment::Instance(_)] => (instance.address().segments() == *subject).then_some((instance, None)),
                _ => instance.shares.iter().find(|share| share.owner.segments() == *subject).map(|share| (instance, Some((share.native_name.clone(), share.object().to_owned())))),
            });
            return accounts.map(|(instance, account)| describe(instance, account)).collect();
        };
        let absent = || unavailable(address, "the app declares no resource of this kind with this key");
        let app = context.find::<App>(app).ok_or_else(absent)?;
        let is_named = |key: &str| resource.name().is_some_and(|name| name.to_string() == key);
        let requested = app.resources.iter().find(|(key, request)| is_named(key.as_ref()) && request.address(&app.id, key).kind() == Kind::from(resource));
        match Bindings::new(instances).get(context.view, app, requested.ok_or_else(absent)?.0)? {
            Some(Binding::Service(binding)) => Ok(vec![describe(binding.instance, Some((binding.login.to_owned(), binding.share.object().to_owned())))?]),
            Some(Binding::Endpoint(endpoint)) => Err(unavailable(address, format!("it is bound to a server of `{}`, which runs in none of this project's containers", endpoint.owner))),
            Some(Binding::Granted(contract)) => Err(unavailable(address, format!("`{contract}` satisfies it, and `{}` runs its server", contract.producer))),
            Some(Binding::Process(_)) | None => Ok(Vec::new()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn unavailable(address: &Address, reason: impl Into<String>) -> DeploymentError { DeploymentError::Destination { name: address.to_string(), reason: reason.into() } }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::logs::Logs;
