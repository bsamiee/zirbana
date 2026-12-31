use core::cmp::Reverse;
use std::error::Report;
use std::ffi::OsString;

use bollard::models::ExecConfig;
use itertools::Itertools;
use secrecy::ExposeSecret;
use zirbana::machine::Machine;
use zirbana::reference::{Address, Segment};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::Connection;
use zirbana_postgres::installation::{ADMINISTRATOR, PORT};
use zirbana_terminal::console::Console;
use zirbana_terminal::process::ExitStatus;

use super::{Container, Lookup, Runtime, Service, unavailable};
use crate::host::Run;
use crate::operator::Context;
use crate::state::record::Record;
use crate::{Cancel, DeploymentError, FailureClass};

// --- [TYPES] ---------------------------------------------------------------------------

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
                    let execution = ExecConfig { cmd: Some(command), env, ..ExecConfig::default() };
                    let ended = run.bounded(async || Ok::<_, DeploymentError>(docker.interact(&id, execution, console).await?)).await;
                    tokio::select! {
                        () = docker.finished() => (),
                        () = run.signalled() => (),
                    }
                    ended
                }
                Runtime::Pod { namespace, name, .. } => run.bounded(async || Ok(namespace.interact(&name, None, &command, console).await?.unwrap_or(ExitStatus::Exited(0)))).await,
            },
        }
    }
}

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

impl Lookup<'_> {
    async fn destination(&self, command: &[OsString]) -> Result<Destination, DeploymentError> {
        let Self { context, address, host, subject, state, machines, .. } = self;
        match (subject, context.to_operator(), machines.as_slice()) {
            ([], ..) if matches!(host, Some(Segment::Cluster(_))) => return Err(unavailable(address, "choose a process in the cluster")),
            ([], Some(operator), [machine]) => return Ok(Destination::Machine(operator.client(operator.require::<Machine>(machine)?, state).await?)),
            ([], ..) => return Err(unavailable(address, "it is this computer, where a shell is open already")),
            _ => (),
        }
        let (found, unread) = self.containers().await?;
        let writes = |container: &Container| match (&container.service, container.address.on_machine().0) {
            (Some(service), Some(on)) if host.is_none() => state.replication(&service.instance).is_none_or(|replication| replication.writer.name() == on),
            _ => true,
        };
        let running = found.into_iter().filter(|container| container.is_running && writes(container)).sorted_by_key(|container| Reverse(container.created));
        let chosen = running.unique_by(|container| container.address.clone()).exactly_one();
        let Container { runtime, service, .. } = match chosen {
            Ok(container) => container,
            Err(others) => {
                let addresses = others.map(|container| container.address).sorted().collect::<Vec<_>>();
                return Err(match addresses.as_slice() {
                    [] => DeploymentError::all(unread).err().unwrap_or_else(|| unavailable(address, "none of its containers runs. `logs` reads what they printed")),
                    several => unavailable(address, format!("choose one of {}", several.iter().format(", "))),
                });
            }
        };
        unread.into_iter().for_each(|error| tracing::warn!(error = %Report::new(error), "could not look for other matches"));
        let (command, env) = match (command, service) {
            ([], Some(service)) => service.client(&state.services)?,
            ([], None) => (vec!["sh".to_owned()], None),
            (words, _) => {
                let words = words.iter().map(|word| word.to_str().map(str::to_owned).ok_or_else(|| unavailable(address, "a command in a container takes UTF-8 arguments alone")));
                (words.collect::<Result<_, _>>()?, None)
            }
        };
        Ok(Destination::Container { runtime: Box::new(runtime), command, env })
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
}
