use core::fmt::Display;
use core::iter;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::sync::Arc;

use futures::future::OptionFuture;
use itertools::Itertools;
use semver::Version;
use zirbana::app::process::Ready;
use zirbana_docker::installation::{Installation, Membership, RELEASE};
use zirbana_docker::registries::Configuration;
use zirbana_docker::{Daemon, Docker, DockerError};
use zirbana_machine::{Machine, Privilege};
use zirbana_provisioning::graph::Reason;
use zirbana_registry::Client;

use self::guest::Guest;
use super::graph::here;
use crate::host::Run;
use crate::host::docker::{LocalEngine, Provider, identified, is_forbidden};
use crate::host::paths::{EngineHome, Location};
use crate::host::progress::{Phase, Progress};
use crate::operator::Context;
use crate::plan::report::local::{self, Effect};
use crate::state::work::sessions::HostAction;
use crate::state::work::steps::StepKind;
use crate::{DeploymentError, Regroup};

// --- [MODULES] -------------------------------------------------------------------------

pub mod guest;

// --- [TYPES] ---------------------------------------------------------------------------

enum Remedy<'home> {
    Guest(Guest<'home>),
    Program(Provider, &'static [&'static str]),
    Installation(Installation, Version),
    Registries { registry: Arc<Client>, hosts: BTreeSet<String>, action: HostAction, machine: Machine, configuration: Configuration },
    Unknown(DockerError),
}

impl Remedy<'_> {
    async fn effects(&self, context: &Context<'_>) -> Result<Vec<Effect>, DeploymentError> {
        match self {
            Self::Guest(guest) => guest.effects(&context.project, &context.document.local.docker).await,
            Self::Program(provider, _) => Ok(vec![Effect { action: HostAction::Start, subject: provider.to_string(), reason: Reason::Stopped, .. }]),
            Self::Installation(installation, release) => Ok(local::engine(&installation.changes(release)).collect()),
            Self::Registries { hosts, action, configuration, .. } => Ok(local::registries(*action, hosts, configuration.restarts().then_some(Provider::Desktop)).collect()),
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
            Self::Registries { registry, hosts, machine, configuration, .. } => {
                run.doing(&here(StepKind::Runtime), format_args!("letting Docker reach {}", hosts.iter().join(", ")));
                if configuration.restarts() {
                    tracing::warn!(engine = %Provider::Desktop, "Docker restarts to reach the declared registries, which stops its containers");
                }
                let _terminal = run.foreground();
                Ok(configuration.allow(&machine, &registry.connections).await?)
            }
            Self::Unknown(refused) => Err(refused.into()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'home> LocalEngine<'home> {
    // --- [CHANGES]

    async fn examine(&self, declared: Option<&Context<'_>>) -> Result<(Option<Docker>, Option<Remedy<'home>>), DeploymentError> {
        let remedy = match (self.provider, self.host().answer(Duration::ZERO).await) {
            (Provider::Guest, Ok(docker)) if declared.is_some() => return Ok((Some(docker), Some(Remedy::Guest(Guest::new(self)?)))),
            (_, Ok(docker)) => return Ok((Some(docker), None)),
            (Provider::System, Err(refused)) => {
                let installation = Installation::observe(&Machine::LOCAL).await?;
                let release = installation.release.clone().unwrap_or(RELEASE);
                match installation.membership {
                    Membership::NextLogin if is_forbidden(&refused) => return Err(Regroup.into()),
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
        let (docker, remedy) = self.examine(Some(context)).await?;
        let engine = OptionFuture::from(docker.map(identified)).await.transpose()?;
        let missing = match &engine {
            Some(_) => self.missing_registries(context).await?,
            None => None,
        };
        let effects = DeploymentError::settled::<_, Vec<_>>(iter::chain(&remedy, &missing).map(|remedy| remedy.effects(context))).await?;
        Ok((engine, effects.concat()))
    }

    pub(crate) async fn start(&self, run: &Run, declared: Option<&Context<'_>>) -> Result<(Docker, Daemon), DeploymentError> {
        let changing = async |remedy: Option<Remedy<'home>>| {
            OptionFuture::from(remedy.map(|remedy| remedy.apply(run, declared))).await.unwrap_or(Ok(()))?;
            Ok::<_, DeploymentError>(identified(self.reached(self.host().answer(Ready::within().into()).await).await?).await?)
        };
        let engine = if let Ok((Some(docker), None)) = self.examine(declared).await {
            identified(docker).await?
        } else {
            let engine = self.while_locked(async { changing(self.examine(declared).await?.1).await }).await?;
            run.progressed(Progress::Change { address: here(StepKind::Runtime), phase: Phase::Completed });
            engine
        };
        match OptionFuture::from(declared.map(|context| self.missing_registries(context))).await.transpose()?.flatten() {
            Some(missing) => self.while_locked(changing(Some(missing))).await,
            None => Ok(engine),
        }
    }

    async fn while_locked<T>(&self, changing: impl Future<Output = Result<T, DeploymentError>>) -> Result<T, DeploymentError> {
        let (lock, privilege) = match self.provider {
            Provider::System => (EngineHome::System.path(Location::InstallLock), Privilege::Root),
            Provider::Guest | Provider::Desktop | Provider::Rootless | Provider::Other => (self.home.path(Location::DockerLock), Privilege::User),
        };
        Box::pin(Machine::LOCAL.with_privilege(privilege).while_locked(&lock, changing)).await?
    }

    // --- [REGISTRIES]

    async fn missing_registries(&self, context: &Context<'_>) -> Result<Option<Remedy<'home>>, DeploymentError> {
        let registry = context.registry()?;
        if registry.connections.is_empty() {
            return Ok(None);
        }
        let (machine, configuration) = match self.provider {
            Provider::Guest => (Guest::new(self)?.machine().await?.root(), Configuration::System),
            Provider::System => (Machine::LOCAL, Configuration::System),
            Provider::Rootless => (Machine::LOCAL, Configuration::Rootless),
            Provider::Desktop => (Machine::LOCAL, Configuration::Desktop),
            Provider::Other => return Ok(None),
        };
        let (hosts, action) = match configuration.missing(&machine, &registry.connections).await {
            Err(denied) if denied.kind() == ErrorKind::PermissionDenied => (registry.connections.keys().map(ToString::to_string).collect(), HostAction::CheckRegistry),
            read => (read?, HostAction::AllowRegistry),
        };
        Ok((!hosts.is_empty()).then_some(Remedy::Registries { registry, hosts, action, machine, configuration }))
    }
}

fn preparing(run: &Run, step: impl Display) { run.doing(&here(StepKind::Runtime), format_args!("starting {step}")); }
