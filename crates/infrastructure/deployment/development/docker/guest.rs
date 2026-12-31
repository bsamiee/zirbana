use core::iter;
use core::time::Duration;
use std::error::Report;
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::path::PathBuf;

use bollard::query_parameters::ListContainersOptions;
use bytesize::ByteSize;
use futures::future::join_all;
use itertools::Itertools;
use secrecy::SecretString;
use serde_json::Map;
use zirbana::app::process::Ready;
use zirbana::local::DockerStart;
use zirbana::quantities::Size;
use zirbana_docker::containers::names;
use zirbana_docker::{DockerError, Host, Label, Project};
use zirbana_lima::{Allocation, Capabilities, Change, Lima, LimaError, Login, Plan, Requirement, Template};
use zirbana_machine::Machine;
use zirbana_machine::docker::{INSTALLER, RELEASE};
use zirbana_service_manager::supervision::{Restart, Scope};
use zirbana_service_manager::{Manager, Service, ServiceId, Trigger};
use zirbana_ssh::authentication::private_key;
use zirbana_ssh::host_keys::HostKeys;
use zirbana_ssh::{Client, ClientConfig};

use super::preparing;
use crate::DeploymentError;
use crate::host::Run;
use crate::host::docker::{GUEST_SOCKET, LocalEngine};
use crate::host::ownership::labelled;
use crate::host::paths::{EngineHome, LIMA_INSTANCE, Location};
use crate::machines::daemons::service_name;
use crate::plan::report::local::{self, Effect};
use crate::state::checkouts::{Checkout, Records};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Guest<'home> {
    home: EngineHome<'home>,
    host: Host,
    lima: Lima,
}

impl<'home> Guest<'home> {
    pub(super) fn new(engine: &LocalEngine<'home>) -> Result<Self, LimaError> {
        let home = engine.home;
        let lima = Lima::new(&home.path(Location::Limactl))?.with_home(&home.path(Location::Lima))?.with_search_path(Manager::Launchd.default_path().into());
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

    pub(super) async fn machine(&self) -> Result<Machine, DeploymentError> {
        let Login { address, port, user, identity, known_hosts } = self.lima.login(LIMA_INSTANCE).await?;
        let key = private_key(&SecretString::from(fs_err::tokio::read_to_string(identity).await?), None)?;
        let trust = HostKeys::read([known_hosts], address.as_str().into(), port).await?;
        Ok(Client::open(ClientConfig { host: address.into(), port, user: user.into(), auth: key.into(), trust, .. }).await?.into())
    }

    async fn containers(&self) -> Result<Vec<String>, DockerError> {
        let listed = match self.host.clone().answer(Duration::ZERO).await {
            Err(refused) if refused.is_stopped() => Vec::new(),
            answer => answer?.with_request_timeout(Ready::within().into()).api().list_containers(None::<ListContainersOptions>).await?,
        };
        let described = listed.iter().flat_map(|container| {
            let folder = labelled(container.labels.as_ref(), Label::Folder);
            names(container).map(move |name| folder.map_or_else(|| name.to_owned(), |folder| format!("{name} of {folder}")))
        });
        Ok(described.collect())
    }

    async fn interrupted(&self, change: &Change) -> Vec<String> {
        match change {
            Change::Restart(_) => self.containers().await.unwrap_or_else(|unread| {
                tracing::warn!(error = %Report::new(unread), "the containers of the Linux guest could not be listed");
                Vec::new()
            }),
            Change::Create(_) | Change::Start(_) | Change::Unchanged => Vec::new(),
        }
    }

    // --- [CHANGES]

    async fn restart_unless_docker_answers<'lima>(&self, plan: Plan<'lima>) -> Plan<'lima> {
        match &plan.change {
            Change::Unchanged if self.host.clone().answer(Ready::within().into()).await.is_err() => plan.with_restart(),
            Change::Create(_) | Change::Start(_) | Change::Restart(_) | Change::Unchanged => plan,
        }
    }

    async fn apply(&self, run: &Run, plan: Plan<'_>) -> Result<(), LimaError> {
        let plan = self.restart_unless_docker_answers(plan).await;
        let interrupted = self.interrupted(&plan.change).await;
        match &plan.change {
            Change::Restart(_) => tracing::warn!(containers = interrupted.join(", "), "the Linux guest restarts, which stops its containers"),
            Change::Create(_) | Change::Start(_) | Change::Unchanged => (),
        }
        let progress = |requirement: Requirement| preparing(run, format_args!("guest {LIMA_INSTANCE}, {} of {}: {}", requirement.step, requirement.total, requirement.description));
        plan.apply(progress).await
    }

    pub(super) async fn effects(&self, project: &Project, request: &zirbana::local::Docker) -> Result<Vec<Effect>, DeploymentError> {
        let release = self.home.path(Location::LimaRelease);
        let (installed, capabilities, others) = tokio::join!(Lima::is_installed(&release), self.lima.capabilities(), self.requests(Some(project)));
        let (is_installed, others) = (installed?, others?);
        let requests = || iter::chain([request], others.iter().map(|(_, other)| other));
        let (change, shared) = match capabilities {
            Err(LimaError::NotInstalled { .. }) if !is_installed => {
                let is_absent = !fs_err::exists(self.lima.directory(LIMA_INSTANCE).await?)?;
                (is_absent.then(|| Change::Create(Map::new())), Vec::new())
            }
            Err(unread) => return Err(unread.into()),
            Ok(Capabilities { allocation: default, .. }) => {
                let size = largest(requests(), default);
                let own = largest([request], default);
                let shared = others.iter().flat_map(|(folder, other)| {
                    let other = largest([other], default);
                    let cpus = (other.cpus == size.cpus && own.cpus != size.cpus).then(|| format!("{} CPUs", size.cpus));
                    let memory = (other.memory == size.memory && own.memory != size.memory).then(|| format!("{} of memory", ByteSize(size.memory.get())));
                    [cpus, memory].into_iter().flatten().map(move |share| format!("{share} for `{}`", folder.display()))
                });
                match self.restart_unless_docker_answers(self.lima.plan(LIMA_INSTANCE, Ready::within().into(), &template(size)).await?).await.change {
                    change @ Change::Create(_) => (Some(change), Vec::new()),
                    change => (Some(change), shared.collect()),
                }
            }
        };
        let interrupted = match &change {
            Some(change) => self.interrupted(change).await,
            None => Vec::new(),
        };
        let agent = self.home.services().plan(&service_name("lima"), &self.agents(requests())?).await?;
        Ok(local::guest(!is_installed, change.as_ref(), &interrupted, &shared).into_iter().chain(local::supervised("daemon", &agent)).collect())
    }

    pub(super) async fn converge(&self, run: &Run, request: Option<(&Project, &zirbana::local::Docker)>) -> Result<(), DeploymentError> {
        preparing(run, format_args!("guest {LIMA_INSTANCE}"));
        self.home.services().recover(&service_name("lima"), |_| true, run.parallel).await?;
        Lima::install(&self.home.path(Location::LimaRelease)).await?;
        let configured = match request {
            Some(_) => None,
            None => self.lima.resume(LIMA_INSTANCE, Ready::within().into()).await?,
        };
        match configured {
            Some(plan) => Ok(self.apply(run, plan).await?),
            None => {
                let (project, request) = request.unzip();
                let others = self.requests(project).await?;
                let requests = || others.iter().map(|(_, other)| other).chain(request);
                let size = largest(requests(), self.lima.capabilities().await?.allocation);
                let plan = self.lima.plan(LIMA_INSTANCE, Ready::within().into(), &template(size)).await?;
                self.apply(run, plan).await?;
                let agents = self.agents(requests())?;
                Ok(self.home.services().reconcile(&service_name("lima"), &agents, |_| true, run.parallel).await?)
            }
        }
    }

    // --- [LOGIN]

    fn agents<'checkout>(&self, requests: impl IntoIterator<Item = &'checkout zirbana::local::Docker>) -> Result<Vec<Service>, DeploymentError> {
        let (command, lock) = (self.lima.start_command(LIMA_INSTANCE), self.home.path(Location::DockerLock));
        let start = command.as_std();
        let text = |word: &OsStr| word.to_str().map(str::to_owned).ok_or_else(|| DeploymentError::from(io::Error::from(ErrorKind::InvalidFilename)));
        let agent = requests.into_iter().find_map(|docker| docker.start).map(|DockerStart::Login| {
            Ok(Service {
                id: ServiceId::new(service_name("lima"), Scope::User),
                program: "/usr/bin/lockf".to_owned(),
                arguments: iter::chain([OsStr::new("-k"), lock.as_os_str(), start.get_program()], start.get_args()).map(text).collect::<Result<_, _>>()?,
                environment: start.get_envs().map(|(key, value)| Ok((text(key)?, text(value.unwrap_or_default())?))).collect::<Result<_, DeploymentError>>()?,
                trigger: Trigger::Continuous { restart: Restart::OnFailure, .. },
                ..
            })
        });
        agent.into_iter().collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn largest<'checkout>(requests: impl IntoIterator<Item = &'checkout zirbana::local::Docker>, default: Allocation) -> Allocation {
    let sizes = requests.into_iter().map(|request| Allocation { cpus: request.cpus.unwrap_or(default.cpus), memory: request.memory.map_or(default.memory, |Size(bytes)| bytes) });
    sizes.reduce(|left, right| Allocation { cpus: left.cpus.max(right.cpus), memory: left.memory.max(right.memory) }).unwrap_or(default)
}

fn template(Allocation { cpus, memory }: Allocation) -> Template {
    Template { cpus: Some(cpus), memory: Some(memory), ..Template::docker("template:_images/debian-13", RELEASE, &INSTALLER, GUEST_SOCKET) }
}
