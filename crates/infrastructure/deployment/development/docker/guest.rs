use core::iter;
use std::error::Report;
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::path::PathBuf;

use bollard::query_parameters::ListContainersOptions;
use bytesize::ByteSize;
use futures::future::join_all;
use itertools::Itertools;
use serde_json::Map;
use zirbana::app::process::Ready;
use zirbana::local::DockerStart;
use zirbana::quantities::Size;
use zirbana_docker::containers::names;
use zirbana_docker::{DockerError, Host, Label, Project};
use zirbana_lima::configuration::Allocation;
use zirbana_lima::instances::Requirement;
use zirbana_lima::{Change, Configuration, Lima, LimaError};
use zirbana_machine::docker::{INSTALLER, RELEASE};
use zirbana_service_manager::plan::Plan;
use zirbana_service_manager::supervision::{Restart, Scope};
use zirbana_service_manager::{Manager, Service, ServiceId};

use super::{LocalEngine, preparing};
use crate::DeploymentError;
use crate::development::checkouts::{Checkout, Records};
use crate::development::cleanup::services;
use crate::host::Run;
use crate::host::ownership::labelled;
use crate::host::paths::{EngineHome, LIMA_INSTANCE, Location};
use crate::machines::daemons::service_name;
use crate::plan::report::local::{self, Effect};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const SOCKET: &str = "sock/docker.sock";

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Guest<'home> {
    home: EngineHome<'home>,
    host: Host,
    lima: Lima,
}

impl<'home> Guest<'home> {
    pub(super) fn new(engine: &LocalEngine<'home>) -> Result<Self, LimaError> {
        let home = engine.home;
        let lima = Lima::new(home.path(Location::Limactl), home.path(Location::Lima), OsStr::new(Manager::Launchd.default_path()))?;
        Ok(Self { home, host: engine.host(), lima })
    }

    async fn requests(&self, own: Option<&Project>) -> Result<Vec<(PathBuf, zirbana::local::Docker)>, DeploymentError> {
        let (records, unread) = Records::read(self.home).await?;
        let is_sharing = |(name, checkout): &(String, Checkout)| {
            own.is_none_or(|project| project.name != *name) && checkout.docker.as_ref().is_none_or(|engine| self.host.local_socket() == Some(engine.socket.as_path()))
        };
        let sharing = records.projects.into_iter().filter(is_sharing).filter_map(|(_, checkout)| Some((checkout.guest?, checkout)));
        let present = sharing.map(async |(request, checkout)| Ok::<_, DeploymentError>((!checkout.is_gone().await?).then(|| (PathBuf::from(checkout.folder), request))));
        let (requests, unknown): (Vec<_>, Vec<_>) = join_all(present).await.into_iter().filter_map(Result::transpose).partition_result();
        DeploymentError::all(unread.into_iter().chain(unknown))?;
        Ok(requests)
    }

    async fn containers(&self) -> Result<Vec<String>, DockerError> {
        let listed = match self.host.clone().ping().await {
            Err(refused) if refused.is_stopped() => Vec::new(),
            answer => answer?.with_request_timeout(Ready::within().into()).api().list_containers(None::<ListContainersOptions>).await?,
        };
        let described = listed.iter().flat_map(|container| {
            let folder = labelled(container.labels.as_ref(), Label::Folder);
            names(container).map(move |name| folder.map_or_else(|| name.to_owned(), |folder| format!("{name} of {folder}")))
        });
        Ok(described.collect())
    }

    // --- [CHANGES]

    pub(super) async fn effects(&self, project: &Project, request: &zirbana::local::Docker) -> Result<Vec<Effect>, DeploymentError> {
        let release = self.home.path(Location::LimaRelease);
        let (installed, instance, others) = tokio::join!(Lima::is_installed(&release), self.lima.instance(LIMA_INSTANCE, Ready::within().into()), self.requests(Some(project)));
        let (is_installed, others) = (installed?, others?);
        let requests = || iter::chain([request], others.iter().map(|(_, other)| other));
        let (change, shared) = match instance {
            Err(LimaError::NotInstalled { .. }) if !is_installed => (None, Vec::new()),
            Err(unread) => return Err(unread.into()),
            Ok(None) => (Some(self.lima.change(&Configuration::docker(RELEASE, &INSTALLER, SOCKET), None).await?), Vec::new()),
            Ok(Some(instance)) => {
                let default = self.lima.defaults().await?;
                let size = largest(requests(), default);
                let own = largest([request], default);
                let shared = others.iter().flat_map(|(folder, other)| {
                    let other = largest([other], default);
                    let cpus = (other.cpus == size.cpus && own.cpus != size.cpus).then(|| format!("{} CPUs", size.cpus));
                    let memory = (other.memory == size.memory && own.memory != size.memory).then(|| format!("{} of memory", ByteSize(size.memory.get())));
                    [cpus, memory].into_iter().flatten().map(move |share| format!("{share} for `{}`", folder.display()))
                });
                (Some(self.lima.change(&configuration(size), Some(&instance)).await?), shared.collect())
            }
        };
        let interrupted = match &change {
            Some(Change::Restart(_)) => self.containers().await?,
            Some(Change::Create(_) | Change::Start | Change::Edit(_) | Change::Unchanged) | None => Vec::new(),
        };
        let agent = self.login(requests().find_map(|docker| docker.start)).await?;
        Ok(local::guest(!is_installed, change.as_ref(), &interrupted, &shared).into_iter().chain(local::supervised("daemon", &agent)).collect())
    }

    pub(super) async fn converge(&self, run: &Run, request: Option<(&Project, &zirbana::local::Docker)>) -> Result<(), DeploymentError> {
        preparing(run, format_args!("guest {LIMA_INSTANCE}"));
        services(self.home).recover(&service_name("lima"), run.parallel).await?;
        Lima::install(&self.home.path(Location::LimaRelease)).await?;
        let instance = self.lima.instance(LIMA_INSTANCE, Ready::within().into()).await?;
        let progress = |requirement: Requirement| preparing(run, format_args!("guest {LIMA_INSTANCE}, {} of {}: {}", requirement.step, requirement.total, requirement.description));
        match (instance, request) {
            (Some(instance), None) => Ok(self.lima.apply(LIMA_INSTANCE, &instance.change(Map::new()), progress).await?),
            (instance, request) => {
                let (project, request) = request.unzip();
                let others = self.requests(project).await?;
                let requests = || others.iter().map(|(_, other)| other).chain(request);
                let size = largest(requests(), self.lima.defaults().await?);
                let change = self.lima.change(&configuration(size), instance.as_ref()).await?;
                match &change {
                    Change::Restart(_) => match self.containers().await {
                        Ok(containers) => tracing::warn!(containers = containers.join(", "), "the Linux guest restarts, which stops its containers"),
                        Err(unread) => tracing::warn!(error = %Report::new(unread), "the Linux guest restarts, which stops its containers, and they could not be listed"),
                    },
                    Change::Create(_) | Change::Start | Change::Edit(_) | Change::Unchanged => (),
                }
                self.lima.apply(LIMA_INSTANCE, &change, progress).await?;
                Ok(services(self.home).apply(&self.login(requests().find_map(|docker| docker.start)).await?, run.parallel).await?)
            }
        }
    }

    // --- [LOGIN]

    async fn login(&self, start: Option<DockerStart>) -> Result<Plan, DeploymentError> {
        let (services, name) = (services(self.home), service_name("lima"));
        let declared = start.map(|DockerStart::Login| self.agent(&name)).transpose()?;
        let observed = services.observe(&name, &[]).await?;
        Ok(services.plan(&name, declared.as_slice(), &observed)?)
    }

    fn agent(&self, name: &str) -> Result<Service, DeploymentError> {
        let (command, lock) = (self.lima.command(&Lima::start_arguments(LIMA_INSTANCE)), self.home.path(Location::DockerLock));
        let start = command.as_std();
        let text = |word: &OsStr| word.to_str().map(str::to_owned).ok_or_else(|| DeploymentError::from(io::Error::from(ErrorKind::InvalidFilename)));
        Ok(Service {
            id: ServiceId::new(name.to_owned(), Scope::User),
            program: "/usr/bin/lockf".to_owned(),
            arguments: iter::chain([OsStr::new("-k"), lock.as_os_str(), start.get_program()], start.get_args()).map(text).collect::<Result<_, _>>()?,
            environment: start.get_envs().map(|(key, value)| Ok((text(key)?, text(value.unwrap_or_default())?))).collect::<Result<_, DeploymentError>>()?,
            restart: Restart::OnFailure,
            ..
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn largest<'checkout>(requests: impl IntoIterator<Item = &'checkout zirbana::local::Docker>, default: Allocation) -> Allocation {
    let sizes = requests.into_iter().map(|request| Allocation { cpus: request.cpus.unwrap_or(default.cpus), memory: request.memory.map_or(default.memory, |Size(bytes)| bytes) });
    sizes.reduce(|left, right| Allocation { cpus: left.cpus.max(right.cpus), memory: left.memory.max(right.memory) }).unwrap_or(default)
}

fn configuration(Allocation { cpus, memory }: Allocation) -> Configuration { Configuration { cpus: Some(cpus), memory: Some(memory), ..Configuration::docker(RELEASE, &INSTALLER, SOCKET) } }
