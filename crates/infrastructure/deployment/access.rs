use core::fmt;
use core::num::NonZero;
use core::str::FromStr;
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::error::Report;
use std::ffi::OsString;

use bollard::models::{ContainerSummary, ContainerSummaryStateEnum, ExecConfig};
use bollard::query_parameters::LogsOptions;
use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use secrecy::ExposeSecret;
use serde_with::DeserializeFromStr;
use tokio::io::{AsyncRead, AsyncWrite};
use zirbana::literal;
use zirbana::names::{Key, Name};
use zirbana::project::Document;
use zirbana::reference::{Id, Kind, LOCAL, Owner, ProcessReference};
use zirbana::resource::Request;
use zirbana_docker::{Docker, Label, Project};
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::services::{Instance, ServicePlacement};
use zirbana_ssh::SshError;
use zirbana_state::environment::Snapshot;
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationTarget};
use zirbana_terminal::Operation;
use zirbana_terminal::console::Console;
use zirbana_terminal::process::{ExitStatus, Output};

use crate::application::container::process_name;
use crate::host::paths::EngineHome;
use crate::host::{Host, Run, processors};
use crate::ownership::{WorkloadLabel, checkout, labelled, project};
use crate::plan::{Target, local_resources};
use crate::record::{Deployed, Record};
use crate::requests::{Connect, Logs, Moment, defined};
use crate::{Cancel, DeploymentError, DriverError, RecordError, inventory, remote};

// --- [MODULES] -------------------------------------------------------------------------

mod command;
mod terminal;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, DeserializeFromStr, JsonSchema)]
#[schemars(with = "String", description = "A machine, app.process, app.request or container name, optionally prefixed with machine/")]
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
    Machine { machine: Name, connection: zirbana_ssh::Client },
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
    Postgres(Option<(Login, String)>),
    Redis { engine: ServiceEngine, account: Option<Login> },
}

#[derive(Clone, Debug)]
struct Login {
    instance: Name,
    user: String,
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
        document.apps.iter().find(|declared| declared.id.name() == app).and_then(|declared| match declared.resources.get(key) {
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

    fn services<P: ServicePlacement>(&self, document: &Document, instances: &[Instance<P>]) -> Result<BTreeMap<Name, (String, Client)>, DeploymentError> {
        let mut matches = Vec::new();
        match self {
            Self::Request { app, key, process } => {
                let requested = document.apps.iter().find(|declared| declared.id.name() == app).map(|app| Bindings::new(instances).get(app, key)).transpose()?.flatten();
                let target = format!("request:{app}.{key}");
                if requested.is_none() && process.is_none() {
                    return Err(unavailable(&target, "the app declares no resource with this key"));
                }
                matches.extend(requested.and_then(|binding| match binding {
                    Binding::Service(binding) => Some((binding.instance, Some((binding.credential_name(), binding.share.native_name.as_str())), target)),
                    Binding::Process(_) => None,
                }));
            }
            Self::Name(name) | Self::Instance(name) => {
                let explicit = matches!(self, Self::Instance(_));
                matches.extend(instances.iter().filter_map(|instance| {
                    let share = instance.shares.iter().find(|share| matches!(&share.owner, Owner::Backend { name: owner } if owner == name));
                    let selected = instance.name() == name || !explicit && share.is_some();
                    let account = share.map(|share| (Cow::Borrowed(share.native_name.as_str()), share.native_name.as_str()));
                    selected.then(|| (instance, account, format!("{}:{}", Kind::Instance, instance.name())))
                }));
            }
            Self::Machine(_) | Self::Container(_) | Self::Process { .. } => {}
        }
        matches
            .into_iter()
            .map(|(instance, names, target)| {
                let account = |user: Cow<'_, str>| Login { instance: instance.name().clone(), user: user.into_owned() };
                let client = match instance.placed.engine() {
                    Some(ServiceEngine::Postgres) => Client::Postgres(names.map(|(user, database)| (account(user), database.to_owned()))),
                    Some(engine @ (ServiceEngine::Valkey | ServiceEngine::Redis)) => Client::Redis { engine, account: names.map(|(user, _)| account(user)) },
                    Some(ServiceEngine::Seaweedfs | ServiceEngine::Rustfs | ServiceEngine::Traefik | ServiceEngine::Zitadel | ServiceEngine::Cloudflared) => Client::Shell,
                    None => return Err(DeploymentError::Unsupported { target: instance.name().clone(), reason: "the service runs at its provider".to_owned() }),
                };
                Ok((instance.name().clone(), (target, client)))
            })
            .collect()
    }
}

impl Container {
    async fn execution(&self, document: &Document, target: &Target, host: &Host, snapshot: Record) -> Result<ExecConfig, DeploymentError> {
        let record = match (&self.client, target) {
            (Client::Postgres(Some(_)) | Client::Redis { account: Some(_), .. }, Target::Local) =>
                zirbana_state::file::read(&host.records(&checkout(&document.backend, &host.root)), &document.backend).await?,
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
                let variable = crate::services::valkey::engine(*engine).map(zirbana_valkey::container::Engine::password_variable).ok_or(RecordError::UnsupportedClient { engine: *engine })?;
                (vec![format!("{engine}-cli"), "--user".to_owned(), login.user.clone()], environment(variable, login)?)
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
                let docker = crate::development::guest::connect(EngineHome::User(&host.home)).await?.ok_or_else(|| DeploymentError::NoDocker { backend: document.backend.clone() })?;
                (checkout(&document.backend, &host.root), vec![(here, Ok(docker))], None, Snapshot::default())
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
                if let Some(peer) = explicit {
                    let (machine, opened) = connections.next().ok_or_else(|| missing(peer))?;
                    let connection = opened?;
                    return Ok((Destination::Machine { machine, connection }, state.contents.record));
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
                        (name, connection.and_then(|connection| Ok(Docker::connect(zirbana_docker::Host::from(&connection))?)))
                    })
                    .collect();
                (project(&document.backend, named.id.name()), engines, shell, state)
            }
        };
        let services = match (&self.subject, environment) {
            (Subject::Name(_) | Subject::Instance(_) | Subject::Request { .. }, scope) if referenced.is_none() => match scope {
                Some(named) => zirbana_placement::placement::placed(document, named)
                    .map_err(|refusals| DeploymentError::Refused { refusals, environment: Some(named.id.name().clone()) })
                    .and_then(|placement| self.subject.services(document, &placement.resources.instances)),
                None => local_resources(document).and_then(|resources| self.subject.services(document, &resources.instances)),
            },
            _ => Ok(BTreeMap::new()),
        };
        let explicit_resource = matches!(&self.subject, Subject::Request { process: None, .. });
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
                Ok((destination, state.contents.record))
            }
            Err(choices) => {
                let choices = choices.map(|choice| choice.choice()).sorted().join(", ");
                match (choices.is_empty(), NEVec::try_from_vec(unread), services) {
                    (false, _, _) => Err(unavailable(&self.written, format!("choose one of {choices}"))),
                    (true, _, Err(error)) if explicit_resource => Err(error),
                    (true, Some(unread), _) => Err(DeploymentError::Machines(unread)),
                    (true, None, Err(part)) => Err(part),
                    (true, None, Ok(_)) => Err(unavailable(&self.written, format!("no matching deployed resource in {project}"))),
                }
            }
        }
    }

    fn task_log<'state>(&self, state: &'state Snapshot<Deployed>, machine: &Name, referenced: Option<&ProcessReference>) -> Option<(&'state str, Option<NonZero<usize>>)> {
        state
            .journal()
            .iter()
            .filter_map(|(id, entry)| {
                let (app, process, replica) = match &id.target {
                    OperationTarget::Task { app, process, replica } => (app, process, *replica),
                    OperationTarget::Seed { app, process, .. } => (app, process, None),
                    _ => return None,
                };
                let targeted =
                    matches!(&self.subject, Subject::Process { process: Some(_), .. } | Subject::Request { process: Some(_), .. }) && self.subject.matches_process(app.name(), process, replica);
                let aliased = referenced.is_some_and(|target| &target.app == app && &target.process == process);
                match (id.action, entry.machine(), entry.receipts().last()) {
                    (OperationAction::Run, Some(owner), Some(NativeReceipt::Task { container, .. })) if owner.name() == machine && (targeted || aliased) =>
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
        match labelled(labels, WorkloadLabel::Application) {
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
                (actual == project.container_name(identity.name())).then_some(())?;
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
            run.bounded(async || channel.attach(&self.command, Console::stdio()?).await).await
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
        let (destination, record) = self.name.resolve(document, &self.environment, host, Intent::Connect).await?;
        match destination {
            Destination::Machine { connection, .. } => Ok(Channel::Machine(connection)),
            Destination::Container(container) => {
                let execution = match self.command.as_slice() {
                    [] => container.execution(document, &self.environment, host, record).await?,
                    words => {
                        let argv = words.iter().map(|word| word.to_str().map(str::to_owned).ok_or_else(|| unavailable(&self.name.written, "Docker commands require UTF-8 arguments")));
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
        let seconds =
            |time: &Option<Moment>| time.map_or(Ok(0), |Moment(at)| i32::try_from(at.as_second()).map_err(|_| unavailable(&name.written, format!("{at} is outside Docker's log timestamp range"))));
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
            let (destination, _) = run.bounded(async || name.resolve(definition.document(), environment, host, Intent::Logs).await).await?;
            let Destination::Container(container) = destination else { return Err(unavailable(&name.written, "choose a workload on the machine")) };
            let print = async || terminal::print(container.docker.api().logs(&container.id, Some(options)), output).await;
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

fn unavailable(address: &str, reason: impl Into<String>) -> DeploymentError { DeploymentError::Destination { name: address.to_owned(), reason: reason.into() } }
