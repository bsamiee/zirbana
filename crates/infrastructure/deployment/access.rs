use core::fmt;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::error::Report;
use std::ffi::OsString;

use bollard::models::{ContainerSummary, ContainerSummaryStateEnum, ExecConfig};
use bollard::query_parameters::LogsOptions;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{ExactlyOneError, Itertools};
use nonempty_collections::NEVec;
use secrecy::ExposeSecret;
use tokio::io::{AsyncRead, AsyncWrite};
use zirbana::literal;
use zirbana::names::{Key, Name};
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, LOCAL, ProcessReference, Segment};
use zirbana::resource::Request;
use zirbana_docker::{Docker, Label, Project};
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::services::{Instance, ServicePlacement};
use zirbana_ssh::SshError;
use zirbana_terminal::Operation;
use zirbana_terminal::console::Console;
use zirbana_terminal::process::{ExitStatus, Output};

use crate::application::container::process_name;
use crate::host::paths::EngineHome;
use crate::host::{Host, Run, processors};
use crate::journal::{NativeReceipt, OperationAction, OperationTarget};
use crate::ownership::{WorkloadLabel, checkout, labelled, project};
use crate::plan::{Target, local_resources};
use crate::record::Record;
use crate::requests::{Connect, Logs, Moment, defined};
use crate::state::{Snapshot, local_services};
use crate::{Cancel, DeploymentError, DriverError, RecordError, inventory, remote};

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
    async fn execution(&self, document: &Document, target: &Target, host: &Host, snapshot: Record) -> Result<ExecConfig, DeploymentError> {
        let record = match (&self.client, target) {
            (Client::Postgres(Some(_)) | Client::Redis { account: Some(_), .. }, Target::Local) => local_services(host, &checkout(&document.backend, &host.root), &document.backend).await?,
            _ => snapshot,
        };
        let environment = |variable: &str, Login { instance, user }: &Login| {
            let password = record.stored(instance)?.credential(user, Generated::Password)?;
            Ok::<_, DeploymentError>(Some(vec![format!("{variable}={}", password.expose_secret())]))
        };
        let (command, environment) = match &self.client {
            Client::Shell => (vec!["sh".to_owned()], None),
            Client::Postgres(None) => (["psql", "-X", "-U", "postgres", "-d", "postgres"].map(str::to_owned).into(), None),
            Client::Postgres(Some((login, database))) => (["psql", "-X", "--host=127.0.0.1", "-U", login.user.as_str(), "-d", database].map(str::to_owned).into(), environment("PGPASSWORD", login)?),
            Client::Redis { engine, account: None } => (vec![format!("{engine}-cli")], None),
            Client::Redis { engine, account: Some(login) } => {
                let variable = crate::services::valkey::client_auth(*engine).ok_or(RecordError::UnsupportedClient { engine: *engine })?;
                (vec![format!("{engine}-cli"), "--user".to_owned(), login.user.clone()], environment(variable, login)?)
            }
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

async fn resolve(address: &Address, document: &Document, target: &Target, host: &Host, intent: Intent) -> Result<(NEVec<Destination>, Record), DeploymentError> {
    let environment = target.environment(document)?;
    let (selected, subject) = match address.segments() {
        [Segment::Machine(machine), subject @ ..] => (Some(machine), subject),
        subject => (None, subject),
    };
    if subject.is_empty() && intent == Intent::Logs {
        return Err(unavailable(address, "choose a workload on the machine"));
    }
    let missing = |name| unavailable(address, format!("the environment holds no machine `{name}`"));
    let bound = processors()?;
    let (project, engines, state) = match environment {
        None => {
            let here = literal!(Name, LOCAL);
            if let Some(name) = selected.filter(|&name| subject.is_empty() || name != &here) {
                return Err(missing(name));
            }
            let docker = crate::development::guest::connect(EngineHome::User(&host.home)).await?.ok_or_else(|| DeploymentError::NoDocker { backend: document.backend.clone() })?;
            (checkout(&document.backend, &host.root), vec![(here, Ok(docker))], Snapshot::default())
        }
        Some(named) => {
            let machines = named.machines.iter().filter(|node| selected.is_none_or(|name| node.id.name() == name));
            if let Some(peer) = selected.filter(|_| machines.clone().next().is_none()) {
                return Err(missing(peer));
            }
            let (held, native) = inventory::access_inputs(document, named, host).await;
            let accounts = crate::accounts::Accounts::new(&held.names, native);
            let (mut reached, state) = remote::access(document, named, host, &held, &accounts, machines.clone(), bound).await?;
            let mut connections = machines.map(|node| {
                let name = node.id.name();
                let connection = reached
                    .remove(name)
                    .unwrap_or_else(|| Err(DeploymentError::Unsupported { target: name.clone(), reason: format!("{} has no SSH transport", node.capacity) }))
                    .and_then(|entry| entry.connected(name));
                (name.clone(), connection)
            });
            if let Some(peer) = selected.filter(|_| subject.is_empty()) {
                let (machine, opened) = connections.next().ok_or_else(|| missing(peer))?;
                let connection = opened?;
                return Ok((NEVec::new(Destination::Machine { machine, connection }), state.contents.record));
            }
            let engines = connections.map(|(name, connection)| (name, connection.and_then(|connection| Ok(Docker::connect(zirbana_docker::Host::from(&connection))?)))).collect();
            (project(&document.backend, named.id.name()), engines, state)
        }
    };
    let services = match (subject, environment) {
        ([Segment::App(_) | Segment::Container(_)] | [Segment::App(_), Segment::Process(_), ..], _) => Ok(BTreeMap::new()),
        (_, Some(named)) => zirbana_placement::placement::placed(document, named)
            .map_err(|refusals| DeploymentError::Refused { refusals, environment: Some(named.id.name().clone()) })
            .and_then(|placement| services(address, subject, document, &placement.resources.instances)),
        (_, None) => local_resources(document).and_then(|resources| services(address, subject, document, &resources.instances)),
    };
    let empty = BTreeMap::new();
    let service_matches = services.as_ref().unwrap_or(&empty);
    let listed = stream::iter(engines)
        .map(async |(machine, docker)| {
            let targets = async {
                let docker = docker?;
                let containers = docker.project_containers(&project).await.map_err(DriverError::from)?;
                let task = (intent == Intent::Logs).then(|| task_log(subject, &state, &machine)).flatten();
                Ok::<_, DeploymentError>(
                    containers
                        .into_iter()
                        .filter(|container| intent == Intent::Logs || container.state == Some(ContainerSummaryStateEnum::RUNNING))
                        .filter_map(|container| candidate(subject, &project, container, service_matches, task))
                        .map(|(resource, id, client)| Destination::Container(Box::new(Container { machine: machine.clone(), target: resource, docker: docker.clone(), id, client })))
                        .collect::<Vec<_>>(),
                )
            };
            targets.await.map_err(|error| (machine, error))
        })
        .buffered(bound.get())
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
        None => match (NEVec::try_from_vec(unread), services) {
            (_, Err(error)) => Err(error),
            (Some(unread), Ok(_)) => Err(DeploymentError::Machines(unread)),
            (None, Ok(_)) => Err(unavailable(address, format!("no matching deployed resource in {project}"))),
        },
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
        [Segment::Instance(name)] => (instance.name() == name).then_some(None),
        _ => instance.shares.iter().find(|share| share.owner.segments() == subject).map(|share| Some((share.native_name.clone(), share.native_name.clone()))),
    };
    let matches = match requested {
        Some(Binding::Service(binding)) => vec![(binding.instance, Some((binding.credential_name().into_owned(), binding.share.native_name.clone())))],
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

fn task_log<'state>(subject: &[Segment], state: &'state Snapshot, machine: &Name) -> Option<(&'state str, Option<NonZero<usize>>)> {
    let [Segment::App(_), Segment::Process(_), ..] = subject else { return None };
    state
        .journal()
        .iter()
        .filter_map(|(id, entry)| {
            let (app, process, replica) = match &id.target {
                OperationTarget::Task { app, process, replica } => (app, process, *replica),
                OperationTarget::Seed { app, process, .. } => (app, process, None),
                _ => return None,
            };
            match (id.action, entry.machine(), entry.receipts().last()) {
                (OperationAction::Run, Some(owner), Some(NativeReceipt::Task { container, .. })) if owner.name() == machine && workload(app, process, replica).segments().starts_with(subject) =>
                    Some((entry.at(), id.revision, container.as_str(), replica)),
                _ => None,
            }
        })
        .max()
        .map(|(_, _, container, replica)| (container, replica))
}

fn candidate(
    subject: &[Segment],
    project: &Project,
    container: ContainerSummary,
    services: &BTreeMap<Name, (Address, Client)>,
    task: Option<(&str, Option<NonZero<usize>>)>,
) -> Option<(Address, String, Client)> {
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
                (_, Some((task_id, task_replica))) if task_id == id.as_str() && stored == actual => task_replica,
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

enum Channel {
    Machine(zirbana_ssh::Client),
    Container { docker: Docker, id: String, execution: Box<ExecConfig> },
}

impl Channel {
    async fn attach(self, command: &[OsString], console: Console<impl AsyncRead, impl AsyncWrite + Unpin, impl AsyncWrite + Unpin>) -> Result<ExitStatus, DeploymentError> {
        match self {
            Self::Machine(connection) => {
                let terminal = std::env::var("TERM").unwrap_or_else(|_| "dumb".to_owned());
                Ok(connection.attach((!command.is_empty()).then_some(command), console, &terminal).await?)
            }
            Self::Container { docker, id, execution } => terminal::attached(&docker, &id, *execution, console).await,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Connect {
    pub async fn attach(&self, lifetime: &mut Run, host: &Host) -> Result<ExitStatus, DeploymentError> {
        defined(lifetime, host, async |run, definition| {
            let channel = run.bounded(async || self.channel(definition.document(), host).await).await?;
            run.interruptible(async || channel.attach(&self.command, Console::stdio()?).await).await
        })
        .await
    }

    pub async fn capture(&self, lifetime: &mut Run, host: &Host, (stdout, stderr): (impl AsyncWrite + Unpin, impl AsyncWrite + Unpin)) -> Result<Output<Cancel>, DeploymentError> {
        let input = self.stdin.as_deref().unwrap_or_default().as_bytes();
        let result = defined(lifetime, host, async |run, definition| {
            run.bounded(async || self.channel(definition.document(), host).await?.attach(&self.command, Console::new(input, stdout, stderr, None)).await).await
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
            _ => Err(failure.into()),
        }
    }

    async fn channel(&self, document: &Document, host: &Host) -> Result<Channel, DeploymentError> {
        let (destinations, record) = resolve(&self.name, document, &self.environment, host, Intent::Connect).await?;
        let choose = |choices: ExactlyOneError<_>| unavailable(&self.name, format!("choose one of {}", choices.map(|choice: Destination| choice.to_string()).sorted().format(", ")));
        match destinations.into_iter().exactly_one().map_err(choose)? {
            Destination::Machine { connection, .. } => Ok(Channel::Machine(connection)),
            Destination::Container(container) => {
                let execution = match self.command.as_slice() {
                    [] => container.execution(document, &self.environment, host, record).await?,
                    words => {
                        let argv = words.iter().map(|word| word.to_str().map(str::to_owned).ok_or_else(|| unavailable(&self.name, "Docker commands require UTF-8 arguments")));
                        ExecConfig { cmd: Some(argv.collect::<Result<_, _>>()?), ..ExecConfig::default() }
                    }
                };
                Ok(Channel::Container { docker: container.docker, id: container.id, execution: Box::new(execution) })
            }
        }
    }
}

impl Logs {
    pub async fn read(&self, lifetime: &mut Run, host: &Host, output: (impl AsyncWrite + Unpin, impl AsyncWrite + Unpin)) -> Result<(), DeploymentError> {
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
            let (destinations, _) = run.bounded(async || resolve(name, definition.document(), environment, host, Intent::Logs).await).await?;
            let several = destinations.len() > NonZero::<usize>::MIN;
            let messages = destinations.iter().filter_map(|destination| {
                let Destination::Container(container) = destination else { return None };
                let source = several.then(|| destination.to_string());
                Some(container.docker.api().logs(&container.id, Some(options.clone())).map_ok(move |line| terminal::attributed(source.as_deref(), line)).boxed_local())
            });
            let print = async || terminal::print(stream::select_all(messages), output).await;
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
