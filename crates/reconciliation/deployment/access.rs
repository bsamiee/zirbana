use core::fmt;
use core::num::NonZero;
use core::str::FromStr;
use std::collections::BTreeMap;
use std::error::Report;
use std::ffi::OsString;
use std::process::ExitCode;

use bollard::models::{ContainerSummary, ContainerSummaryStateEnum, ExecConfig};
use bollard::query_parameters::LogsOptions;
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use secrecy::ExposeSecret;
use tokio::io::{AsyncRead, AsyncWrite};
use nonempty_collections::NEVec;
use zirbana_docker::endpoint::{Docker, dialed};
use zirbana_docker::project::{Label, Project, labelled, project};
use zirbana_document::catalog::Member;
use zirbana_document::definition::Document;
use zirbana_document::host::SYSTEM;
use zirbana_document::identity::{Id, Kind, LOCAL, Owner, ProcessReference};
use zirbana_document::literal;
use zirbana_document::names::{Key, Name};
use zirbana_document::secret::Generated;
use zirbana_document::service::Request;
use zirbana_plan::connection::{Binding, Bindings};
use zirbana_document::host::paths::{EngineHome, Location, Directory};
use zirbana_plan::PlanError;
use zirbana_plan::services::{Instance, InstanceForm};
use zirbana_ssh::SshError;
use zirbana_ssh::connection::Connection;
use zirbana_ssh::exec::Privilege;
use zirbana_shares::error::ShareFailure;
use zirbana_state::environment::Snapshot;
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationTarget};
use zirbana_state::record::Record;
use zirbana_terminal::console::Console;
use zirbana_terminal::process::{CapturedExit, Termination};
use zirbana_terminal::TerminalError;

use crate::application::process::process_name;
use crate::{Cancel, DeploymentError, DriverError};
use crate::host::{Host, Run, processors};
use crate::plan::{Target, local_resources};
use crate::{inventory, remote};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Address {
    written: String,
    machine: Option<Name>,
    subject: Subject,
}

#[derive(Debug, Clone)]
enum Subject {
    Machine(Name),
    Container(Name),
    Instance(Name),
    Name(Name),
    Process { app: Name, process: Option<(Name, Option<NonZero<usize>>)> },
    Request { app: Name, key: Key, process: Option<Name> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Intent {
    Connect,
    Logs,
}

#[derive(Debug)]
enum Destination {
    Machine { machine: Name, connection: Connection },
    Container(Box<Container>),
}

#[derive(Debug)]
struct Container {
    machine: Name,
    target: String,
    docker: Docker,
    id: String,
    client: Client,
}

#[derive(Clone, Debug)]
enum Client {
    Shell,
    Postgres(Option<(Name, String)>),
    Redis { member: Member, account: Option<(Name, String)> },
}

impl FromStr for Address {
    type Err = DeploymentError;

    fn from_str(written: &str) -> Result<Self, Self::Err> {
        let malformed = || unavailable(written, "expected a machine, container, instance, app process or app request");
        let (machine, raw) = match written.split_once('/') {
            Some((machine, raw)) => {
                let name = match machine.split_once(':') {
                    Some((kind, name)) if matches!(kind.parse::<Kind>(), Ok(Kind::Machine)) => name,
                    Some(_) => return Err(malformed()),
                    None => machine,
                };
                (Some(Name::try_new(name).map_err(|error| unavailable(written, error.to_string()))?), raw)
            }
            None => (None, written),
        };
        let parse = |value: &str| Name::try_new(value).map_err(|error| unavailable(written, error.to_string()));
        let (kind, raw) = raw.split_once(':').map_or((None, raw), |(kind, raw)| (Some(kind), raw));
        let mut parts = raw.split('.');
        let app = parts.next().ok_or_else(malformed)?;
        let detail = parts.next();
        let index = parts.next();
        let subject = match (kind, kind.map(str::parse::<Kind>), detail, index) {
            (_, Some(Ok(Kind::Machine)), None, None) if machine.is_none() => Subject::Machine(parse(app)?),
            (_, Some(Ok(Kind::Container)), None, None) => Subject::Container(parse(app)?),
            (_, Some(Ok(Kind::Instance)), None, None) => Subject::Instance(parse(app)?),
            (None, None, None, None) => Subject::Name(parse(app)?),
            (None, None, Some(item), None) => match Key::try_new(item) {
                Ok(key) => Subject::Request { app: parse(app)?, key, process: Name::try_new(item).ok() },
                Err(_) => Subject::Process { app: parse(app)?, process: Some((parse(item)?, None)) },
            },
            (Some("request"), _, Some(item), None) => {
                let key = Key::try_new(item).map_err(|error| unavailable(written, error.to_string()))?;
                Subject::Request { app: parse(app)?, key, process: None }
            }
            (_, Some(Ok(Kind::App)), None, None) => Subject::Process { app: parse(app)?, process: None },
            (_, Some(Ok(Kind::App)) | None, Some(process), index) => {
                let replica = index.map(|value| replica(value).ok_or_else(malformed)).transpose()?;
                Subject::Process { app: parse(app)?, process: Some((parse(process)?, replica)) }
            }
            _ => return Err(malformed()),
        };
        parts.next().is_none().then_some(Self { written: written.to_owned(), machine, subject }).ok_or_else(malformed)
    }
}

impl fmt::Display for Address {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.write_str(&self.written) }
}

impl Subject {
    fn refers_to<'document>(&self, document: &'document Document) -> Option<&'document ProcessReference> {
        let Self::Request { app, key, .. } = self else { return None };
        document.apps.iter().find(|declared| declared.id.name() == app).and_then(|declared| match declared.needs.get(key) {
            Some(Request::Process(reference)) => Some(reference),
            _ => None,
        })
    }

    fn matches_process(&self, app: &Name, process: &Name, replica: Option<NonZero<usize>>) -> bool {
        match self {
            Self::Name(asked) | Self::Process { app: asked, process: None } => asked == app,
            Self::Process { app: asked, process: Some((name, index)) } => asked == app && name == process && index.is_none_or(|index| Some(index) == replica),
            Self::Request { app: asked, key: _, process: Some(name) } => asked == app && name == process,
            Self::Request { process: None, .. } | Self::Machine(_) | Self::Container(_) | Self::Instance(_) => false,
        }
    }

    fn services<P: InstanceForm>(&self, document: &Document, instances: &[Instance<P>]) -> Result<BTreeMap<Name, (String, Client)>, DeploymentError> {
        let mut matches = Vec::new();
        match self {
            Self::Request { app, key, .. } => {
                let requested = document
                    .apps
                    .iter()
                    .find(|declared| declared.id.name() == app)
                    .map(|app| Bindings::new(instances).get(app, key))
                    .transpose()?.flatten();
                matches.extend(requested.and_then(|binding| match binding {
                    Binding::Service(binding) => Some((binding.instance, Some(binding.share), format!("request:{app}.{key}"))),
                    Binding::Process(_) => None,
                }));
            }
            Self::Name(name) | Self::Instance(name) => {
                let explicit = matches!(self, Self::Instance(_));
                matches.extend(instances.iter().filter_map(|instance| {
                    let share = instance.shares.iter().find(|share| matches!(&share.owner, Owner::Backend { name: owner } if owner == name));
                    let selected = instance.name() == name || !explicit && share.is_some();
                    selected.then(|| (instance, share, format!("{}:{}", Kind::Instance, instance.name())))
                }));
            }
            Self::Machine(_) | Self::Container(_) | Self::Process { .. } => {}
        }
        matches
            .into_iter()
            .map(|(instance, share, target)| {
                let account = share.map(|share| (instance.name().clone(), share.spelling.clone()));
                let client = match instance.placed.member() {
                    Some(Member::Postgres) => Client::Postgres(account),
                    Some(member @ (Member::Valkey | Member::Redis)) => Client::Redis { member, account },
                    Some(Member::Seaweedfs | Member::Rustfs | Member::Traefik | Member::Zitadel | Member::Cloudflared) => Client::Shell,
                    None => return Err(DeploymentError::Unsupported { target: instance.name().clone(), reason: "the service runs at its provider".to_owned() }),
                };
                Ok((instance.name().clone(), (target, client)))
            })
            .collect()
    }
}

impl Container {
    async fn execution(&self, document: &Document, target: &Target, host: &Host, snapshot: Record) -> Result<ExecConfig, DeploymentError> {
        let account = match &self.client {
            Client::Shell => None,
            Client::Postgres(account) | Client::Redis { account, .. } => account.as_ref(),
        };
        let record = match (account, target) {
            (Some(_), Target::Local) => {
                let folder = EngineHome::User(&host.home).path(Location::Directory(Directory::Store));
                zirbana_state::file::read(&folder, &document.backend).await?
            }
            _ => snapshot,
        };
        let account = account.map(|(instance, user)| {
            let stored = record.instances.get(instance).ok_or_else(|| PlanError::Unrecorded { instance: instance.clone() })?;
            let password = stored.share_secret(user, Generated::Password).ok_or_else(|| ShareFailure::Keyless { instance: instance.clone(), share: user.clone(), word: Generated::Password })?;
            Ok::<_, DeploymentError>((user.as_str(), password.expose_secret()))
        }).transpose()?;
        let (command, environment) = match (&self.client, account) {
            (Client::Shell, _) => (vec!["sh".to_owned()], None),
            (Client::Postgres(_), None) => (["psql", "-X", "-U", "postgres", "-d", "postgres"].map(str::to_owned).into(), None),
            (Client::Postgres(_), Some((database, password))) => (
                ["psql", "-X", "--host=127.0.0.1", "-U", database, "-d", database].map(str::to_owned).into(),
                Some(vec![format!("PGPASSWORD={password}")]),
            ),
            (Client::Redis { member, .. }, None) => (vec![format!("{member}-cli")], None),
            (Client::Redis { member, .. }, Some((user, password))) => {
                let variable = zirbana_document::catalog::redis::client_auth(*member).ok_or(ShareFailure::Unshared { member: *member })?;
                (vec![format!("{member}-cli"), "--user".to_owned(), user.to_owned()], Some(vec![format!("{variable}={password}")]))
            }
        };
        Ok(ExecConfig { cmd: Some(command), env: environment, ..ExecConfig::default() })
    }
}

impl Destination {
    fn choice(&self) -> String {
        match self {
            Self::Machine { machine, .. } => format!("{}:{machine}", Kind::Machine),
            Self::Container(container) => format!("{}/{}", container.machine, container.target),
        }
    }
}

// --- [RESOLUTION] ----------------------------------------------------------------------

impl Address {
    async fn resolve(&self, document: &Document, target: &Target, host: &Host, intent: Intent) -> Result<(Destination, Record), DeploymentError> {
        let environment = target.environment(document)?;
        let referenced = self.subject.refers_to(document);
        let explicit = match (&self.subject, intent) {
            (Subject::Machine(_), Intent::Logs) => return Err(unavailable(&self.written, "choose a workload on the machine")),
            (Subject::Machine(machine), Intent::Connect) => Some(machine),
            _ => None,
        };
        let selected = explicit.or(self.machine.as_ref());
        let missing = |name| unavailable(&self.written, format!("the environment holds no machine `{name}`"));
        let bound = processors()?;
        let (project, engines, shell, state) = match environment {
            None => {
                let here = literal!(Name, LOCAL);
                if let Some(name) = selected.filter(|&name| explicit.is_some() || name != &here) {
                    return Err(missing(name));
                }
                let docker = zirbana_docker::endpoint::local(SYSTEM, EngineHome::User(&host.home)).await?.ok_or_else(|| DeploymentError::NoDocker { backend: document.backend.clone() })?;
                (project(&document.backend, &here), vec![(here, Ok(docker))], None, Snapshot::default())
            }
            Some(named) => {
                let machines = named.machines.iter().filter(|node| selected.is_none_or(|name| node.id.name() == name));
                if let Some(peer) = selected.filter(|_| machines.clone().next().is_none()) {
                    return Err(missing(peer));
                }
                let (held, native) = inventory::access_inputs(document, named, host).await;
                let accounts = zirbana_vendors::account::Accounts::new(&held.names, native);
                let (mut reached, state) = remote::access(document, named, host, &held, &accounts, machines.clone(), bound).await?;
                let mut connections = machines.map(|node| {
                    let name = node.id.name();
                    let connection = reached
                        .remove(name)
                        .unwrap_or_else(|| Err(DeploymentError::Unsupported { target: name.clone(), reason: format!("{} has no SSH transport", node.capacity) }))
                        .and_then(|entry| entry.connected(name));
                    (name.clone(), connection)
                });
                if let Some(peer) = explicit {
                    let (machine, opened) = connections.next().ok_or_else(|| missing(peer))?;
                    let connection = opened?;
                    return Ok((Destination::Machine { machine, connection }, state.record));
                }
                let bare = match (&self.subject, selected, intent) {
                    (Subject::Name(machine), None, Intent::Connect) => Some(machine),
                    _ => None,
                };
                let mut shell = None;
                let engines = connections
                    .map(|(name, connection)| {
                        if bare == Some(&name) {
                            shell = connection.as_ref().ok().map(|connection| Destination::Machine { machine: name.clone(), connection: connection.clone() });
                        }
                        (name, connection.and_then(|connection| Ok(dialed(&connection)?)))
                    })
                    .collect();
                (project(&document.backend, named.id.name()), engines, shell, state)
            }
        };
        let services = match (&self.subject, environment) {
            (Subject::Name(_) | Subject::Instance(_) | Subject::Request { .. }, scope) if referenced.is_none() => match scope {
                Some(named) =>
                    zirbana_plan::placement::placed(document, named).map_err(|refusals| DeploymentError::Refused { refusals, environment: Some(named.id.name().clone()) }).and_then(|placement| {
                        self.subject.services(document, &placement.resources.instances)
                    }),
                None => local_resources(document).and_then(|resources| self.subject.services(document, &resources.instances)),
            },
            _ => Ok(BTreeMap::new()),
        };
        let empty = BTreeMap::new();
        let service_matches = services.as_ref().unwrap_or(&empty);
        let listed = stream::iter(engines)
            .map(async |(machine, docker)| {
                let targets = async {
                    let docker = docker?;
                    let containers = docker.project_containers(&project).await.map_err(DriverError::from)?;
                    let task = (intent == Intent::Logs).then(|| self.task_log(&state, &machine, referenced)).flatten();
                    Ok::<_, DeploymentError>(
                        containers
                            .into_iter()
                            .filter(|container| intent == Intent::Logs || container.state == Some(ContainerSummaryStateEnum::RUNNING))
                            .filter_map(|container| self.candidate(&project, container, service_matches, referenced, task))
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
        match found.into_iter().flatten().chain(shell).exactly_one() {
            Ok(destination) => {
                unread.into_iter().for_each(|(machine, error)| {
                    tracing::warn!(%machine, error = %Report::new(error), "could not inspect the requested resource on this machine");
                });
                Ok((destination, state.record))
            }
            Err(choices) => {
                let choices = choices.map(|choice| choice.choice()).sorted().join(", ");
                match (choices.is_empty(), NEVec::try_from_vec(unread), services) {
                    (false, _, _) => Err(unavailable(&self.written, format!("choose one of {choices}"))),
                    (true, Some(unread), _) => Err(DeploymentError::Machines(unread)),
                    (true, None, Err(part)) => Err(part),
                    (true, None, Ok(_)) => Err(unavailable(&self.written, format!("no matching deployed resource in {project}"))),
                }
            }
        }
    }

    fn task_log<'state>(&self, state: &'state Snapshot, machine: &Name, referenced: Option<&ProcessReference>) -> Option<(&'state str, Option<NonZero<usize>>)> {
        state
            .journal()
            .iter()
            .filter_map(|(id, entry)| {
                let (app, process, replica) = match &id.target {
                    OperationTarget::Task { app, process, replica } => (app, process, *replica),
                    OperationTarget::Seed { app, process, .. } => (app, process, None),
                    _ => return None,
                };
                let targeted = matches!(&self.subject, Subject::Process { process: Some(_), .. } | Subject::Request { process: Some(_), .. })
                    && self.subject.matches_process(app.name(), process, replica);
                let aliased = referenced.is_some_and(|target| &target.app == app && &target.process == process);
                match (id.action, entry.machine(), entry.receipts().last()) {
                    (OperationAction::Run, Some(owner), Some(NativeReceipt::Task { container, .. }))
                        if owner.name() == machine && (targeted || aliased) =>
                        Some((entry.at(), id.revision, container.as_str(), replica)),
                    _ => None,
                }
            })
            .max()
            .map(|(_, _, container, replica)| (container, replica))
    }

    fn candidate(
        &self,
        project: &Project,
        container: ContainerSummary,
        services: &BTreeMap<Name, (String, Client)>,
        referenced: Option<&ProcessReference>,
        task: Option<(&str, Option<NonZero<usize>>)>,
    ) -> Option<(String, String, Client)> {
        let labels = container.labels.as_ref();
        let actual = container.names.as_deref()?.first()?.trim_start_matches('/');
        let stored = labelled(labels, Label::Name)?;
        let id = container.id?;
        match labelled(labels, Label::Application) {
            Some(label) => {
                let reference = ProcessReference::from_hostname(label).ok()?;
                let (app, process) = (reference.app.name(), &reference.process);
                let prefix = process_name(project, app, process, None);
                let index = match (actual.strip_prefix(&prefix)?, task) {
                    ("", _) => None,
                    (_, Some((task_id, task_replica))) if task_id == id.as_str() && stored == actual => task_replica,
                    (suffix, _) => Some(replica(suffix.strip_prefix('.')?)?),
                };
                let session = labelled(labels, Label::Session).is_some() && stored.parse::<Id<{ Kind::Container }>>().is_ok_and(|candidate| candidate.name() == process);
                let selected = self.subject.matches_process(app, process, index) || referenced == Some(&reference);
                (selected && (stored == actual || session)).then_some(())?;
                let replica = index.map_or_else(String::new, |index| format!(".{index}"));
                Some((format!("{}:{app}.{process}{replica}", Kind::App), id, Client::Shell))
            }
            None => {
                let identity = stored.parse::<Id<{ Kind::Container }>>().ok()?;
                (actual == zirbana_docker::project::name(project, identity.name())).then_some(())?;
                let selected = services.get(identity.name());
                match (&self.subject, selected) {
                    (_, Some((target, client))) => Some((target.clone(), id, client.clone())),
                    (Subject::Name(name) | Subject::Container(name), None) if name == identity.name() => Some((identity.to_string(), id, Client::Shell)),
                    _ => None,
                }
            }
        }
    }
}

fn replica(text: &str) -> Option<NonZero<usize>> {
    match text.as_bytes() {
        [b'1'..=b'9', digits @ ..] if digits.iter().all(u8::is_ascii_digit) => text.parse().ok(),
        _ => None,
    }
}

fn unavailable(address: &str, reason: impl Into<String>) -> DeploymentError { DeploymentError::Destination { name: address.to_owned(), reason: reason.into() } }

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn connect(run: &mut Run, document: &Document, target: &Target, host: &Host, address: &Address, command: &[OsString]) -> Result<ExitCode, DeploymentError> {
    let destination = run.bounded(async || opened(document, target, host, address, command).await).await?;
    run.interruptible(async || destination.attach(command, Console::stdio()?).await.map(ExitCode::from)).await
}

pub async fn connect_captured(
    run: &mut Run, document: &Document, target: &Target, host: &Host, address: &Address, command: &[OsString],
    (input, stdout, stderr): (Option<&[u8]>, impl AsyncWrite + Unpin, impl AsyncWrite + Unpin),
) -> Result<CapturedExit<Cancel>, DeploymentError> {
    let result = run.bounded(async || {
        let destination = opened(document, target, host, address, command).await?;
        destination.attach(command, Console::new(input.unwrap_or_default(), stdout, stderr, None)).await
    }).await;
    let mut exit = CapturedExit::new(None, None);
    match result {
        Ok(Termination::Exited(code)) => exit.code = Some(code.into()),
        Ok(Termination::Signalled(signal)) => exit.signal = Some(signal.as_raw()),
        Err(DeploymentError::Ended { cancel, .. }) => exit.interruption = Some(cancel),
        Err(DeploymentError::Terminal(TerminalError::SendInput(error) | TerminalError::ReadInput(error))
            | DeploymentError::Ssh(SshError::ShellIo { source: TerminalError::SendInput(error) | TerminalError::ReadInput(error), .. })) => exit.input_error = Some(error),
        Err(DeploymentError::Terminal(TerminalError::WriteOutput(error))
            | DeploymentError::Ssh(SshError::ShellIo { source: TerminalError::WriteOutput(error), .. })) => exit.stdout_error = Some(error),
        Err(DeploymentError::Terminal(TerminalError::WriteError(error))
            | DeploymentError::Ssh(SshError::ShellIo { source: TerminalError::WriteError(error), .. })) => exit.stderr_error = Some(error),
        Err(error) => return Err(error),
    }
    Ok(exit)
}

enum Channel {
    Machine(Connection),
    Container { docker: Docker, id: String, execution: Box<ExecConfig> },
}

async fn opened(document: &Document, target: &Target, host: &Host, address: &Address, command: &[OsString]) -> Result<Channel, DeploymentError> {
    let (destination, record) = address.resolve(document, target, host, Intent::Connect).await?;
    match destination {
        Destination::Machine { connection, .. } => Ok(Channel::Machine(connection)),
        Destination::Container(container) => {
            let execution = match command {
                [] => container.execution(document, target, host, record).await?,
                [_, ..] => {
                    let argv = command.iter().map(|arg| arg.to_str().map(str::to_owned).ok_or_else(|| unavailable(&address.written, "Docker commands require UTF-8 arguments"))).collect::<Result<_, _>>()?;
                    ExecConfig { cmd: Some(argv), ..ExecConfig::default() }
                }
            };
            Ok(Channel::Container { docker: container.docker, id: container.id, execution: Box::new(execution) })
        }
    }
}

impl Channel {
    async fn attach(self, command: &[OsString], console: Console<impl AsyncRead, impl AsyncWrite + Unpin, impl AsyncWrite + Unpin>) -> Result<Termination, DeploymentError> {
        match self {
            Self::Machine(connection) => {
                let terminal = std::env::var("TERM").unwrap_or_else(|_| "dumb".to_owned());
                let launch = command.first().map(|_| (command, Privilege::Login));
                Ok(connection.attach(launch, console, &terminal).await?)
            }
            Self::Container { docker, id, execution } => terminal::attached(&docker, &id, *execution, console).await,
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct LogOptions {
    pub follow: bool,
    pub timestamps: bool,
    pub tail: Option<usize>,
    pub since: Option<Timestamp>,
    pub until: Option<Timestamp>,
}

pub async fn logs(
    run: &mut Run, document: &Document, target: &Target, host: &Host, address: &Address,
    request: LogOptions, output: (impl AsyncWrite + Unpin, impl AsyncWrite + Unpin),
) -> Result<(), DeploymentError> {
    let seconds = |time: Option<Timestamp>| {
        time.map(|at| i32::try_from(at.as_second()).map_err(|_| unavailable(&address.written, format!("{at} is outside Docker's log timestamp range")))).transpose().map(Option::unwrap_or_default)
    };
    let LogOptions { follow, timestamps, tail, since, until } = request;
    let options = LogsOptions {
        stdout: true, stderr: true, follow, timestamps, since: seconds(since)?, until: seconds(until)?,
        tail: tail.map_or_else(|| LogsOptions::default().tail, |lines| lines.to_string()),
    };
    let (destination, _) = run.bounded(async || address.resolve(document, target, host, Intent::Logs).await).await?;
    let Destination::Container(container) = destination else { return Err(unavailable(&address.written, "choose a workload on the machine")) };
    let print = async || terminal::print(container.docker.logs(&container.id, Some(options)), output).await;
    if follow { run.held(print).await } else { run.bounded(print).await }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod command;
mod terminal;
