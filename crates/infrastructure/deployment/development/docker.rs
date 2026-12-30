use core::fmt::Display;
use core::time::Duration;
use std::io::ErrorKind;

use itertools::Itertools;
use semver::Version;
use zirbana::app::process::Ready;
use zirbana::project::Document;
use zirbana::reference::Segment;
use zirbana_docker::{Daemon, Docker, DockerError, Project};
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
use crate::machines::registries;
use crate::plan::report::local::{self, Effect};
use crate::state::work::sessions::HostAction;

// --- [MODULES] -------------------------------------------------------------------------

pub mod guest;

// --- [TYPES] ---------------------------------------------------------------------------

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

impl LocalEngine<'_> {
    // --- [CHANGES]

    pub(crate) async fn plan(&self, project: &Project, document: &Document) -> Result<(Option<(Docker, Daemon)>, Vec<Effect>), DeploymentError> {
        let (engine, effects) = match self.provider {
            Provider::Guest => {
                let guest = Guest::new(self)?;
                let (engine, effects) = tokio::join!(self.observe(), guest.effects(project, &document.local.docker));
                both(engine, effects)?
            }
            Provider::System => match self.host().answer(Duration::ZERO).await {
                Ok(docker) => (Some(identified(docker).await?), Vec::new()),
                Err(refused) if refused.is_stopped() || is_forbidden(&refused) => {
                    let (installation, release) = missing(&refused).await?;
                    match installation.changes(&release) {
                        changes if changes.is_empty() => return Err(refused.into()),
                        changes => (None, local::engine(&changes).collect()),
                    }
                }
                Err(refused) => return Err(refused.into()),
            },
            Provider::Desktop | Provider::Rootless => match self.observe().await? {
                None => (None, vec![Effect { action: HostAction::Start, subject: self.provider.to_string(), reason: Reason::Stopped, .. }]),
                engine => (engine, Vec::new()),
            },
            Provider::Other => (self.observe().await?, Vec::new()),
        };
        let missing = match &engine {
            Some(_) => self.missing_registries(&registries(document)).await?,
            None => None,
        };
        let allowed = missing.iter().flat_map(|missing| {
            let action = if missing.is_read { HostAction::AllowRegistry } else { HostAction::CheckRegistry };
            local::registries(action, &missing.registries, missing.restarts().then_some(self.provider))
        });
        Ok((engine, effects.into_iter().chain(allowed).collect()))
    }

    pub(crate) async fn start(&self, run: &Run, declared: Option<(&Project, &Document)>) -> Result<(Docker, Daemon), DeploymentError> {
        let request = declared.map(|(project, document)| (project, &document.local.docker));
        let answering = match (self.provider, request) {
            (Provider::Guest, Some(_)) => None,
            (Provider::Guest | Provider::Desktop | Provider::Rootless | Provider::System | Provider::Other, _) => self.host().answer(Duration::ZERO).await.ok(),
        };
        let engine = match answering {
            Some(docker) => identified(docker).await?,
            None => {
                let starting = async {
                    self.launch(run, request).await?;
                    self.answered().await
                };
                let engine = self.while_locked(starting).await?;
                run.progressed(Progress::Change { address: here(Some(Segment::Runtime)), phase: Phase::Completed });
                engine
            }
        };
        let Some((_, document)) = declared else { return Ok(engine) };
        let Some(missing) = self.missing_registries(&registries(document)).await? else { return Ok(engine) };
        run.doing(&here(Some(Segment::Runtime)), format_args!("letting Docker reach {}", missing.registries.hosts().join(", ")));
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

    async fn launch(&self, run: &Run, request: Option<(&Project, &zirbana::local::Docker)>) -> Result<(), DeploymentError> {
        let execute = async |command: &[&str]| {
            preparing(run, self.provider);
            Ok::<_, DeploymentError>(Machine::LOCAL.exec(command).await.map(drop)?)
        };
        match (self.provider, self.host().answer(Duration::ZERO).await) {
            (Provider::Guest, Ok(_)) if request.is_none() => Ok(()),
            (Provider::Guest, _) => Guest::new(self)?.converge(run, request).await,
            (Provider::Desktop | Provider::Rootless | Provider::System | Provider::Other, Ok(_)) => Ok(()),
            (Provider::Desktop, Err(_)) => execute(&["docker", "desktop", "start"]).await,
            (Provider::Rootless, Err(_)) => execute(&["systemctl", "--user", "start", "docker.service"]).await,
            (Provider::System, Err(refused)) => match missing(&refused).await? {
                (installation, release) if installation.changes(&release).is_empty() => Err(refused.into()),
                (installation, release) => {
                    preparing(run, format_args!("{} {release}", self.provider));
                    let _terminal = run.foreground();
                    Ok(installation.prepare(Machine::LOCAL, &release, &EngineHome::System.path(Location::DockerReceipt), Duration::from_mins(2)).await.map(drop)?)
                }
            },
            (Provider::Other, Err(refused)) => Err(refused.into()),
        }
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

async fn missing(refused: &DockerError) -> Result<(Installation, Version), DeploymentError> {
    let installation = Installation::observe(&Machine::LOCAL, GROUP).await?;
    match installation.membership {
        Membership::NextLogin if is_forbidden(refused) => Err(DeploymentError::Regroup),
        Membership::Effective | Membership::NextLogin | Membership::Absent => {
            let release = installation.release.clone().unwrap_or(RELEASE);
            Ok((installation, release))
        }
    }
}

fn preparing(run: &Run, step: impl Display) { run.doing(&here(Some(Segment::Runtime)), format_args!("starting {step}")); }
