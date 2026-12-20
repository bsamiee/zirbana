use core::fmt;
use core::num::NonZero;
use core::str::FromStr;
use std::collections::BTreeMap;
use std::error::Report;
use std::ffi::OsString;
use std::process::ExitCode;

use bollard::models::{ContainerSummary, ContainerSummaryStateEnum};
use bollard::query_parameters::LogsOptions;
use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use zirbana_docker::endpoint::{Docker, dialed};
use zirbana_docker::project::{Label, Project, labelled, project};
use zirbana_document::catalog::Member;
use zirbana_document::definition::Document;
use zirbana_document::host::SYSTEM;
use zirbana_document::identity::{Id, Kind, LOCAL, Owner, ProcessReference};
use zirbana_document::literal;
use zirbana_document::names::{Key, Name};
use zirbana_document::service::Request;
use zirbana_plan::connection::{Binding, bindings};
use zirbana_plan::folder::EngineHome;
use zirbana_plan::instances::{Hosting, Instance};
use zirbana_ssh::connection::Connection;
use zirbana_state::environment::EnvironmentState;
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationTarget};

use crate::application::process::process_name;
use crate::error::{DeploymentError, DriverError};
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
pub enum Intent {
    Connect,
    Logs,
}

#[derive(Debug)]
pub struct Resolved {
    pub destination: Destination,
    pub unavailable: Vec<(Name, DeploymentError)>,
}

#[derive(Debug)]
pub enum Destination {
    Machine { machine: Name, connection: Connection },
    Container(Container),
}

#[derive(Debug)]
pub struct Container {
    pub machine: Name,
    pub target: String,
    pub docker: Docker,
    pub id: String,
    client: Client,
}

#[derive(Clone, Debug)]
enum Client {
    Shell,
    Postgres(Option<String>),
    Redis(Member),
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

    fn services<P>(&self, document: &Document, instances: &[Instance<P>], member: impl Fn(&P) -> Option<Member>) -> Result<BTreeMap<Name, (String, Client)>, DeploymentError> {
        let mut matches = Vec::new();
        match self {
            Self::Request { app, key, .. } => {
                let requested = document
                    .apps
                    .iter()
                    .find(|declared| declared.id.name() == app)
                    .and_then(|app| bindings(app, instances).find_map(|(property, _, bound)| (property == key).then_some(bound)))
                    .transpose()?;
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
                let client = match member(&instance.placed) {
                    Some(Member::Postgres) => Client::Postgres(share.map(|share| share.spelling.clone())),
                    Some(engine @ (Member::Valkey | Member::Redis)) => Client::Redis(engine),
                    Some(Member::Seaweedfs | Member::Rustfs | Member::Traefik | Member::Zitadel | Member::Cloudflared) => Client::Shell,
                    None => return Err(DeploymentError::Unsupported { target: instance.name().clone(), reason: "the service runs at its provider".to_owned() }),
                };
                Ok((instance.name().clone(), (target, client)))
            })
            .collect()
    }
}

impl Container {
    #[must_use]
    pub fn program(&self) -> Vec<String> {
        match &self.client {
            Client::Shell => vec!["sh".to_owned()],
            Client::Postgres(share) => {
                let database = share.as_deref().unwrap_or("postgres");
                ["psql", "-X", "-U", database, "-d", database].map(str::to_owned).into()
            }
            Client::Redis(engine) => vec![format!("{engine}-cli")],
        }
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

impl Resolved {
    fn report(self) -> Destination {
        self.unavailable.into_iter().for_each(|(machine, error)| {
            tracing::warn!(%machine, error = %Report::new(error), "could not inspect the requested resource on this machine");
        });
        self.destination
    }
}

// --- [RESOLUTION] ----------------------------------------------------------------------

impl Address {
    pub async fn resolve(&self, document: &Document, target: &Target, host: &Host, intent: Intent) -> Result<Resolved, DeploymentError> {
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
                (project(&document.backend, &here), vec![(here, Ok(docker))], None, EnvironmentState::default())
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
                    return Ok(Resolved { destination: Destination::Machine { machine, connection }, unavailable: Vec::new() });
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
                        self.subject.services(document, &placement.resources.instances, |placed| match placed.form {
                            Hosting::Machine { member, .. } => Some(member),
                            Hosting::Vendor(_) => None,
                        })
                    }),
                None => local_resources(document).and_then(|resources| self.subject.services(document, &resources.instances, |member| Some(*member))),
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
                    let task = (intent == Intent::Logs).then(|| self.task_log(&state, &machine)).flatten();
                    Ok::<_, DeploymentError>(
                        containers
                            .into_iter()
                            .filter(|container| intent == Intent::Logs || container.state == Some(ContainerSummaryStateEnum::RUNNING))
                            .filter_map(|container| self.candidate(&project, container, service_matches, referenced, task))
                            .map(|(target, id, client)| Destination::Container(Container { machine: machine.clone(), target, docker: docker.clone(), id, client }))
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
            Ok(destination) => Ok(Resolved { destination, unavailable: unread }),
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

    fn task_log<'state>(&self, state: &'state EnvironmentState, machine: &Name) -> Option<&'state str> {
        state
            .journal()
            .iter()
            .filter_map(|(id, entry)| {
                let (app, process, replica) = match &id.target {
                    OperationTarget::Task { app, process, replica } => (app, process, *replica),
                    OperationTarget::Seed { app, process, .. } => (app, process, None),
                    _ => return None,
                };
                match (id.action, entry.machine(), entry.receipts().last(), &self.subject) {
                    (OperationAction::Run, Some(owner), Some(NativeReceipt::Task { container, .. }), Subject::Process { process: Some(_), .. } | Subject::Request { process: Some(_), .. })
                        if owner.name() == machine && self.subject.matches_process(app.name(), process, replica) =>
                        Some((entry.at(), container.as_str())),
                    _ => None,
                }
            })
            .max()
            .map(|(_, container)| container)
    }

    fn candidate(
        &self,
        project: &Project,
        container: ContainerSummary,
        services: &BTreeMap<Name, (String, Client)>,
        referenced: Option<&ProcessReference>,
        task: Option<&str>,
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
                let index = match actual.strip_prefix(&prefix)? {
                    "" => None,
                    _ if task == Some(id.as_str()) && stored == actual => None,
                    suffix => Some(replica(suffix.strip_prefix('.')?)?),
                };
                let session = labelled(labels, Label::Session).is_some() && stored.parse::<Id<{ Kind::Container }>>().is_ok_and(|id| id.name() == process);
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
    let resolved = run.bounded(async || address.resolve(document, target, host, Intent::Connect).await).await?;
    match resolved.report() {
        Destination::Machine { connection, .. } => run.interruptible(async || Ok(connection.shell(command).await?)).await,
        Destination::Container(container) => {
            let argv = match command {
                [] => container.program(),
                [_, ..] =>
                    command.iter().map(|arg| arg.to_str().map(str::to_owned).ok_or_else(|| unavailable(&address.written, "Docker commands require UTF-8 arguments"))).collect::<Result<_, _>>()?,
            };
            terminal::attached(run, &container.docker, &container.id, argv).await
        }
    }
}

pub async fn logs(run: &mut Run, document: &Document, target: &Target, host: &Host, address: &Address, options: LogsOptions) -> Result<(), DeploymentError> {
    let resolved = run.bounded(async || address.resolve(document, target, host, Intent::Logs).await).await?;
    let Destination::Container(Container { docker, id, .. }) = resolved.report() else { return Err(unavailable(&address.written, "choose a workload on the machine")) };
    let follow = options.follow;
    let print = async || terminal::print(docker.logs(&id, Some(options))).await;
    match follow {
        true => run.held(print).await,
        false => run.bounded(print).await,
    }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod command;
mod terminal;
