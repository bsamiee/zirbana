use std::collections::BTreeSet;
use std::error::Report;
use std::ffi::OsString;

use async_trait::async_trait;
use bollard::models::{ContainerSummary, ContainerSummaryStateEnum, ExecConfig};
use futures::{StreamExt, stream};
use itertools::Itertools;
use secrecy::ExposeSecret;
use tokio::io::{AsyncRead, AsyncWrite};
use zirbana::machine::{Machine, Reach};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Kind, Segment};
use zirbana::values::View;
use zirbana_docker::containers::names;
use zirbana_docker::{Docker, Label};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::services::{Instance, ServicePlacement};
use zirbana_postgres::Connection;
use zirbana_postgres::installation::{ADMINISTRATOR, PORT};
use zirbana_terminal::console::Console;
use zirbana_terminal::process::ExitStatus;

use crate::application::container::process_name;
use crate::application::task::TaskRun;
use crate::definition::target::{Target, local_resources, placement};
use crate::host::ownership::{Component, NAMESPACE, ServiceRole, labelled};
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::requests::access::Connect;
use crate::requests::{Command, Streams, defined_in};
use crate::state::Snapshot;
use crate::state::record::Record;
use crate::{Cancel, DeploymentError};

// --- [MODULES] -------------------------------------------------------------------------

mod command;
mod logs;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [LOOKUP]

struct Lookup<'run> {
    address: &'run Address,
    subject: &'run [Segment],
    operator: Operator<'run>,
    state: Snapshot,
    machines: Vec<(Name, Option<&'run Machine>)>,
}

struct Container {
    address: Address,
    docker: Docker,
    id: String,
    is_running: bool,
    service: Option<Service>,
}

impl<'run> Lookup<'run> {
    async fn open(run: &Run, address: &'run Address, document: &'run Document, target: &Target, host: &'run Host) -> Result<Self, DeploymentError> {
        let environment = target.environment(document)?;
        let (selected, subject) = match address.segments() {
            [Segment::Machine(machine), subject @ ..] => (Some(machine), subject),
            subject => (None, subject),
        };
        let operator = Operator::connecting(run, document, environment, host);
        let machines = match environment {
            Some(named) => named
                .machines
                .iter()
                .filter(|machine| selected.map_or_else(|| machine.reach() != Reach::Priced, |name| machine.id.name() == name))
                .map(|machine| (machine.id.name().clone(), Some(machine)))
                .collect(),
            None => {
                let local = operator.name();
                selected.is_none_or(|name| name == &local).then_some((local, None)).into_iter().collect::<Vec<_>>()
            }
        };
        selected.filter(|_| machines.is_empty()).map_or(Ok(()), |name| Err(unavailable(address, format!("the environment holds no machine `{name}`"))))?;
        let state = match (environment, operator.state().await) {
            (None, Err(error)) => {
                tracing::warn!(error = %Report::new(error), "could not read the records of local services, so they answer without their credentials");
                Snapshot::default()
            }
            (_, state) => state?,
        };
        Ok(Self { address, subject, operator, state, machines })
    }

    async fn containers(&self) -> Result<(Vec<Container>, Vec<DeploymentError>), DeploymentError> {
        let Self { address, subject, operator, state, machines } = self;
        let document = operator.document;
        let services = match (subject, operator.environment) {
            ([Segment::App(_) | Segment::Container(_)] | [Segment::App(_), Segment::Process(_), ..], _) => Vec::new(),
            (_, Some(named)) => self.services(&placement(document, named, &state.native())?.resources.instances)?,
            (_, None) => self.services(&local_resources(document, &state.native())?.instances)?,
        };
        let connections = operator.environment.map(|named| operator.connections(named));
        let tasks = state.records.values().filter_map(|record| TaskRun::latest(record).map(|task| task.container)).collect::<BTreeSet<_>>();
        let (found, unread): (Vec<_>, Vec<_>) = stream::iter(machines)
            .map(async |(name, machine)| {
                let listing = async {
                    let docker = match connections.as_ref().zip(*machine) {
                        Some((connections, machine)) => connections.docker(machine, state).await?,
                        None => operator.docker(None, state).await?,
                    };
                    let held = docker.project_containers(&operator.project).await?;
                    Ok::<_, DeploymentError>(held.into_iter().filter_map(|held| self.found(held, name, &docker, &services, &tasks)).collect::<Vec<_>>())
                };
                listing.await.map_err(|error| error.at(Segment::Machine(name.clone())))
            })
            .buffered(operator.parallel.get())
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .partition_result();
        let found = found.into_iter().flatten().collect::<Vec<_>>();
        match found.as_slice() {
            [] => {
                DeploymentError::all(unread)?;
                Err(unavailable(address, format!("no matching deployed resource in {}", operator.project)))
            }
            [_, ..] => Ok((found, unread)),
        }
    }

    fn services<P: ServicePlacement>(&self, instances: &[Instance<P>]) -> Result<Vec<Service>, DeploymentError> {
        let Self { address, subject, operator, .. } = self;
        let describe = |instance: &Instance<P>, account| {
            let hosted = || DeploymentError::Unsupported { target: instance.name().clone(), reason: "the service runs at its provider".to_owned() };
            let engine = instance.placed.engine().ok_or_else(hosted)?;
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
                    Some(Binding::Service(binding)) => Ok(vec![describe(binding.instance, Some((binding.credential_name().to_owned(), binding.share.object().to_owned())))?]),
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

    fn found(&self, held: ContainerSummary, machine: &Name, docker: &Docker, services: &[Service], tasks: &BTreeSet<String>) -> Option<Container> {
        let (project, labels) = (&self.operator.project, held.labels.as_ref());
        let name = names(&held).next().filter(|&name| labelled(labels, Label::Name) == Some(name))?;
        let component = Component::read(labels)?;
        let own = Address::from(&component);
        let (address, service) = match &component {
            Component::Process { process, replica } => {
                let is_run = || held.id.as_ref().is_some_and(|id| tasks.contains(id));
                let is_current = replica.is_some() || name == process_name(project, process.app.name(), &process.process, None) || is_run();
                (is_current && own.segments().starts_with(self.subject)).then_some((own.segments(), None))?
            }
            Component::Service { instance, role: ServiceRole::Server } if let Some(service) = services.iter().find(|service| service.instance == *instance) => (self.subject, Some(service.clone())),
            Component::Container(_) | Component::Service { .. } | Component::Ingress | Component::Tunnel(_) => (own.segments() == self.subject).then_some((self.subject, None))?,
        };
        let address = Address::from(Segment::Machine(machine.clone())).join(address.iter().cloned());
        Some(Container { address, docker: docker.clone(), id: held.id?, is_running: held.state == Some(ContainerSummaryStateEnum::RUNNING), service })
    }
}

// --- [CONNECTION]

#[derive(Clone)]
struct Service {
    instance: Name,
    engine: ServiceEngine,
    account: Option<(String, String)>,
}

impl Service {
    fn client(&self, record: &Record) -> Result<(Vec<String>, Option<Vec<String>>), DeploymentError> {
        let Self { instance, engine, account } = self;
        let login = |bootstrap| {
            let stored = record.stored(instance)?;
            match account {
                Some((logical, _)) => stored.login(logical),
                None => stored.administrator(bootstrap),
            }
            .map_err(DeploymentError::from)
        };
        let (command, variable, password) = match engine {
            ServiceEngine::Postgres => {
                let (user, password) = login(ADMINISTRATOR)?;
                let database = account.as_ref().map_or(ADMINISTRATOR, |(_, database)| database.as_str());
                let (command, (variable, secret)) = Connection { port: PORT, user, password, database, .. }.psql("").map_err(|source| DeploymentError::Reported(source.to_string()))?;
                (command, variable, secret)
            }
            ServiceEngine::Valkey | ServiceEngine::Redis => {
                let (user, password) = login(zirbana_valkey::ADMINISTRATOR)?;
                let command = vec![format!("{engine}-cli"), "--user".to_owned(), user.to_owned()];
                (command, zirbana_valkey::container::Engine::PASSWORD_VARIABLE, password)
            }
            ServiceEngine::Seaweedfs | ServiceEngine::Rustfs | ServiceEngine::Traefik | ServiceEngine::Zitadel | ServiceEngine::Cloudflared => return Ok((vec!["sh".to_owned()], None)),
        };
        Ok((command, Some(vec![format!("{variable}={}", password.expose_secret())])))
    }
}

enum Destination {
    Machine(zirbana_ssh::Client),
    Container { docker: Box<Docker>, id: String, execution: Box<ExecConfig> },
}

impl Destination {
    async fn attach(self, run: &Run, command: &[OsString], console: Console<impl AsyncRead, impl AsyncWrite + Unpin, impl AsyncWrite + Unpin>) -> Result<ExitStatus, DeploymentError> {
        match self {
            Self::Machine(connection) => {
                let terminal = std::env::var("TERM").unwrap_or_else(|_| "dumb".to_owned());
                run.bounded(async || Ok(connection.attach((!command.is_empty()).then_some(command), console, &terminal).await?)).await
            }
            Self::Container { docker, id, execution } => {
                let ended = run.bounded(async || Ok::<_, DeploymentError>(docker.interact(const { &NAMESPACE }, &id, *execution, console).await?)).await;
                tokio::select! {
                    () = docker.finished() => (),
                    () = run.signalled() => (),
                }
                ended
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn unavailable(address: &Address, reason: impl Into<String>) -> DeploymentError { DeploymentError::Destination { name: address.to_string(), reason: reason.into() } }

impl Connect {
    async fn destination(&self, run: &Run, document: &Document, host: &Host) -> Result<Destination, DeploymentError> {
        run.bounded(async || {
            let lookup = Lookup::open(run, &self.name, document, &self.environment, host).await?;
            match (lookup.subject, lookup.operator.environment, lookup.machines.as_slice()) {
                ([], Some(named), [(_, Some(machine))]) => Ok(Destination::Machine(lookup.operator.connections(named).client(machine, &lookup.state).await?)),
                ([], ..) => Err(unavailable(&self.name, "it is this computer, where a shell is open already")),
                _ => self.execution(&lookup, lookup.containers().await?),
            }
        })
        .await
    }

    fn execution(&self, lookup: &Lookup<'_>, (found, unread): (Vec<Container>, Vec<DeploymentError>)) -> Result<Destination, DeploymentError> {
        let chosen = found.into_iter().filter(|container| container.is_running).exactly_one().inspect(|_| {
            unread.iter().for_each(|error| tracing::warn!(error = %Report::new(error), "could not look for other matches"));
        });
        let Container { docker, id, service, .. } = chosen.map_err(|others| {
            let addresses = others.map(|container| container.address).sorted();
            match addresses.len() {
                0 => DeploymentError::all(unread).err().unwrap_or_else(|| unavailable(&self.name, "none of its containers runs. `logs` reads what they printed")),
                _ => unavailable(&self.name, format!("choose one of {}", addresses.format(", "))),
            }
        })?;
        let (command, env) = match (self.command.as_slice(), service) {
            ([], Some(service)) => service.client(&lookup.state.services)?,
            ([], None) => (vec!["sh".to_owned()], None),
            (words, _) => {
                let words = words.iter().map(|word| word.to_str().map(str::to_owned).ok_or_else(|| unavailable(&self.name, "Docker commands require UTF-8 arguments")));
                (words.collect::<Result<_, _>>()?, None)
            }
        };
        Ok(Destination::Container { docker: Box::new(docker), id, execution: Box::new(ExecConfig { cmd: Some(command), env, ..ExecConfig::default() }) })
    }
}

#[async_trait(?Send)]
impl Command for Connect {
    async fn execute(self, lifetime: &Run, host: &Host, streams: Option<Streams<'_>>) -> Result<Result<ExitStatus, Cancel>, DeploymentError> {
        defined_in(lifetime, host, self.environment.name(), async |run, definition| {
            let destination = self.destination(run, definition.document(), host).await?;
            let _terminal = run.foreground();
            let ended = match streams {
                None => destination.attach(&run.unlimited(), &self.command, Console::stdio()?).await,
                Some(Streams { stdout, stderr }) => destination.attach(run, &self.command, Console::new(self.stdin.as_deref().unwrap_or_default().as_bytes(), stdout, stderr, None)).await,
            };
            DeploymentError::interrupted(ended)
        })
        .await
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use command::Program;
