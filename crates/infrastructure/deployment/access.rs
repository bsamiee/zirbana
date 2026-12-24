use core::fmt;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::error::Report;
use std::ffi::OsString;

use async_trait::async_trait;
use bollard::models::{ContainerSummary, ContainerSummaryStateEnum, ExecConfig};
use bollard::query_parameters::LogsOptions;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{ExactlyOneError, Itertools};
use nonempty_collections::NEVec;
use secrecy::ExposeSecret;
use tokio::io::{AsyncRead, AsyncWrite};
use zirbana::names::{Key, Name};
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, ProcessReference, Segment};
use zirbana::resource::Request;
use zirbana_docker::{Docker, Label, Project};
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::services::{Instance, ServicePlacement};
use zirbana_ssh::SshError;
use zirbana_terminal::Operation;
use zirbana_terminal::console::Console;
use zirbana_terminal::process::{ExitStatus, Output};

use crate::accounts::requirements::Scope;
use crate::application::container::process_name;
use crate::application::task::Attempt;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::ownership::{WorkloadLabel, labelled};
use crate::plan::{Target, local_resources, placement};
use crate::record::Record;
use crate::requests::access::{Connect, Logs};
use crate::requests::{Command, Effect, Moment, Streams, defined};
use crate::state::Snapshot;
use crate::{Cancel, DeploymentError};

// --- [MODULES] -------------------------------------------------------------------------

mod command;
mod terminal;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Intent {
    Connect,
    Logs,
}

#[derive(Debug)]
enum Destination {
    Machine { machine: Name, connection: zirbana_ssh::Client },
    Container(Box<Container>),
}

#[derive(Debug)]
struct Container {
    machine: Name,
    target: Address,
    docker: Docker,
    id: String,
    client: Client,
}

#[derive(Clone, Debug)]
enum Client {
    Shell,
    Postgres(Option<(Login, String)>),
    Redis { engine: ServiceEngine, account: Option<Login> },
}

#[derive(Clone, Debug)]
struct Login {
    instance: Name,
    user: String,
}

impl Container {
    fn execution(&self, record: &Record) -> Result<ExecConfig, DeploymentError> {
        let environment = |variable: &str, Login { instance, user }: &Login| {
            let password = record.stored(instance)?.credential(user, Generated::Password)?;
            Ok::<_, DeploymentError>(Some(vec![format!("{variable}={}", password.expose_secret())]))
        };
        let (command, environment) = match &self.client {
            Client::Shell => (vec!["sh".to_owned()], None),
            Client::Postgres(None) => (["psql", "-X", "-U", "postgres", "-d", "postgres"].map(str::to_owned).into(), None),
            Client::Postgres(Some((login, database))) => (["psql", "-X", "--host=127.0.0.1", "-U", login.user.as_str(), "-d", database].map(str::to_owned).into(), environment("PGPASSWORD", login)?),
            Client::Redis { engine, account: None } => (vec![format!("{engine}-cli")], None),
            Client::Redis { engine, account: Some(login) } =>
                (vec![format!("{engine}-cli"), "--user".to_owned(), login.user.clone()], environment(zirbana_valkey::container::Engine::PASSWORD_VARIABLE, login)?),
        };
        Ok(ExecConfig { cmd: Some(command), env: environment, ..ExecConfig::default() })
    }
}

impl fmt::Display for Destination {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Machine { machine, .. } => write!(out, "{}:{machine}", Kind::Machine),
            Self::Container(container) => write!(out, "{}:{}/{}", Kind::Machine, container.machine, container.target),
        }
    }
}

async fn resolve(run: &Run, address: &Address, document: &Document, target: &Target, host: &Host, intent: Intent) -> Result<(NEVec<Destination>, Record), DeploymentError> {
    let environment = target.environment(document)?;
    let (selected, subject) = match address.segments() {
        [Segment::Machine(machine), subject @ ..] => (Some(machine), subject),
        subject => (None, subject),
    };
    if subject.is_empty() && intent == Intent::Logs {
        return Err(unavailable(address, "choose a workload on the machine"));
    }
    let operator = Operator::open(run, document, environment, host, Scope::Access).await?;
    let here = operator.name();
    let machines = environment.map_or_default(|named| named.machines.iter().filter(|node| selected.is_none_or(|name| node.id.name() == name)).collect::<Vec<_>>());
    let unknown = selected.filter(|&name| machines.is_empty() && (environment.is_some() || subject.is_empty() || name != &here));
    unknown.map_or(Ok(()), |name| Err(unavailable(address, format!("the environment holds no machine `{name}`"))))?;
    let state = match (environment, operator.state().await) {
        (None, Err(error)) => {
            tracing::warn!(error = %Report::new(error), "could not read the records of local services, so clients open without their credentials");
            Snapshot::default()
        }
        (_, state) => state?,
    };
    let engines = match environment {
        None => vec![(here, operator.docker(None, &state).await)],
        Some(named) => {
            let connections = operator.connections(named);
            if let ([machine], []) = (machines.as_slice(), subject) {
                let connection = connections.client(machine, &state).await?;
                return Ok((NEVec::new(Destination::Machine { machine: machine.id.name().clone(), connection }), state.contents.record));
            }
            stream::iter(machines).map(async |machine| (machine.id.name().clone(), connections.docker(machine, &state).await)).buffered(run.parallel.get()).collect().await
        }
    };
    let project = &operator.project;
    let services = match (subject, environment) {
        ([Segment::App(_) | Segment::Container(_)] | [Segment::App(_), Segment::Process(_), ..], _) => Ok(BTreeMap::new()),
        (_, Some(named)) => placement(document, named, &state.native()).and_then(|placement| services(address, subject, document, &placement.resources.instances)),
        (_, None) => local_resources(document, &state.native()).and_then(|resources| services(address, subject, document, &resources.instances)),
    };
    let empty = BTreeMap::new();
    let service_matches = services.as_ref().unwrap_or(&empty);
    let listed = stream::iter(engines)
        .map(async |(machine, docker)| {
            let targets = async {
                let docker = docker?;
                let containers = docker.project_containers(project).await?;
                let task = (intent == Intent::Logs).then(|| task_log(subject, &state, &machine)).flatten();
                Ok::<_, DeploymentError>(
                    containers
                        .into_iter()
                        .filter(|container| intent == Intent::Logs || container.state == Some(ContainerSummaryStateEnum::RUNNING))
                        .filter_map(|container| candidate(subject, project, container, service_matches, task.as_deref()))
                        .map(|(resource, id, client)| Destination::Container(Box::new(Container { machine: machine.clone(), target: resource, docker: docker.clone(), id, client })))
                        .collect::<Vec<_>>(),
                )
            };
            targets.await.map_err(|error| (machine, error))
        })
        .buffered(run.parallel.get())
        .collect::<Vec<_>>()
        .await;
    let (found, unread): (Vec<_>, Vec<_>) = listed.into_iter().partition_result();
    match NEVec::try_from_vec(found.into_iter().flatten().collect()) {
        Some(destinations) => {
            unread.into_iter().for_each(|(machine, error)| {
                tracing::warn!(%machine, error = %Report::new(error), "could not inspect the requested resource on this machine");
            });
            Ok((destinations, state.contents.record))
        }
        None => services.and_then(|_| DeploymentError::each(Segment::Machine, unread)).and_then(|()| Err(unavailable(address, format!("no matching deployed resource in {project}")))),
    }
}

fn services<P: ServicePlacement>(address: &Address, subject: &[Segment], document: &Document, instances: &[Instance<P>]) -> Result<BTreeMap<Name, (Address, Client)>, DeploymentError> {
    let requested = match subject {
        [Segment::App(app), resource] => {
            let absent = || unavailable(address, "the app declares no resource of this kind with this key");
            let app = document.apps.iter().find(|declared| declared.id.name() == app).ok_or_else(absent)?;
            let named = |key: &Key, request: &Request| request.address(&app.id, key).kind() == Kind::from(resource) && resource.name().is_some_and(|name| name.to_string() == key.as_ref());
            let (key, _) = app.resources.iter().find(|(key, request)| named(key, request)).ok_or_else(absent)?;
            Bindings::new(instances).get(app, key)?
        }
        _ => None,
    };
    let owned = |instance: &Instance<P>| match subject {
        [Segment::Instance(_)] => (instance.address().segments() == subject).then_some(None),
        _ => instance.shares.iter().find(|share| share.owner.segments() == subject).map(|share| Some((share.native_name.clone(), share.object().to_owned()))),
    };
    let matches = match requested {
        Some(Binding::Service(binding)) => vec![(binding.instance, Some((binding.credential_name().to_owned(), binding.share.object().to_owned())))],
        Some(Binding::Process(_)) => Vec::new(),
        None => instances.iter().filter_map(|instance| Some((instance, owned(instance)?))).collect(),
    };
    matches
        .into_iter()
        .map(|(instance, account)| {
            let account = account.map(|(user, database)| (Login { instance: instance.name().clone(), user }, database));
            let client = match instance.placed.engine() {
                Some(ServiceEngine::Postgres) => Client::Postgres(account),
                Some(engine @ (ServiceEngine::Valkey | ServiceEngine::Redis)) => Client::Redis { engine, account: account.map(|(login, _)| login) },
                Some(ServiceEngine::Seaweedfs | ServiceEngine::Rustfs | ServiceEngine::Traefik | ServiceEngine::Zitadel | ServiceEngine::Cloudflared) => Client::Shell,
                None => return Err(DeploymentError::Unsupported { target: instance.name().clone(), reason: "the service runs at its provider".to_owned() }),
            };
            Ok((instance.name().clone(), (address.clone(), client)))
        })
        .collect()
}

fn workload(app: &Id<{ Kind::App }>, process: &Name, replica: Option<NonZero<usize>>) -> Address {
    let process = Address::from(app).child(Segment::Process(process.clone()));
    replica.and_then(|index| index.try_into().ok()).map_or_else(|| process.clone(), |index| process.child(Segment::Replica(index)))
}

fn task_log(subject: &[Segment], state: &Snapshot, machine: &Name) -> Option<String> {
    let [Segment::App(_), Segment::Process(_), ..] = subject else { return None };
    let attempts = state.records.iter().filter(|(address, _)| address.segments().starts_with(subject)).filter_map(|(_, record)| {
        let at = record.latest.as_ref().or(record.standing.as_ref())?.at;
        let attempt = Attempt::latest(record).filter(|attempt| attempt.machine.as_ref().is_some_and(|owner| owner.name() == machine))?;
        Some((at, attempt.container?))
    });
    attempts.max().map(|(_, container)| container)
}

fn candidate(subject: &[Segment], project: &Project, container: ContainerSummary, services: &BTreeMap<Name, (Address, Client)>, task: Option<&str>) -> Option<(Address, String, Client)> {
    let labels = container.labels.as_ref();
    let actual = container.names.as_deref()?.first()?.trim_start_matches('/');
    let stored = labelled(labels, Label::Name)?;
    let id = container.id?;
    match labelled(labels, WorkloadLabel::Application) {
        Some(label) => {
            let ProcessReference { app, process } = ProcessReference::from_hostname(label).ok()?;
            let prefix = process_name(project, app.name(), &process, None);
            let index = match (actual.strip_prefix(&prefix)?, task) {
                ("", _) => None,
                (_, Some(task)) if task == id.as_str() && stored == actual => None,
                (suffix, _) => Some(replica(suffix.strip_prefix('.')?)?),
            };
            let session = labelled(labels, Label::Session).is_some() && stored.parse::<Id<{ Kind::Container }>>().is_ok_and(|candidate| candidate.name() == &process);
            let address = workload(&app, &process, index);
            (address.segments().starts_with(subject) && (stored == actual || session)).then_some((address, id, Client::Shell))
        }
        None => {
            let identity = stored.parse::<Id<{ Kind::Container }>>().ok()?;
            (actual == project.container_name(identity.name())).then_some(())?;
            match services.get(identity.name()) {
                Some((address, client)) => Some((address.clone(), id, client.clone())),
                None => Some((Address::from(&identity), id, Client::Shell)).filter(|(address, ..)| address.segments() == subject),
            }
        }
    }
}

impl Destination {
    async fn attach(
        self,
        record: &Record,
        address: &Address,
        command: &[OsString],
        console: Console<impl AsyncRead, impl AsyncWrite + Unpin, impl AsyncWrite + Unpin>,
    ) -> Result<ExitStatus, DeploymentError> {
        match (self, command) {
            (Self::Machine { connection, .. }, command) => {
                let terminal = std::env::var("TERM").unwrap_or_else(|_| "dumb".to_owned());
                Ok(connection.attach((!command.is_empty()).then_some(command), console, &terminal).await?)
            }
            (Self::Container(container), []) => terminal::attached(&container.docker, &container.id, container.execution(record)?, console).await,
            (Self::Container(container), words) => {
                let words = words.iter().map(|word| word.to_str().map(str::to_owned).ok_or_else(|| unavailable(address, "Docker commands require UTF-8 arguments")));
                let execution = ExecConfig { cmd: Some(words.collect::<Result<_, _>>()?), ..ExecConfig::default() };
                terminal::attached(&container.docker, &container.id, execution, console).await
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Connect {
    async fn destination(&self, run: &Run, document: &Document, host: &Host) -> Result<(Destination, Record), DeploymentError> {
        run.bounded(async || {
            let (destinations, record) = resolve(run, &self.name, document, &self.environment, host, Intent::Connect).await?;
            let choose = |choices: ExactlyOneError<_>| unavailable(&self.name, format!("choose one of {}", choices.map(|choice: Destination| choice.to_string()).sorted().format(", ")));
            Ok((destinations.into_iter().exactly_one().map_err(choose)?, record))
        })
        .await
    }
}

#[async_trait(?Send)]
impl Command for Connect {
    const NAME: &'static str = "connect";
    const ABOUT: &'static str = "Open a machine shell, a service client, or a command inside a deployed container";

    async fn attach(self, lifetime: &Run, host: &Host) -> Result<ExitStatus, DeploymentError> {
        defined(lifetime, host, async |run, definition| {
            let (destination, record) = self.destination(run, definition.document(), host).await?;
            lifetime.bounded(async || destination.attach(&record, &self.name, &self.command, Console::stdio()?).await).await
        })
        .await
    }

    async fn capture(self, lifetime: &Run, host: &Host, Streams { stdout, stderr }: Streams<'_>) -> Result<Output<Cancel>, DeploymentError> {
        let input = self.stdin.as_deref().unwrap_or_default().as_bytes();
        let result = defined(lifetime, host, async |run, definition| {
            let (destination, record) = self.destination(run, definition.document(), host).await?;
            run.bounded(async || destination.attach(&record, &self.name, &self.command, Console::new(input, stdout, stderr, None)).await).await
        });
        let failure = match result.await {
            Ok(status) => return Ok(Output::new(Some(status), None)),
            Err(DeploymentError::Ended { cancel, .. }) => return Ok(Output::new(None, Some(cancel))),
            Err(DeploymentError::Terminal(source) | DeploymentError::Ssh(SshError::ShellIo { source, .. })) => source,
            Err(error) => return Err(error),
        };
        let ended = Output::new(None, None);
        match failure.operation {
            Operation::ReadInput | Operation::SendInput => Ok(Output { input_error: Some(failure.source), ..ended }),
            Operation::WriteOutput => Ok(Output { stdout_error: Some(failure.source), ..ended }),
            Operation::WriteError => Ok(Output { stderr_error: Some(failure.source), ..ended }),
            Operation::Control(_) => Err(failure.into()),
        }
    }
}

#[async_trait(?Send)]
impl Command for Logs {
    const NAME: &'static str = "logs";
    const ABOUT: &'static str = "Read the standard output and errors of every container of an app, process or service";
    const EFFECT: Effect = Effect::Read;

    async fn attach(self, lifetime: &Run, host: &Host) -> Result<ExitStatus, DeploymentError> {
        self.read(lifetime, host, Streams { stdout: &mut tokio::io::stdout(), stderr: &mut tokio::io::stderr() }).await.map(|()| ExitStatus::Exited(0))
    }

    async fn capture(self, lifetime: &Run, host: &Host, streams: Streams<'_>) -> Result<Output<Cancel>, DeploymentError> {
        const LINES: usize = 100;
        Self { tail: self.tail.or(Some(LINES)), ..self }.read(lifetime, host, streams).await.map(|()| Output::new(Some(ExitStatus::Exited(0)), None))
    }
}

impl Logs {
    async fn read(&self, lifetime: &Run, host: &Host, streams: Streams<'_>) -> Result<(), DeploymentError> {
        let Self { name, environment, follow, tail, timestamps, since, until } = self;
        let seconds = |time: &Option<Moment>| time.map_or(Ok(0), |Moment(at)| i32::try_from(at.as_second()).map_err(|_| unavailable(name, format!("{at} is outside Docker's log timestamp range"))));
        let options = LogsOptions {
            stdout: true,
            stderr: true,
            follow: *follow,
            timestamps: *timestamps,
            since: seconds(since)?,
            until: seconds(until)?,
            tail: tail.map_or_else(|| LogsOptions::default().tail, |lines| lines.to_string()),
        };
        defined(lifetime, host, async |run, definition| {
            let (destinations, _) = run.bounded(async || resolve(run, name, definition.document(), environment, host, Intent::Logs).await).await?;
            let several = destinations.len() > NonZero::<usize>::MIN;
            let messages = destinations.iter().filter_map(|destination| {
                let Destination::Container(container) = destination else { return None };
                let source = several.then(|| destination.to_string());
                Some(container.docker.api().logs(&container.id, Some(options.clone())).map_ok(move |line| terminal::attributed(source.as_deref(), line)).boxed_local())
            });
            let print = async || terminal::print(stream::select_all(messages), streams).await;
            if *follow { run.held(print).await } else { run.bounded(print).await }
        })
        .await
    }
}

fn replica(text: &str) -> Option<NonZero<usize>> {
    match text.as_bytes() {
        [b'1'..=b'9', digits @ ..] if digits.iter().all(u8::is_ascii_digit) => text.parse().ok(),
        _ => None,
    }
}

fn unavailable(address: &Address, reason: impl Into<String>) -> DeploymentError { DeploymentError::Destination { name: address.to_string(), reason: reason.into() } }
