use core::num::NonZero;
use std::collections::BTreeMap;
use std::error::Report;
use std::ffi::OsString;

use async_trait::async_trait;
use bollard::models::{ContainerSummary, ContainerSummaryStateEnum, ExecConfig};
use futures::{StreamExt, stream};
use itertools::{ExactlyOneError, Itertools};
use secrecy::ExposeSecret;
use tokio::io::{AsyncRead, AsyncWrite};
use zirbana::machine::Machine;
use zirbana::names::{Key, Name};
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, ProcessReference, Segment};
use zirbana::resource::Request;
use zirbana_docker::containers::names;
use zirbana_docker::{Docker, Label};
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::services::{Instance, ServicePlacement};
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
use crate::requests::access::Connect;
use crate::requests::{Command, Streams, defined};
use crate::state::Snapshot;
use crate::{Cancel, DeploymentError};

// --- [MODULES] -------------------------------------------------------------------------

mod command;
mod logs;
mod terminal;

// --- [TYPES] ---------------------------------------------------------------------------

struct Lookup<'run> {
    address: &'run Address,
    subject: &'run [Segment],
    document: &'run Document,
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

#[derive(Clone)]
struct Service {
    instance: Name,
    engine: ServiceEngine,
    account: Option<(String, String)>,
}

enum Destination {
    Machine(zirbana_ssh::Client),
    Container { docker: Docker, id: String, execution: Box<ExecConfig> },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LOOKUP]

impl<'run> Lookup<'run> {
    async fn open(run: &Run, address: &'run Address, document: &'run Document, target: &Target, host: &'run Host) -> Result<Self, DeploymentError> {
        let environment = target.environment(document)?;
        let (selected, subject) = match address.segments() {
            [Segment::Machine(machine), subject @ ..] => (Some(machine), subject),
            subject => (None, subject),
        };
        let operator = Operator::open(run, document, environment, host, Scope::Access).await?;
        let declared = environment.map_or_else(|| vec![(operator.name(), None)], |named| named.machines.iter().map(|machine| (machine.id.name().clone(), Some(machine))).collect());
        let machines = declared.into_iter().filter(|(name, _)| selected.is_none_or(|stated| stated == name)).collect::<Vec<_>>();
        selected.filter(|_| machines.is_empty()).map_or(Ok(()), |name| Err(unavailable(address, format!("the environment holds no machine `{name}`"))))?;
        let state = match (environment, operator.state().await) {
            (None, Err(error)) => {
                tracing::warn!(error = %Report::new(error), "could not read the records of local services, so clients open without their credentials");
                Snapshot::default()
            }
            (_, state) => state?,
        };
        Ok(Self { address, subject, document, operator, state, machines })
    }

    async fn containers(&self, run: &Run) -> Result<(Vec<Container>, Vec<DeploymentError>), DeploymentError> {
        let Self { address, subject, document, operator, state, machines } = self;
        let services = match (subject, operator.environment) {
            ([Segment::App(_) | Segment::Container(_)] | [Segment::App(_), Segment::Process(_), ..], _) => BTreeMap::new(),
            (_, Some(named)) => self.services(&placement(document, named, &state.native())?.resources.instances)?,
            (_, None) => self.services(&local_resources(document, &state.native())?.instances)?,
        };
        let connections = operator.environment.map(|named| operator.connections(named));
        let listed = stream::iter(machines)
            .map(async |(name, machine)| {
                let listing = async {
                    let docker = match connections.as_ref().zip(*machine) {
                        Some((connections, machine)) => connections.docker(machine, state).await?,
                        None => operator.docker(None, state).await?,
                    };
                    let task = self.task(name);
                    let held = docker.project_containers(&operator.project).await?;
                    Ok::<_, DeploymentError>(held.into_iter().filter_map(|held| self.found(held, name, &docker, &services, task.as_deref())).collect::<Vec<_>>())
                };
                listing.await.map_err(|error| error.at(Segment::Machine(name.clone())))
            })
            .buffered(run.parallel.get())
            .collect::<Vec<_>>()
            .await;
        let (found, unread): (Vec<_>, Vec<_>) = listed.into_iter().partition_result();
        match found.into_iter().flatten().collect::<Vec<_>>() {
            none if none.is_empty() => DeploymentError::all(unread).and_then(|()| Err(unavailable(address, format!("no matching deployed resource in {}", operator.project)))),
            found => Ok((found, unread)),
        }
    }

    fn services<P: ServicePlacement>(&self, instances: &[Instance<P>]) -> Result<BTreeMap<Name, Service>, DeploymentError> {
        let Self { address, subject, document, .. } = self;
        let matches = match subject {
            [Segment::App(app), resource] => {
                let absent = || unavailable(address, "the app declares no resource of this kind with this key");
                let app = document.app(app).ok_or_else(absent)?;
                let named = |key: &Key, request: &Request| request.address(&app.id, key).kind() == Kind::from(resource) && resource.name().is_some_and(|name| name.to_string() == key.as_ref());
                let (key, _) = app.resources.iter().find(|(key, request)| named(key, request)).ok_or_else(absent)?;
                match Bindings::new(instances).get(app, key)? {
                    Some(Binding::Service(binding)) => vec![(binding.instance, Some((binding.credential_name().to_owned(), binding.share.object().to_owned())))],
                    Some(Binding::Process(_)) | None => Vec::new(),
                }
            }
            [Segment::Instance(_)] => instances.iter().filter(|instance| instance.address().segments() == *subject).map(|instance| (instance, None)).collect(),
            _ => {
                let shared = |instance: &Instance<P>| instance.shares.iter().find(|share| share.owner.segments() == *subject).map(|share| (share.native_name.clone(), share.object().to_owned()));
                instances.iter().filter_map(|instance| Some((instance, Some(shared(instance)?)))).collect()
            }
        };
        let described = matches.into_iter().map(|(instance, account)| {
            let hosted = || DeploymentError::Unsupported { target: instance.name().clone(), reason: "the service runs at its provider".to_owned() };
            Ok((instance.name().clone(), Service { instance: instance.name().clone(), engine: instance.placed.engine().ok_or_else(hosted)?, account }))
        });
        described.collect()
    }

    fn task(&self, machine: &Name) -> Option<String> {
        let [Segment::App(_), Segment::Process(_), ..] = self.subject else { return None };
        let attempts = self.state.records.iter().filter(|(address, _)| address.segments().starts_with(self.subject)).filter_map(|(_, record)| {
            let at = record.latest.as_ref().or(record.standing.as_ref())?.at;
            let attempt = Attempt::latest(record).filter(|attempt| attempt.machine.as_ref().is_some_and(|owner| owner.name() == machine))?;
            Some((at, attempt.container?))
        });
        attempts.max().map(|(_, container)| container)
    }

    fn found(&self, held: ContainerSummary, machine: &Name, docker: &Docker, services: &BTreeMap<Name, Service>, task: Option<&str>) -> Option<Container> {
        let (project, labels, id) = (&self.operator.project, held.labels.as_ref(), held.id.clone()?);
        let (actual, stored) = (names(&held).next()?, labelled(labels, Label::Name)?);
        let (address, service) = match labelled(labels, WorkloadLabel::Application) {
            Some(label) => {
                let process = ProcessReference::from_hostname(label).ok()?;
                let replica = match actual.strip_prefix(&process_name(project, process.app.name(), &process.process, None))? {
                    "" => None,
                    _ if stored == actual && task == Some(id.as_str()) => None,
                    suffix => Some(suffix.strip_prefix('.').and_then(|text| text.parse::<NonZero<u32>>().ok().filter(|index| index.to_string() == text))?),
                };
                let is_session = labelled(labels, Label::Session).is_some() && stored.parse::<Id<{ Kind::Container }>>().is_ok_and(|identity| *identity.name() == process.process);
                let address = replica.map(Segment::Replica).into_iter().fold(Address::from(&process), |address, segment| address.child(segment));
                (address.segments().starts_with(self.subject) && (stored == actual || is_session)).then_some((address.segments().to_vec(), None))?
            }
            None => {
                let identity = stored.parse::<Id<{ Kind::Container }>>().ok().filter(|identity| actual == project.container_name(identity.name()))?;
                let service = services.get(identity.name()).cloned();
                (service.is_some() || Address::from(&identity).segments() == self.subject).then_some((self.subject.to_vec(), service))?
            }
        };
        let address = address.into_iter().fold(Address::from(Segment::Machine(machine.clone())), |address, segment| address.child(segment));
        Some(Container { address, docker: docker.clone(), id, is_running: held.state == Some(ContainerSummaryStateEnum::RUNNING), service })
    }
}

fn unavailable(address: &Address, reason: impl Into<String>) -> DeploymentError { DeploymentError::Destination { name: address.to_string(), reason: reason.into() } }

// --- [CONNECTION]

impl Service {
    fn client(&self, record: &Record) -> Result<ExecConfig, DeploymentError> {
        let Self { instance, engine, account } = self;
        let (command, variable) = match (engine, account) {
            (ServiceEngine::Postgres, None) => (["psql", "-X", "-U", "postgres", "-d", "postgres"].map(str::to_owned).into(), None),
            (ServiceEngine::Postgres, Some((user, database))) => (["psql", "-X", "--host=127.0.0.1", "-U", user, "-d", database].map(str::to_owned).into(), Some("PGPASSWORD")),
            (ServiceEngine::Valkey | ServiceEngine::Redis, None) => (vec![format!("{engine}-cli")], None),
            (ServiceEngine::Valkey | ServiceEngine::Redis, Some((user, _))) =>
                (vec![format!("{engine}-cli"), "--user".to_owned(), user.clone()], Some(zirbana_valkey::container::Engine::PASSWORD_VARIABLE)),
            (ServiceEngine::Seaweedfs | ServiceEngine::Rustfs | ServiceEngine::Traefik | ServiceEngine::Zitadel | ServiceEngine::Cloudflared, _) => (vec!["sh".to_owned()], None),
        };
        let password = |(name, (user, _)): (&str, &(String, String))| {
            let password = record.stored(instance)?.credential(user, Generated::Password)?;
            Ok::<_, DeploymentError>(vec![format!("{name}={}", password.expose_secret())])
        };
        Ok(ExecConfig { cmd: Some(command), env: variable.zip(account.as_ref()).map(password).transpose()?, ..ExecConfig::default() })
    }
}

impl Connect {
    async fn destination(&self, run: &Run, document: &Document, host: &Host) -> Result<Destination, DeploymentError> {
        run.bounded(async || {
            let lookup = Lookup::open(run, &self.name, document, &self.environment, host).await?;
            match (lookup.subject, lookup.operator.environment, lookup.machines.as_slice()) {
                ([], Some(named), [(_, Some(machine))]) => Ok(Destination::Machine(lookup.operator.connections(named).client(machine, &lookup.state).await?)),
                ([], ..) => Err(unavailable(&self.name, "it is this computer, where a shell is open already")),
                _ => self.execution(&lookup, lookup.containers(run).await?),
            }
        })
        .await
    }

    fn execution(&self, lookup: &Lookup<'_>, (found, unread): (Vec<Container>, Vec<DeploymentError>)) -> Result<Destination, DeploymentError> {
        let chosen = found.into_iter().filter(|container| container.is_running).exactly_one().inspect(|_| {
            unread.iter().for_each(|error| tracing::warn!(error = %Report::new(error), "could not look for other matches"));
        });
        let Container { docker, id, service, .. } = chosen.map_err(|others: ExactlyOneError<_>| match others.map(|container: Container| container.address.to_string()).sorted().join(", ") {
            none if none.is_empty() => DeploymentError::all(unread).err().unwrap_or_else(|| unavailable(&self.name, "none of its containers runs. `logs` reads what they printed")),
            several => unavailable(&self.name, format!("choose one of {several}")),
        })?;
        let execution = match (self.command.as_slice(), service) {
            ([], Some(service)) => service.client(&lookup.state.services)?,
            ([], None) => ExecConfig { cmd: Some(vec!["sh".to_owned()]), ..ExecConfig::default() },
            (words, _) => {
                let words = words.iter().map(|word| word.to_str().map(str::to_owned).ok_or_else(|| unavailable(&self.name, "Docker commands require UTF-8 arguments")));
                ExecConfig { cmd: Some(words.collect::<Result<_, _>>()?), ..ExecConfig::default() }
            }
        };
        Ok(Destination::Container { docker, id, execution: Box::new(execution) })
    }
}

impl Destination {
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

#[async_trait(?Send)]
impl Command for Connect {
    async fn attach(self, lifetime: &Run, host: &Host) -> Result<ExitStatus, DeploymentError> {
        defined(lifetime, host, async |run, definition| {
            let destination = self.destination(run, definition.document(), host).await?;
            lifetime.unlimited().bounded(async || destination.attach(&self.command, Console::stdio()?).await).await
        })
        .await
    }

    async fn capture(self, lifetime: &Run, host: &Host, Streams { stdout, stderr }: Streams<'_>) -> Result<Output<Cancel>, DeploymentError> {
        defined(lifetime, host, async |run, definition| {
            let destination = self.destination(run, definition.document(), host).await?;
            let console = Console::new(self.stdin.as_deref().unwrap_or_default().as_bytes(), stdout, stderr, None);
            match run.bounded(async || destination.attach(&self.command, console).await).await {
                Err(DeploymentError::Ended { cancel, .. }) => Ok(Output::new(None, Some(cancel))),
                ended => Ok(Output::new(Some(ended?), None)),
            }
        })
        .await
    }
}
