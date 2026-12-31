use core::time::Duration;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};

use futures::future::OptionFuture;
use zirbana::app::process::Ready;
use zirbana_docker::hosts::{SYSTEM_SOCKET, configured, desktop, rootless};
use zirbana_docker::installation::{Installation, Membership};
use zirbana_docker::{Daemon, Docker, DockerError, Host};
use zirbana_machine::Machine;
use zirbana_service_manager::supervision::Manager;

use super::paths::{EngineHome, LIMA_INSTANCE, Location};
use crate::{DeploymentError, Regroup};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const GUEST_SOCKET: &str = "sock/docker.sock";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub(crate) enum Provider {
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
    pub(crate) home: EngineHome<'home>,
    pub(crate) provider: Provider,
    pub(crate) socket: PathBuf,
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

    pub fn at(home: EngineHome<'home>, socket: PathBuf) -> Self {
        let selected = canonical(&socket);
        Self::known(home).find(|engine| canonical(&engine.socket) == selected).unwrap_or(Self { home, provider: Provider::Other, socket })
    }

    fn own(home: EngineHome<'home>) -> Self {
        match Manager::LOCAL {
            Manager::Launchd => Self { home, provider: Provider::Guest, socket: home.path(Location::Guest).join(GUEST_SOCKET) },
            Manager::Systemd => Self { home, provider: Provider::System, socket: SYSTEM_SOCKET.into() },
        }
    }

    fn known(home: EngineHome<'home>) -> impl Iterator<Item = Self> {
        let desktop = match home {
            EngineHome::User(folder) => Some(Self { home, provider: Provider::Desktop, socket: desktop(folder) }),
            EngineHome::System => None,
        };
        let engines = match Manager::LOCAL {
            Manager::Launchd => [Some(Self::own(home)), desktop, Some(Self { home, provider: Provider::Other, socket: SYSTEM_SOCKET.into() })],
            Manager::Systemd => [Some(Self { home, provider: Provider::Rootless, socket: rootless() }), Some(Self::own(home)), desktop],
        };
        engines.into_iter().flatten()
    }

    fn is_present(&self) -> io::Result<bool> {
        match self.provider {
            Provider::Guest => fs_err::exists(self.home.path(Location::Guest)),
            Provider::Desktop | Provider::Rootless | Provider::System | Provider::Other => fs_err::exists(&self.socket),
        }
    }

    pub fn host(&self) -> Host {
        let socket = canonical(&self.socket);
        match self.provider {
            Provider::Guest => Host::virtual_machine(&socket),
            Provider::Desktop | Provider::Rootless | Provider::System | Provider::Other => Host::socket(&socket),
        }
    }

    // --- [CONNECTION]

    pub async fn connect(&self) -> Result<Docker, DeploymentError> { self.reached(self.host().answer(Duration::ZERO).await).await }

    pub(crate) async fn running(&self) -> Result<Option<Docker>, DeploymentError> {
        match self.host().answer(Duration::ZERO).await {
            Ok(docker) => Ok(Some(docker)),
            Err(refused) if refused.is_stopped() => Ok(None),
            Err(refused) => Err(self.refusal(refused).await),
        }
    }

    pub(crate) async fn observe(&self) -> Result<Option<(Docker, Daemon)>, DeploymentError> { Ok(OptionFuture::from(self.running().await?.map(identified)).await.transpose()?) }

    pub(crate) async fn reached(&self, answer: Result<Docker, DockerError>) -> Result<Docker, DeploymentError> {
        match answer {
            Ok(docker) => Ok(docker),
            Err(refused) => Err(self.refusal(refused).await),
        }
    }

    async fn refusal(&self, refused: DockerError) -> DeploymentError {
        let joining = match self.provider {
            Provider::System if is_forbidden(&refused) => Installation::observe(&Machine::LOCAL).await.map(|installation| installation.membership == Membership::NextLogin),
            Provider::Guest | Provider::Desktop | Provider::Rootless | Provider::System | Provider::Other => Ok(false),
        };
        match joining {
            Ok(true) => Regroup.into(),
            Ok(false) => refused.into(),
            Err(unread) => unread.into(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn canonical(socket: &Path) -> PathBuf {
    let resolved = socket.ancestors().find_map(|folder| Some(fs_err::canonicalize(folder).ok()?.join(socket.strip_prefix(folder).ok()?)));
    resolved.as_deref().unwrap_or(socket).components().collect()
}

pub(crate) fn is_forbidden(refused: &DockerError) -> bool { matches!(refused, DockerError::Unreachable(_)) && refused.kind() == ErrorKind::PermissionDenied }

pub(crate) async fn identified(docker: Docker) -> Result<(Docker, Daemon), DockerError> {
    let daemon = docker.clone().with_request_timeout(Ready::within().into()).daemon().await?;
    Ok((docker, daemon))
}
