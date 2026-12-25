use core::num::NonZero;
use std::error::Report;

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
use zirbana::reference::{Address, Kind, ProcessReference, Segment};
use zirbana::resource::Request;
use zirbana_docker::{Docker, Label, Project};
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::services::{Instance, ServicePlacement, Share};
use zirbana_terminal::TerminalError;
use zirbana_terminal::console::{Console, OutputStreams};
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
use crate::{Cancel, DeploymentError};

// --- [MODULES] -------------------------------------------------------------------------

mod command;
mod terminal;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Display)]
#[display("{}:{machine}/{address}", Kind::Machine)]
struct Container {
    machine: Name,
    address: Address,
    docker: Docker,
    id: String,
}

struct Service {
    instance: Name,
    engine: ServiceEngine,
    account: Option<(String, String)>,
}

impl Service {
    fn client(&self, record: &Record) -> Result<ExecConfig, DeploymentError> {
        let Self { instance, engine, account } = self;
        let native = format!("{engine}-cli");
        let (command, variable) = match (engine, account) {
            (ServiceEngine::Postgres, None) => (vec!["psql", "-X", "-U", "postgres", "-d", "postgres"], None),
            (ServiceEngine::Postgres, Some((user, database))) => (vec!["psql", "-X", "--host=127.0.0.1", "-U", user, "-d", database], Some("PGPASSWORD")),
            (ServiceEngine::Valkey | ServiceEngine::Redis, None) => (vec![native.as_str()], None),
            (ServiceEngine::Valkey | ServiceEngine::Redis, Some((user, _))) => (vec![native.as_str(), "--user", user], Some(zirbana_valkey::container::Engine::PASSWORD_VARIABLE)),
            (ServiceEngine::Seaweedfs | ServiceEngine::Rustfs | ServiceEngine::Traefik | ServiceEngine::Zitadel | ServiceEngine::Cloudflared, _) => (vec!["sh"], None),
        };
        let password = |(name, (user, _)): (&str, &(String, String))| {
            let password = record.stored(instance)?.credential(user, Generated::Password)?;
            Ok::<_, DeploymentError>(vec![format!("{name}={}", password.expose_secret())])
        };
        let env = variable.zip(account.as_ref()).map(password).transpose()?;
        Ok(ExecConfig { cmd: Some(command.into_iter().map(str::to_owned).collect()), env, ..ExecConfig::default() })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn containers(
    run: &Run,
    address: &Address,
    document: &Document,
    target: &Target,
    host: &Host,
    with_stopped: bool,
) -> Result<(NEVec<Container>, Result<ExecConfig, DeploymentError>), DeploymentError> {
    let (selected, subject) = match address.segments() {
        [Segment::Machine(_)] => return Err(unavailable(address, "choose a workload on the machine")),
        [Segment::Machine(machine), subject @ ..] => (Some(machine), subject),
        subject => (None, subject),
    };
    let named = target.environment(document)?;
    let operator = Operator::open(run, document, named, host, Scope::Access).await?;
    let machines = named.map_or_else(|| vec![(operator.name(), None)], |named| named.machines.iter().map(|machine| (machine.id.name().clone(), Some(machine))).collect());
    let machines = machines.into_iter().filter(|(name, _)| selected.is_none_or(|selected| selected == name)).collect::<Vec<_>>();
    selected.filter(|_| machines.is_empty()).map_or(Ok(()), |name| Err(unknown(address, name)))?;
    let (state, connections) = (operator.known_state().await?, named.map(|named| operator.connections(named)));
    let service = match (subject, named) {
        ([Segment::App(_) | Segment::Container(_)] | [Segment::App(_), Segment::Process(_), ..], _) => None,
        (_, Some(named)) => service(address, subject, document, &placement(document, named, &state.native())?.resources.instances)?,
        (_, None) => service(address, subject, document, &local_resources(document, &state.native())?.instances)?,
    };
    let wanted = service.as_ref().map_or_else(|| subject.to_vec(), |service| vec![Segment::Container(service.instance.clone())]);
    let task = state.records.iter().find(|(held, _)| held.segments() == subject).and_then(|(_, record)| Attempt::latest(record)?.container);
    let project = &operator.project;
    let listed = stream::iter(machines).map(async |(name, machine)| {
        let matching = async {
            let docker = match connections.as_ref().zip(machine) {
                Some((connections, machine)) => connections.docker(machine, &state).await?,
                None => operator.docker(None, &state).await?,
            };
            let held = docker.project_containers(project).await?.into_iter();
            let current = held.filter(|held| project.runs_currently(held) && (with_stopped || held.state == Some(ContainerSummaryStateEnum::RUNNING)));
            let located = current.filter_map(|held| Some((located(project, &held, task.as_deref())?, held.id?))).filter(|(found, _)| found.segments().starts_with(&wanted));
            Ok::<_, DeploymentError>(located.map(|(address, id)| Container { machine: name.clone(), address, docker: docker.clone(), id }).collect::<Vec<_>>())
        };
        matching.await.map_err(|error| (name, error))
    });
    let (found, unread): (Vec<_>, Vec<_>) = listed.buffered(run.parallel.get()).collect::<Vec<_>>().await.into_iter().partition_result();
    match NEVec::try_from_vec(found.into_iter().flatten().collect()) {
        Some(containers) => {
            unread.into_iter().for_each(|(machine, error)| {
                tracing::warn!(%machine, error = %Report::new(error), "could not inspect the requested resource on this machine");
            });
            let shell = || Ok(ExecConfig { cmd: Some(vec!["sh".to_owned()]), ..ExecConfig::default() });
            Ok((containers, service.map_or_else(shell, |service| service.client(&state.services))))
        }
        None => DeploymentError::each(Segment::Machine, unread).and_then(|()| Err(unavailable(address, format!("no matching deployed resource in {project}")))),
    }
}

fn service<P: ServicePlacement>(address: &Address, subject: &[Segment], document: &Document, instances: &[Instance<P>]) -> Result<Option<Service>, DeploymentError> {
    let account = |user: &str, share: &Share| Some((user.to_owned(), share.object().to_owned()));
    let found = match subject {
        [Segment::App(app), resource] => {
            let absent = || unavailable(address, "the app declares no resource of this kind with this key");
            let app = document.apps.iter().find(|declared| declared.id.name() == app).ok_or_else(absent)?;
            let named = |key: &Key, request: &Request| request.address(&app.id, key).kind() == Kind::from(resource) && resource.name().is_some_and(|name| name.to_string() == key.as_ref());
            let (key, _) = app.resources.iter().find(|(key, request)| named(key, request)).ok_or_else(absent)?;
            let Some(Binding::Service(bound)) = Bindings::new(instances).get(app, key)? else { return Err(absent()) };
            Some((bound.instance, account(bound.credential_name(), bound.share)))
        }
        [Segment::Instance(_)] => instances.iter().find(|instance| instance.address().segments() == subject).map(|instance| (instance, None)),
        _ => instances.iter().find_map(|instance| {
            let share = instance.shares.iter().find(|share| share.owner.segments() == subject)?;
            Some((instance, account(&share.native_name, share)))
        }),
    };
    let described = found.map(|(instance, account)| {
        let hosted = || DeploymentError::Unsupported { target: instance.name().clone(), reason: "the service runs at its provider".to_owned() };
        Ok(Service { instance: instance.name().clone(), engine: instance.placed.engine().ok_or_else(hosted)?, account })
    });
    described.transpose()
}

fn located(project: &Project, held: &ContainerSummary, task: Option<&str>) -> Option<Address> {
    let labels = held.labels.as_ref();
    let stored = labelled(labels, Label::Name)?;
    let Some(label) = labelled(labels, WorkloadLabel::Application) else { return stored.parse().ok() };
    let process = ProcessReference::from_hostname(label).ok()?;
    let address = Address::from(&process);
    match stored.strip_prefix(&process_name(project, process.app.name(), &process.process, None))?.strip_prefix('.') {
        Some(replica) if task != held.id.as_deref() => Some(address.child(Segment::Replica(replica.parse().ok()?))),
        _ => Some(address),
    }
}

impl Connect {
    async fn open<Stdin: AsyncRead, Stdout: AsyncWrite + Unpin, Stderr: AsyncWrite + Unpin>(
        &self,
        (run, lifetime): (&Run, &Run),
        document: &Document,
        host: &Host,
        console: impl FnOnce() -> Result<Console<Stdin, Stdout, Stderr>, TerminalError>,
    ) -> Result<ExitStatus, DeploymentError> {
        let Self { name, environment, command, .. } = self;
        match name.segments() {
            [Segment::Machine(machine)] => {
                let opened = run.bounded(async || {
                    let named = environment.environment(document)?;
                    let declared = named.and_then(|named| Some((named, named.machines.iter().find(|declared| declared.id.name() == machine)?)));
                    let (named, declared) = declared.ok_or_else(|| unknown(name, machine))?;
                    let operator = Operator::open(run, document, Some(named), host, Scope::Access).await?;
                    operator.connections(named).client(declared, &operator.state().await?).await
                });
                let client = opened.await?;
                let terminal = std::env::var("TERM").unwrap_or_else(|_| "dumb".to_owned());
                lifetime.bounded(async || Ok(client.attach((!command.is_empty()).then_some(command.as_slice()), console()?, &terminal).await?)).await
            }
            _ => {
                let (found, client) = run.bounded(async || containers(run, name, document, environment, host, false).await).await?;
                let choose = |choices: ExactlyOneError<_>| unavailable(name, format!("choose one of {}", choices.map(|choice: Container| choice.to_string()).sorted().format(", ")));
                let Container { docker, id, .. } = found.into_iter().exactly_one().map_err(choose)?;
                let execution = match command.as_slice() {
                    [] => client?,
                    words => {
                        let words = words.iter().map(|word| word.to_str().map(str::to_owned).ok_or_else(|| unavailable(name, "Docker commands require UTF-8 arguments")));
                        ExecConfig { cmd: Some(words.collect::<Result<_, _>>()?), ..ExecConfig::default() }
                    }
                };
                lifetime.bounded(async || terminal::attached(&docker, &id, execution, console()?).await).await
            }
        }
    }
}

#[async_trait(?Send)]
impl Command for Connect {
    const NAME: &'static str = "connect";
    const ABOUT: &'static str = "Open a machine shell, a service client, or a command inside a deployed container";

    async fn attach(self, lifetime: &Run, host: &Host) -> Result<ExitStatus, DeploymentError> {
        defined(lifetime, host, async |run, definition| self.open((run, lifetime), definition.document(), host, Console::stdio).await).await
    }

    async fn capture(self, lifetime: &Run, host: &Host, Streams { stdout, stderr }: Streams<'_>) -> Result<Output<Cancel>, DeploymentError> {
        let input = self.stdin.as_deref().unwrap_or_default().as_bytes();
        let console = || Ok(Console::new(input, stdout, stderr, None));
        match defined(lifetime, host, async |run, definition| self.open((run, run), definition.document(), host, console).await).await {
            Ok(status) => Ok(Output::new(Some(status), None)),
            Err(DeploymentError::Ended { cancel, .. }) => Ok(Output::new(None, Some(cancel))),
            Err(error) => Err(error),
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
    async fn read(&self, lifetime: &Run, host: &Host, Streams { stdout, stderr }: Streams<'_>) -> Result<(), DeploymentError> {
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
            let (found, _) = run.bounded(async || containers(run, name, definition.document(), environment, host, true).await).await?;
            let several = found.len() > NonZero::<usize>::MIN;
            let messages = found.iter().map(|container| {
                let source = several.then(|| container.to_string());
                container.docker.api().logs(&container.id, Some(options.clone())).map_ok(move |line| terminal::attributed(source.as_deref(), line)).boxed_local()
            });
            let print = async || terminal::relay(stream::select_all(messages), &mut OutputStreams::new(stdout, stderr), OutputStreams::any_closed).await;
            if *follow { run.held(print).await } else { run.bounded(print).await }
        })
        .await
    }
}

fn unknown(address: &Address, machine: &Name) -> DeploymentError { unavailable(address, format!("the environment holds no machine `{machine}`")) }

fn unavailable(address: &Address, reason: impl Into<String>) -> DeploymentError { DeploymentError::Destination { name: address.to_string(), reason: reason.into() } }
