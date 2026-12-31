use core::fmt::Display;
use core::time::Duration;
use std::io::ErrorKind;

use futures::future::OptionFuture;
use itertools::Itertools;
use semver::Version;
use zirbana::app::process::Ready;
use zirbana_docker::{Daemon, Docker, DockerError};
use zirbana_machine::Machine;
use zirbana_machine::Privilege;
use zirbana_machine::docker::{Configuration, GROUP, Installation, Membership, RELEASE, Registries};
use zirbana_provisioning::graph::Reason;

use self::guest::Guest;
use super::graph::here;
use crate::DeploymentError;
use crate::errors::both;
use crate::host::Run;
use crate::host::docker::{LocalEngine, Provider, identified, is_forbidden};
use crate::host::paths::{EngineHome, Location};
use crate::host::progress::{Phase, Progress};
use crate::operator::Context;
use crate::plan::report::local::{self, Effect};
use crate::state::work::sessions::HostAction;
use crate::state::work::steps::StepKind;

// --- [MODULES] -------------------------------------------------------------------------

pub mod guest;

// --- [TYPES] ---------------------------------------------------------------------------

enum Remedy<'home> {
    Guest(Guest<'home>),
    Program(Provider, &'static [&'static str]),
    Installation(Installation, Version),
    Unknown(DockerError),
}

impl Remedy<'_> {
    async fn effects(&self, context: &Context<'_>) -> Result<Vec<Effect>, DeploymentError> {
        match self {
            Self::Guest(guest) => guest.effects(&context.project, &context.document.local.docker).await,
            Self::Program(provider, _) => Ok(vec![Effect { action: HostAction::Start, subject: provider.to_string(), reason: Reason::Stopped, .. }]),
            Self::Installation(installation, release) => Ok(local::engine(&installation.changes(release)).collect()),
            Self::Unknown(_) => Ok(Vec::new()),
        }
    }

    async fn apply(self, run: &Run, declared: Option<&Context<'_>>) -> Result<(), DeploymentError> {
        match self {
            Self::Guest(guest) => guest.converge(run, declared.map(|context| (&context.project, &context.document.local.docker))).await,
            Self::Program(provider, command) => {
                preparing(run, provider);
                Ok(Machine::LOCAL.exec(command).await.map(drop)?)
            }
            Self::Installation(installation, release) => {
                preparing(run, format_args!("{} {release}", Provider::System));
                let _terminal = run.foreground();
                Ok(installation.prepare(Machine::LOCAL, &release, &EngineHome::System.path(Location::DockerReceipt), Duration::from_mins(2)).await.map(drop)?)
            }
            Self::Unknown(refused) => Err(refused.into()),
        }
    }
}

struct MissingRegistries {
    registries: Registries,
    is_read: bool,
    machine: Machine,
    configuration: Configuration,
}

impl MissingRegistries {
    const fn restarts(&self) -> bool { self.registries.restarts(&self.configuration) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'home> LocalEngine<'home> {
    // --- [CHANGES]

    async fn examine(&self, is_declared: bool) -> Result<(Option<Docker>, Option<Remedy<'home>>), DeploymentError> {
        let remedy = match (self.provider, self.host().answer(Duration::ZERO).await) {
            (Provider::Guest, Ok(docker)) if is_declared => return Ok((Some(docker), Some(Remedy::Guest(Guest::new(self)?)))),
            (_, Ok(docker)) => return Ok((Some(docker), None)),
            (Provider::System, Err(refused)) => {
                let installation = Installation::observe(&Machine::LOCAL, GROUP).await?;
                let release = installation.release.clone().unwrap_or(RELEASE);
                match installation.membership {
                    Membership::NextLogin if is_forbidden(&refused) => return Err(DeploymentError::Regroup),
                    _ if installation.changes(&release).is_empty() => return Err(refused.into()),
                    Membership::Effective | Membership::NextLogin | Membership::Absent => Remedy::Installation(installation, release),
                }
            }
            (_, Err(refused)) if is_forbidden(&refused) => return Err(refused.into()),
            (Provider::Guest, Err(_)) => Remedy::Guest(Guest::new(self)?),
            (Provider::Desktop, Err(_)) => Remedy::Program(self.provider, &["docker", "desktop", "start"]),
            (Provider::Rootless, Err(_)) => Remedy::Program(self.provider, &["systemctl", "--user", "start", "docker.service"]),
            (Provider::Other, Err(refused)) => Remedy::Unknown(refused),
        };
        Ok((None, Some(remedy)))
    }

    pub(crate) async fn plan(&self, context: &Context<'_>) -> Result<(Option<(Docker, Daemon)>, Vec<Effect>), DeploymentError> {
        let (docker, remedy) = self.examine(true).await?;
        let engine = async { Ok::<_, DeploymentError>(OptionFuture::from(docker.map(identified)).await.transpose()?) };
        let (engine, effects) = tokio::join!(engine, OptionFuture::from(remedy.as_ref().map(|remedy| remedy.effects(context))));
        let (engine, effects) = both(engine, effects.unwrap_or(Ok(Vec::new())))?;
        let missing = match &engine {
            Some(_) => self.missing_registries(&context.reachable_registries()).await?,
            None => None,
        };
        let allowed = missing.iter().flat_map(|missing| {
            let action = if missing.is_read { HostAction::AllowRegistry } else { HostAction::CheckRegistry };
            local::registries(action, &missing.registries, missing.restarts().then_some(self.provider))
        });
        Ok((engine, effects.into_iter().chain(allowed).collect()))
    }

    pub(crate) async fn start(&self, run: &Run, declared: Option<&Context<'_>>) -> Result<(Docker, Daemon), DeploymentError> {
        let answering = match (self.provider, declared) {
            (Provider::Guest, Some(_)) => None,
            (Provider::Guest | Provider::Desktop | Provider::Rootless | Provider::System | Provider::Other, _) => self.host().answer(Duration::ZERO).await.ok(),
        };
        let engine = match answering {
            Some(docker) => identified(docker).await?,
            None => {
                let starting = async {
                    let (_, remedy) = self.examine(declared.is_some()).await?;
                    OptionFuture::from(remedy.map(|remedy| remedy.apply(run, declared))).await.unwrap_or(Ok(()))?;
                    self.answered().await
                };
                let engine = self.while_locked(starting).await?;
                run.progressed(Progress::Change { address: here(StepKind::Runtime), phase: Phase::Completed });
                engine
            }
        };
        let Some(context) = declared else { return Ok(engine) };
        let Some(missing) = self.missing_registries(&context.reachable_registries()).await? else { return Ok(engine) };
        run.doing(&here(StepKind::Runtime), format_args!("letting Docker reach {}", missing.registries.hosts().join(", ")));
        if missing.restarts() {
            tracing::warn!(engine = %self.provider, "Docker restarts to reach the declared registries, which stops its containers");
        }
        let _terminal = run.foreground();
        self.while_locked(async { Ok(missing.registries.allow(&missing.machine, &missing.configuration).await?) }).await?;
        if missing.restarts() { self.answered().await } else { Ok(engine) }
    }

    async fn answered(&self) -> Result<(Docker, Daemon), DeploymentError> { Ok(identified(self.reached(self.host().answer(Ready::within().into()).await).await?).await?) }

    async fn while_locked<T>(&self, changing: impl Future<Output = Result<T, DeploymentError>>) -> Result<T, DeploymentError> {
        let (lock, privilege) = match self.provider {
            Provider::System => (EngineHome::System.path(Location::InstallLock), Privilege::Root),
            Provider::Guest | Provider::Desktop | Provider::Rootless | Provider::Other => (self.home.path(Location::DockerLock), Privilege::User),
        };
        Box::pin(Machine::LOCAL.with_privilege(privilege).while_locked(&lock, changing, DeploymentError::from)).await
    }

    // --- [REGISTRIES]

    async fn configuration(&self) -> Result<Option<(Machine, Configuration)>, DeploymentError> {
        let socket = || self.socket.clone();
        match self.provider {
            Provider::Guest => Guest::new(self)?.machine().await.map(|machine| Some((machine.root(), Configuration::System))),
            Provider::System => Ok(Some((Machine::LOCAL, Configuration::System))),
            Provider::Rootless => Ok(Some((Machine::LOCAL, Configuration::Rootless { socket: socket() }))),
            Provider::Desktop => Ok(Some((Machine::LOCAL, Configuration::Desktop { socket: socket() }))),
            Provider::Other => Ok(None),
        }
    }

    async fn missing_registries(&self, declared: &Registries) -> Result<Option<MissingRegistries>, DeploymentError> {
        if declared.is_empty() {
            return Ok(None);
        }
        let Some((machine, configuration)) = self.configuration().await? else { return Ok(None) };
        let (registries, is_read) = match declared.missing(&machine, &configuration).await {
            Err(denied) if denied.kind() == ErrorKind::PermissionDenied => (declared.clone(), false),
            read => (read?, true),
        };
        Ok((!registries.is_empty()).then_some(MissingRegistries { registries, is_read, machine, configuration }))
    }
}

fn preparing(run: &Run, step: impl Display) { run.doing(&here(StepKind::Runtime), format_args!("starting {step}")); }
