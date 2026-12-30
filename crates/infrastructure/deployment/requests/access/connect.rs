use core::cmp::Reverse;
use std::error::Report;
use std::ffi::OsString;

use bollard::models::ExecConfig;
use itertools::Itertools;
use secrecy::ExposeSecret;
use tokio::io::{AsyncRead, AsyncWrite};
use zirbana::project::Document;
use zirbana::reference::Segment;
use zirbana_docker::Docker;
use zirbana_kubernetes::Namespace;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::Connection;
use zirbana_postgres::installation::{ADMINISTRATOR, PORT};
use zirbana_terminal::console::Console;
use zirbana_terminal::process::ExitStatus;

use super::Connect;
use super::containers::{Container, Lookup, Runtime, Service, unavailable};
use crate::host::ownership::NAMESPACE;
use crate::host::{Host, Run};
use crate::requests::{Answered, Operation, Process, Reply, Streams, defined};
use crate::state::record::Record;
use crate::{DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

enum Destination {
    Machine(zirbana_ssh::Client),
    Container { docker: Box<Docker>, id: String, execution: Box<ExecConfig> },
    Pod { namespace: Box<Namespace>, name: String, command: Vec<String> },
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
            Self::Pod { namespace, name, command } => run.bounded(async || Ok(namespace.interact(&name, None, &command, console).await?.unwrap_or(ExitStatus::Exited(0)))).await,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CLIENTS]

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
                let (command, (variable, secret)) = Connection { port: PORT, user, password, database, .. }.psql("").map_err(|source| DeploymentError::foreign(FailureClass::Defect, source))?;
                (command, variable, secret)
            }
            ServiceEngine::Valkey | ServiceEngine::Redis => {
                let (user, password) = login(zirbana_valkey::ADMINISTRATOR)?;
                let command = vec![format!("{engine}-cli"), "--user".to_owned(), user.to_owned()];
                (command, zirbana_valkey::Engine::PASSWORD_VARIABLE, password)
            }
            ServiceEngine::Seaweedfs | ServiceEngine::Rustfs | ServiceEngine::Traefik | ServiceEngine::Zitadel | ServiceEngine::Cloudflared => return Ok((vec!["sh".to_owned()], None)),
        };
        Ok((command, Some(vec![format!("{variable}={}", password.expose_secret())])))
    }
}

// --- [CONNECTIONS]

impl Connect {
    async fn destination(&self, run: &Run, document: &Document, host: &Host) -> Result<Destination, DeploymentError> {
        run.bounded(async || {
            let lookup = Lookup::open(run, &self.name, document, &self.environment, host).await?;
            match (lookup.subject, lookup.operator.environment, lookup.machines.as_slice()) {
                ([], ..) if matches!(self.name.segments(), [Segment::Cluster(_)]) => Err(unavailable(&self.name, "choose a process in the cluster")),
                ([], Some(named), [(_, Some(machine))]) => Ok(Destination::Machine(lookup.operator.connections(named).client(machine, &lookup.state).await?)),
                ([], ..) => Err(unavailable(&self.name, "it is this computer, where a shell is open already")),
                _ => self.execution(&lookup, lookup.containers().await?),
            }
        })
        .await
    }

    fn execution(&self, lookup: &Lookup<'_>, (found, unread): (Vec<Container>, Vec<DeploymentError>)) -> Result<Destination, DeploymentError> {
        let writes = |container: &Container| match (&container.service, container.address.on_machine().0) {
            (Some(service), Some(on)) if lookup.address.on_machine().0.is_none() => lookup.state.replication(&service.instance).is_none_or(|held| held.writer.name() == on),
            _ => true,
        };
        let running = found.into_iter().filter(|container| container.is_running && writes(container)).sorted_by_key(|container| Reverse(container.created));
        let chosen = running.unique_by(|container| container.address.clone()).exactly_one().inspect(|_| {
            unread.iter().for_each(|error| tracing::warn!(error = %Report::new(error), "could not look for other matches"));
        });
        let Container { runtime, service, .. } = chosen.map_err(|others| {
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
                let words = words.iter().map(|word| word.to_str().map(str::to_owned).ok_or_else(|| unavailable(&self.name, "a command in a container takes UTF-8 arguments alone")));
                (words.collect::<Result<_, _>>()?, None)
            }
        };
        Ok(match runtime {
            Runtime::Docker { docker, id } => Destination::Container { docker: Box::new(docker), id, execution: Box::new(ExecConfig { cmd: Some(command), env, ..ExecConfig::default() }) },
            Runtime::Pod { namespace, name, .. } => Destination::Pod { namespace: Box::new(namespace), name, command },
        })
    }
}

impl Operation for Connect {
    type Answer<'answer> = Process;

    async fn answer(self, lifetime: &Run, host: &Host, mut reply: Reply<'_, Self>) -> Result<Answered, DeploymentError> {
        let streams = reply.streams();
        let ended = defined(lifetime, host, self.environment.name(), async |run, definition| {
            let destination = self.destination(run, definition.document(), host).await?;
            let _terminal = run.foreground();
            let ended = match streams {
                None => destination.attach(&run.unlimited(), &self.command, Console::stdio()?).await,
                Some(Streams { stdout, stderr }) => destination.attach(run, &self.command, Console::new(self.stdin.as_deref().unwrap_or_default().as_bytes(), stdout, stderr, None)).await,
            };
            DeploymentError::interrupted(ended)
        });
        reply.send(&ended.await?)
    }
}
