use core::cmp::Reverse;
use core::future::ready;
use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;

use bollard::models::{ContainerSummary, ContainerSummaryStateEnum, ExecConfig};
use futures::stream::{self, BoxStream, Stream, StreamExt};
use itertools::{Either, Itertools, chain};
use secrecy::ExposeSecret;
use zirbana::app::App;
use zirbana::errors::grouped;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::containers::names;
use zirbana_docker::{Label, ProjectClient};
use zirbana_kubernetes::Namespace;
use zirbana_kubernetes::sessions::PodLine;
use zirbana_kubernetes::tasks::Progress;
use zirbana_kubernetes::versions::Version;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::services::{Instance, ServicePlacement};
use zirbana_postgres::Connection;
use zirbana_postgres::installation::{ADMINISTRATOR, PORT};
use zirbana_terminal::TerminalError;
use zirbana_terminal::console::Console;
use zirbana_terminal::logs::{Line, Selection};
use zirbana_terminal::process::ExitStatus;
use zirbana_terminal::standard_streams::Writer;

use crate::application::container::is_over;
use crate::clusters::{ProgramTask, Programs};
use crate::definition::target::local_intent;
use crate::host::ownership::{Component, ServiceRole, labelled, process_name};
use crate::host::{Run, each};
use crate::operator::{Context, Operator};
use crate::state::Snapshot;
use crate::state::logins::PasswordLogin;
use crate::state::record::Record;
use crate::state::retention::OpenJobs;
use crate::state::work::workloads::TaskRun;
use crate::{Cancel, DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Debug)]
pub struct Logs {
    pub containers: Vec<Address>,
    #[debug(skip)]
    pub lines: BoxStream<'static, Result<(Address, Line), DeploymentError>>,
}

struct Lookup<'run> {
    context: &'run Context<'run>,
    address: &'run Address,
    host: Option<&'run Segment>,
    subject: &'run [Segment],
    state: Snapshot,
    machines: Vec<&'run Name>,
    clusters: Vec<Id<{ Kind::Cluster }>>,
}

impl<'run> Lookup<'run> {
    async fn open(context: &'run Context<'run>, address: &'run Address) -> Result<Self, DeploymentError> {
        let (host, subject) = match address.segments() {
            [host @ (Segment::Machine(_) | Segment::Cluster(_)), subject @ ..] => (Some(host), subject),
            subject => (None, subject),
        };
        let state = match context.state().await {
            Err(error) if context.environment.is_local() => {
                tracing::warn!(%error, "could not read the records of local services, so they answer without their credentials");
                Snapshot::default()
            }
            state => state?,
        };
        let here = context.environment.is_local().then_some(context.name());
        let machines = here.into_iter().chain(context.environment.hosts().map(|machine| machine.id.name()));
        let machines = machines.filter(|&name| host.is_none_or(|host| host.try_as_machine_ref() == Some(name))).collect::<Vec<_>>();
        let recorded = state.occupied().filter_map(|address| Id::<{ Kind::Cluster }>::try_from(address).ok());
        let clusters = recorded.filter(|id| host.is_none_or(|host| host.try_as_cluster_ref() == Some(id.name()))).collect::<Vec<_>>();
        host.filter(|_| machines.is_empty() && clusters.is_empty()).map_or(Ok(()), |host| Err(DeploymentError::refused(address, format!("the environment runs nothing on {host}"))))?;
        Ok(Self { context, address, host, subject, state, machines, clusters })
    }

    async fn containers(&self) -> Result<(Vec<Container>, Vec<DeploymentError>), DeploymentError> {
        let Self { context, address, subject, state, machines, clusters, .. } = self;
        let is_program = matches!(subject, [Segment::App(_)] | [Segment::App(_), Segment::Process(_), ..]);
        let services = match context.environment {
            _ if is_program || matches!(subject, [Segment::Container(_)]) => Vec::new(),
            local if local.is_local() => self.services(&local_intent(context.document, &state.native())?.resources.instances)?,
            _ => self.services(&state.intent(context)?.resources.instances)?,
        };
        let retained = state.retained(&OpenJobs::Read(Vec::new()));
        let tasks = state.records.values().filter_map(TaskRun::latest).map(|task| task.id).collect::<Vec<_>>();
        let on_machines = each(machines.iter().copied(), context.run.parallel, async |name| {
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
            return Err(DeploymentError::refused(address, format!("no matching deployed resource in {}", context.project)));
        }
        Ok((found, unread))
    }

    fn on_machine(&self, summary: ContainerSummary, machine: &Name, docker: &ProjectClient, services: &[Service], current: &BTreeSet<&str>) -> Option<Container> {
        let labels = summary.labels.as_ref();
        let (component, name) = (Component::read(labels)?, names(&summary).next()?);
        let is_named = labelled(labels, Label::Name) == Some(name);
        let is_recorded = iter::chain(summary.id.as_deref(), [name]).any(|known| current.contains(known));
        let own = Address::from(&component);
        let (is_current, subject, service) = match &component {
            Component::Process { process, replica } => {
                let is_current = match replica {
                    Some(_) => is_named || is_recorded || !is_over(&summary),
                    None => is_named && (is_recorded || name == process_name(&self.context.project, process, None)),
                };
                (is_current, Some(own.segments()).filter(|own| own.starts_with(self.subject))?, None)
            }
            Component::Service { instance, role: ServiceRole::Server } if let Some(service) = services.iter().find(|service| service.instance == *instance) =>
                (is_named, self.subject, Some(service.clone())),
            Component::Container(_) | Component::Service { .. } | Component::Ingress | Component::Tunnel(_) => (is_named, Some(own.segments()).filter(|own| *own == self.subject)?, None),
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
        let pods = versions.into_iter().filter_map(|(process, rollout)| Some(((process?, rollout.version.program), rollout.pods)));
        let copies = grouped::<_, _, Vec<_>>(pods).into_iter().flat_map(|((process, program), pods)| {
            let oldest_first = pods.into_iter().sorted_by(|left, right| (left.created, &left.name).cmp(&(right.created, &right.name)));
            let copies = oldest_first
                .zip(1..)
                .filter_map(|(pod, copy)| container(process.child(Segment::Replica(NonZero::new(copy)?)), Some(program.clone()), pod.name.clone(), !pod.is_ending(), Some(pod.created.as_second())));
            copies.collect::<Vec<_>>()
        });
        let latest = tasks.into_iter().filter(|task| task.is_latest);
        let tasks = latest.filter_map(|ProgramTask { process, attempt, progress, .. }| container(process?, None, attempt.name, !matches!(progress, Progress::Ended(_)), None));
        Ok(copies.chain(tasks).collect())
    }

    fn services<P: ServicePlacement>(&self, instances: &[Instance<P>]) -> Result<Vec<Service>, DeploymentError> {
        let Self { context, address, subject, .. } = self;
        let describe = |instance: &Instance<P>, account| {
            let hosted = || DeploymentError::refused(instance.name(), "the service runs at its provider");
            Ok::<_, DeploymentError>(Service { instance: instance.name().clone(), engine: instance.hosting.engine().ok_or_else(hosted)?, account })
        };
        let [Segment::App(app), resource] = subject else {
            let holding = instances.iter().filter_map(|instance| {
                let share = instance.shares.iter().find(|share| share.owner.segments() == *subject);
                let account = share.map(|share| (share.native_name.clone(), share.object().to_owned()));
                (account.is_some() || instance.address().segments() == *subject).then(|| describe(instance, account))
            });
            return holding.collect();
        };
        let absent = || DeploymentError::refused(address, "the app declares no resource of this kind with this key");
        let app = context.find::<App>(app).ok_or_else(absent)?;
        let requested = app.requested(resource).ok_or_else(absent)?;
        match Bindings::new(instances).get(&context.view, requested)? {
            Binding::Service(binding) => Ok(vec![describe(binding.instance, Some((binding.login.to_owned(), binding.share.object().to_owned())))?]),
            Binding::Endpoint(endpoint) => Err(DeploymentError::refused(address, format!("it is bound to a server of `{}`, which runs in none of this project's containers", endpoint.owner))),
            Binding::Granted(contract) => Err(DeploymentError::refused(address, format!("`{contract}` satisfies it, and `{}` runs its server", contract.producer))),
            Binding::Process(_) => Ok(Vec::new()),
        }
    }

    async fn destination(&self, command: &[OsString]) -> Result<Destination, DeploymentError> {
        let Self { context, address, host, subject, state, machines, .. } = self;
        let [_, ..] = subject else {
            let &[machine] = machines.as_slice() else { return Err(DeploymentError::refused(address, "choose a process in the cluster")) };
            let operator = context.to_operator().ok_or_else(|| DeploymentError::refused(address, "it is this computer, where a shell is open already"))?;
            return Ok(Destination::Machine(operator.client(operator.require::<Machine>(machine)?, state).await?));
        };
        let (found, unread) = self.containers().await?;
        let writes = |container: &Container| {
            let server = container.service.as_ref().filter(|_| host.is_none()).zip(container.address.on_machine().0);
            server.is_none_or(|(service, on)| state.replication(&service.instance).is_none_or(|replication| replication.writer.name() == on))
        };
        let running = found.into_iter().filter(|container| container.is_running && writes(container)).sorted_by_key(|container| Reverse(container.created));
        let chosen = running.unique_by(|container| container.address.clone()).exactly_one();
        let Container { runtime, service, .. } = match chosen {
            Ok(container) => container,
            Err(others) => {
                let addresses = others.map(|container| container.address).sorted().collect::<Vec<_>>();
                return Err(match addresses.as_slice() {
                    [] => DeploymentError::all(unread).err().unwrap_or_else(|| DeploymentError::refused(address, "none of its containers runs. `logs` reads what they printed")),
                    several => DeploymentError::refused(address, format!("choose one of {}", several.iter().format(", "))),
                });
            }
        };
        unread.into_iter().for_each(|error| tracing::warn!(%error, "could not look for other matches"));
        let (command, env) = match (command, service) {
            ([], Some(service)) => service.client(&state.services)?,
            ([], None) => (vec!["sh".to_owned()], None),
            (words, _) => {
                let words = words.iter().map(|word| word.to_str().map(str::to_owned).ok_or_else(|| DeploymentError::refused(address, "a command in a container takes UTF-8 arguments alone")));
                (words.collect::<Result<_, _>>()?, None)
            }
        };
        Ok(Destination::Container { runtime: Box::new(runtime), command, env })
    }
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

impl Service {
    fn client(&self, record: &Record) -> Result<(Vec<String>, Option<Vec<String>>), DeploymentError> {
        let Self { instance, engine, account } = self;
        let login = || {
            let stored = record.stored(instance)?;
            match account {
                Some((logical, _)) => stored.login(logical),
                None => stored.administrator(),
            }
        };
        let (command, variable, password) = match engine {
            ServiceEngine::Postgres => {
                let PasswordLogin { user, password } = login()?;
                let database = account.as_ref().map_or(ADMINISTRATOR, |(_, database)| database.as_str());
                let (command, (variable, secret)) = Connection { port: PORT, user, password, database, .. }.psql("").map_err(|source| DeploymentError::reported(FailureClass::Defect, source))?;
                (command, variable, secret)
            }
            ServiceEngine::KeyValue(_) => {
                let PasswordLogin { user, password } = login()?;
                let command = vec![format!("{engine}-cli"), "--user".to_owned(), user.clone()];
                (command, zirbana_valkey::Engine::PASSWORD_VARIABLE, &**password)
            }
            ServiceEngine::ObjectStorage(_) | ServiceEngine::Traefik | ServiceEngine::Zitadel => return Ok((vec!["sh".to_owned()], None)),
        };
        Ok((command, Some(vec![format!("{variable}={}", password.expose_secret())])))
    }
}

enum Destination {
    Machine(zirbana_ssh::Client),
    Container { runtime: Box<Runtime>, command: Vec<String>, env: Option<Vec<String>> },
}

impl Destination {
    async fn attach(self, run: &Run, command: &[OsString], console: Console<'_>) -> Result<ExitStatus, DeploymentError> {
        match self {
            Self::Machine(connection) => {
                let terminal = std::env::var("TERM").unwrap_or_else(|_| "dumb".to_owned());
                run.bounded(async || Ok(connection.attach((!command.is_empty()).then_some(command), console, &terminal).await?)).await
            }
            Self::Container { runtime, command, env } => match *runtime {
                Runtime::Docker { docker, id } => {
                    let commands = docker.commands(&id).with(ExecConfig { env, ..ExecConfig::default() });
                    run.settling(run.bounded(async || Ok(commands.interact(command, console).await?)), docker.finished()).await
                }
                Runtime::Pod { namespace, name, .. } => run.bounded(async || Ok(namespace.commands(&name).interact(&command, console).await?.unwrap_or(ExitStatus::Exited(0)))).await,
            },
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Context<'_> {
    pub async fn connect(&self, address: &Address, command: &[OsString], console: Option<Console<'_>>) -> Result<Result<ExitStatus, Cancel>, DeploymentError> {
        let destination = self.run.bounded(async || Lookup::open(self, address).await?.destination(command).await).await?;
        let _terminal = self.run.foreground();
        let run = console.as_ref().map_or_else(|| self.run.unlimited(), |_| self.run.clone());
        DeploymentError::interrupted(destination.attach(&run, command, console.map_or_else(Console::stdio, Ok)?).await)
    }

    pub async fn logs(&self, address: &Address, selection: Selection) -> Result<Logs, DeploymentError> {
        (!matches!(address.segments(), [Segment::Machine(_) | Segment::Cluster(_)])).ok_or_else(|| DeploymentError::refused(address, "choose a workload in it"))?;
        let (found, unread) = self.run.bounded(async || Lookup::open(self, address).await?.containers().await).await?;
        let containers = found.iter().map(|container| container.address.clone()).collect();
        let (copies, single): (Vec<_>, Vec<_>) = found.into_iter().partition_map(|Container { address: own, runtime, .. }| match runtime {
            Runtime::Docker { docker, id } => Either::Right(located(own, docker.logs(&id, selection), |own, line| (own.clone(), line))),
            Runtime::Pod { namespace, program: Some(program), name }
                if address.kind() != Kind::Replica
                    && let Some(process) = own.parent() =>
                Either::Left(((process, program), (namespace, (name, own)))),
            Runtime::Pod { namespace, name, .. } => Either::Right(located(own, namespace.pod_logs(&name, selection), |own, PodLine { line, .. }| (own.clone(), line))),
        });
        let programs = copies.into_iter().into_group_map().into_iter().filter_map(|((process, program), copies)| {
            let (namespaces, pods): (Vec<_>, BTreeMap<_, _>) = copies.into_iter().unzip();
            let lines = namespaces.first()?.logs(&BTreeMap::from([(Version::PROGRAM.to_owned(), program)]), selection);
            Some(located(process, lines, move |process, PodLine { pod, line, .. }| (pods.get(&pod).unwrap_or(process).clone(), line)))
        });
        let unread = (!unread.is_empty()).then(|| stream::iter(unread.into_iter().map(Err)).boxed());
        Ok(Logs { containers, lines: stream::select_all(chain!(unread, single, programs)).boxed() })
    }

    pub async fn print_logs(&self, address: &Address, selection: Selection, timestamps: bool, console: Option<Console<'_>>) -> Result<Result<ExitStatus, Cancel>, DeploymentError> {
        let Logs { containers, lines } = self.logs(address, selection).await?;
        let mut console = console.map_or_else(|| Ok::<_, TerminalError>(Console::new(Writer::stdout()?, Writer::stderr()?)), Ok)?;
        let is_named = containers.len() > 1;
        let printing = async || {
            let mut failures = Vec::new();
            let texts = lines.filter_map(|line| {
                ready(match line {
                    Ok((address, Line { at, stream, bytes })) => {
                        let name = if is_named { format!("{address} ") } else { String::new() };
                        let time = if timestamps { format!("{at:.9} ") } else { String::new() };
                        let ending = if is_named && !bytes.ends_with(b"\n") { "\n" } else { "" };
                        let text = [name.as_bytes(), time.as_bytes(), &bytes, ending.as_bytes()].concat();
                        Some(Ok((stream, text)))
                    }
                    Err(error) => {
                        if selection.follow {
                            tracing::warn!(%error, "stopped reading");
                        }
                        failures.push(error);
                        None
                    }
                })
            });
            let printed = console.relay::<_, DeploymentError>(texts).await;
            DeploymentError::all(failures.into_iter().chain(printed.err()))
        };
        let printed = if selection.follow { self.run.serve(printing).await } else { self.run.bounded(printing).await };
        DeploymentError::interrupted(printed.map(|()| ExitStatus::Exited(0)))
    }
}

fn located<Read, E: Into<DeploymentError>>(
    subject: Address,
    lines: impl Stream<Item = Result<Read, E>> + Send + 'static,
    place: impl Fn(&Address, Read) -> (Address, Line) + Send + 'static,
) -> BoxStream<'static, Result<(Address, Line), DeploymentError>> {
    lines.map(move |read| read.map(|read| place(&subject, read)).map_err(|error| error.into().at(subject.clone()))).boxed()
}
