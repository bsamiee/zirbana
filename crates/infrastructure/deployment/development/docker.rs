use core::fmt::Display;
use core::time::Duration;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use semver::Version;
use zirbana::app::process::Ready;
use zirbana::reference::Segment;
use zirbana_docker::client::hosts::{SYSTEM_SOCKET, configured, desktop, rootless};
use zirbana_docker::{ConnectionError, Daemon, Docker, DockerError, Host, Project};
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_machine::docker::{self, GROUP, Installation, Membership, RELEASE, prepare};
use zirbana_placement::resources::Os;
use zirbana_provisioning::graph::Reason;

use self::guest::Guest;
use super::graph::here;
use crate::DeploymentError;
use crate::errors::both;
use crate::host::paths::{EngineHome, LIMA_INSTANCE, Location};
use crate::host::progress::{Phase, Progress};
use crate::host::{Run, SYSTEM};
use crate::plan::report::local::{self, Effect};

// --- [MODULES] -------------------------------------------------------------------------

pub mod guest;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
enum Provider {
    #[display("guest {}", LIMA_INSTANCE)]
    Guest,
    #[display("Docker Desktop")]
    Desktop,
    #[display("rootless Docker")]
    Rootless,
    #[display("Docker Engine")]
    System,
    #[display("Docker")]
    Other,
}

#[derive(Debug, Clone)]
pub struct LocalEngine<'home> {
    home: EngineHome<'home>,
    provider: Provider,
    socket: PathBuf,
}

impl<'home> LocalEngine<'home> {
    // --- [DISCOVERY]

    pub fn find(home: EngineHome<'home>) -> Result<Self, DockerError> {
        match configured()? {
            Some(selected) => Ok(Self::at(home, selected)),
            None => {
                let mut present = Self::known(home).map(|engine| Ok::<_, io::Error>(engine.is_present()?.then_some(engine)));
                Ok(present.find_map(Result::transpose).transpose()?.unwrap_or_else(|| Self::own(home)))
            }
        }
    }

    #[must_use]
    pub fn at(home: EngineHome<'home>, socket: PathBuf) -> Self {
        let selected = canonical(&socket);
        Self::known(home).find(|engine| canonical(&engine.socket) == selected).unwrap_or(Self { home, provider: Provider::Other, socket })
    }

    fn own(home: EngineHome<'home>) -> Self {
        match SYSTEM {
            Os::Macos => Self { home, provider: Provider::Guest, socket: home.path(Location::Guest).join(guest::SOCKET) },
            Os::Linux => Self { home, provider: Provider::System, socket: SYSTEM_SOCKET.into() },
        }
    }

    fn known(home: EngineHome<'home>) -> impl Iterator<Item = Self> {
        let desktop = match home {
            EngineHome::User(folder) => Some(Self { home, provider: Provider::Desktop, socket: desktop(folder) }),
            EngineHome::System => None,
        };
        let engines = match SYSTEM {
            Os::Macos => [Some(Self::own(home)), desktop, Some(Self { home, provider: Provider::Other, socket: SYSTEM_SOCKET.into() })],
            Os::Linux => [Some(Self { home, provider: Provider::Rootless, socket: rootless() }), Some(Self::own(home)), desktop],
        };
        engines.into_iter().flatten()
    }

    fn is_present(&self) -> io::Result<bool> {
        match self.provider {
            Provider::Guest => fs_err::exists(self.home.path(Location::Guest)),
            Provider::Desktop | Provider::Rootless | Provider::System | Provider::Other => fs_err::exists(&self.socket),
        }
    }

    #[must_use]
    pub fn host(&self) -> Host {
        let socket = canonical(&self.socket).into();
        match self.provider {
            Provider::Guest => Host::VirtualMachine(socket),
            Provider::Desktop | Provider::Rootless | Provider::System | Provider::Other => Host::Socket(socket),
        }
    }

    // --- [CONNECTION]

    pub async fn connect(&self) -> Result<Docker, DeploymentError> { self.reached(self.host().ping().await).await }

    pub(crate) async fn observe(&self) -> Result<Option<(Docker, Daemon)>, DeploymentError> {
        match self.host().ping().await {
            Ok(docker) => Ok(Some(identified(docker).await?)),
            Err(refused) if refused.is_stopped() => Ok(None),
            Err(refused) => Err(self.refusal(refused).await),
        }
    }

    async fn reached(&self, answer: Result<Docker, DockerError>) -> Result<Docker, DeploymentError> {
        match answer {
            Ok(docker) => Ok(docker),
            Err(refused) => Err(self.refusal(refused).await),
        }
    }

    async fn refusal(&self, refused: DockerError) -> DeploymentError {
        let joining = match self.provider {
            Provider::System if is_forbidden(&refused) => Installation::observe(&Machine::Local, GROUP).await.map(|installation| installation.membership == Membership::NextLogin),
            Provider::Guest | Provider::Desktop | Provider::Rootless | Provider::System | Provider::Other => Ok(false),
        };
        match joining {
            Ok(true) => DeploymentError::Regroup,
            Ok(false) => refused.into(),
            Err(unread) => unread.into(),
        }
    }

    // --- [CHANGES]

    pub(crate) async fn plan(&self, project: &Project, request: &zirbana::local::Docker) -> Result<(Option<(Docker, Daemon)>, Vec<Effect>), DeploymentError> {
        match self.provider {
            Provider::Guest => {
                let guest = Guest::new(self)?;
                let (engine, effects) = tokio::join!(self.observe(), guest.effects(project, request));
                both(engine, effects)
            }
            Provider::System => match self.host().ping().await {
                Ok(docker) => Ok((Some(identified(docker).await?), Vec::new())),
                Err(refused) if refused.is_stopped() || is_forbidden(&refused) => match missing(&refused).await? {
                    (_, changes) if changes.is_empty() => Err(refused.into()),
                    (_, changes) => Ok((None, local::engine(&changes).collect())),
                },
                Err(refused) => Err(refused.into()),
            },
            Provider::Desktop | Provider::Rootless => Ok(match self.observe().await? {
                None => (None, vec![Effect { action: "start", subject: self.provider.to_string(), reason: Reason::Stopped, .. }]),
                engine => (engine, Vec::new()),
            }),
            Provider::Other => self.observe().await.map(|engine| (engine, Vec::new())),
        }
    }

    pub(crate) async fn start(&self, run: &Run, request: Option<(&Project, &zirbana::local::Docker)>) -> Result<(Docker, Daemon), DeploymentError> {
        let answering = match (self.provider, request) {
            (Provider::Guest, Some(_)) => None,
            (Provider::Guest | Provider::Desktop | Provider::Rootless | Provider::System | Provider::Other, _) => self.host().ping().await.ok(),
        };
        match answering {
            Some(docker) => Ok(identified(docker).await?),
            None => {
                let (lock, privilege) = match self.provider {
                    Provider::System => (EngineHome::System.path(Location::InstallLock), Privilege::Root),
                    Provider::Guest | Provider::Desktop | Provider::Rootless | Provider::Other => (self.home.path(Location::DockerLock), Privilege::User),
                };
                let starting = async {
                    self.launch(run, request).await?;
                    Ok(identified(self.reached(self.host().wait(Ready::within().into()).await).await?).await?)
                };
                let engine = Box::pin(Machine::Local.while_locked(&lock, privilege, starting, DeploymentError::from)).await?;
                run.progressed(Progress::Change { address: here(Some(Segment::Runtime)), phase: Phase::Completed });
                Ok(engine)
            }
        }
    }

    async fn launch(&self, run: &Run, request: Option<(&Project, &zirbana::local::Docker)>) -> Result<(), DeploymentError> {
        let execute = async |command: &[&str]| {
            preparing(run, self.provider);
            Ok::<_, DeploymentError>(Machine::Local.exec(command, &[], Privilege::User).await.map(drop)?)
        };
        match (self.provider, self.host().ping().await) {
            (Provider::Guest, Ok(_)) if request.is_none() => Ok(()),
            (Provider::Guest, _) => Guest::new(self)?.converge(run, request).await,
            (Provider::Desktop | Provider::Rootless | Provider::System | Provider::Other, Ok(_)) => Ok(()),
            (Provider::Desktop, Err(_)) => execute(&["docker", "desktop", "start"]).await,
            (Provider::Rootless, Err(_)) => execute(&["systemctl", "--user", "start", "docker.service"]).await,
            (Provider::System, Err(refused)) => match missing(&refused).await? {
                (_, changes) if changes.is_empty() => Err(refused.into()),
                (release, changes) => {
                    preparing(run, format_args!("{} {release}", self.provider));
                    let _terminal = run.foreground();
                    Ok(prepare(&mut Machine::Local, &changes, &release, GROUP, &EngineHome::System.path(Location::DockerReceipt), Duration::from_mins(2)).await?)
                }
            },
            (Provider::Other, Err(refused)) => Err(refused.into()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn canonical(socket: &Path) -> PathBuf {
    let resolved = socket.ancestors().find_map(|folder| Some(fs_err::canonicalize(folder).ok()?.join(socket.strip_prefix(folder).ok()?)));
    resolved.as_deref().unwrap_or(socket).components().collect()
}

fn is_forbidden(refused: &DockerError) -> bool { matches!(refused, DockerError::Unreachable(ConnectionError::Socket { source, .. }) if source.kind() == ErrorKind::PermissionDenied) }

async fn identified(docker: Docker) -> Result<(Docker, Daemon), DockerError> {
    let daemon = docker.clone().with_request_timeout(Ready::within().into()).daemon().await?;
    Ok((docker, daemon))
}

async fn missing(refused: &DockerError) -> Result<(Version, Vec<docker::Change>), DeploymentError> {
    let installation = Installation::observe(&Machine::Local, GROUP).await?;
    match installation.membership {
        Membership::NextLogin if is_forbidden(refused) => Err(DeploymentError::Regroup),
        Membership::Effective | Membership::NextLogin | Membership::Absent => {
            let release = installation.release.clone().unwrap_or(RELEASE);
            let changes = installation.changes(&release);
            Ok((release, changes))
        }
    }
}

fn preparing(run: &Run, step: impl Display) { run.doing(&here(Some(Segment::Runtime)), format_args!("starting {step}")); }
