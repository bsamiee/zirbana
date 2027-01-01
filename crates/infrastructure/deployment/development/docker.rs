use core::fmt::Display;
use core::iter;
use core::time::Duration;
use std::collections::BTreeSet;
use std::error::Report;
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::path::PathBuf;
use std::sync::Arc;

use bollard::query_parameters::ListContainersOptions;
use bytesize::ByteSize;
use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use secrecy::SecretString;
use semver::Version;
use serde_json::Map;
use zirbana::app::process::Lifecycle;
use zirbana::local::DockerStart;
use zirbana::quantities::Size;
use zirbana_docker::containers::names;
use zirbana_docker::installation::{INSTALLER, Installation, Membership, RELEASE};
use zirbana_docker::registries::Configuration;
use zirbana_docker::{Daemon, Docker, DockerError, Host, Label, Project};
use zirbana_lima::{Allocation, Capabilities, Change, Lima, LimaError, Login, Plan, Requirement, Template};
use zirbana_machine::{Machine, Privilege};
use zirbana_provisioning::graph::Reason;
use zirbana_service_manager::supervision::{Manager, Restart, Scope};
use zirbana_service_manager::{Service, ServiceId, Trigger};
use zirbana_ssh::authentication::private_key;
use zirbana_ssh::host_keys::HostKeys;
use zirbana_ssh::{Client, ClientConfig};

use super::graph::here;
use crate::host::Run;
use crate::host::docker::{GUEST_SOCKET, LocalEngine, Provider, identified, is_forbidden};
use crate::host::ownership::labelled;
use crate::host::paths::{EngineHome, LIMA_INSTANCE, Location};
use crate::host::progress::{Phase, Progress};
use crate::machines::daemons::service_name;
use crate::operator::Context;
use crate::plan::report::local::{self, Effect};
use crate::state::checkouts::{Checkout, Records};
use crate::state::work::sessions::HostAction;
use crate::state::work::steps::StepKind;
use crate::{DeploymentError, Regroup};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REMEDIES]

enum Remedy<'home> {
    Guest(Guest<'home>),
    Program(Provider, &'static [&'static str]),
    Installation(Installation, Version),
    Registries { registry: Arc<zirbana_registry::Client>, hosts: BTreeSet<String>, action: HostAction, machine: Machine, configuration: Configuration },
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

// --- [GUEST]

struct Guest<'home> {
    home: EngineHome<'home>,
    host: Host,
    lima: Lima,
}

impl<'home> Guest<'home> {
    fn new(engine: &LocalEngine<'home>) -> Self {
        let home = engine.home;
        let lima = Lima { program: home.path(Location::Limactl), home: Some(home.path(Location::Lima)), search_path: Some(Manager::Launchd.default_path().into()) };
        Self { home, host: engine.host(), lima }
    }

    async fn machine(&self) -> Result<Machine, DeploymentError> {
        let Login { address, port, user, identity, known_hosts } = self.lima.login(LIMA_INSTANCE).await?;
        let key = private_key(&SecretString::from(fs_err::tokio::read_to_string(identity).await?), None)?;
        let trust = HostKeys::read([known_hosts], address.as_str().into(), port).await?;
        Ok(Client::open(ClientConfig { host: address.into(), port, user: user.into(), auth: key.into(), trust, .. }).await?.into())
    }

    async fn effects(&self, project: &Project, request: &zirbana::local::Docker) -> Result<Vec<Effect>, DeploymentError> {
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
                let planned = self.lima.plan(LIMA_INSTANCE, Lifecycle::START_TIMEOUT.into(), &template(size)).await?;
                (Some(self.restart_unless_docker_answers(planned).await.change), shared.collect())
            }
        };
        let interrupted = self.interrupted(change.as_ref()).await.unwrap_or_default();
        let agent = self.home.services().group(&service_name("lima")).plan(&self.agents(requests())?).await?;
        Ok(local::guest(!is_installed, change.as_ref(), &interrupted, &shared).into_iter().chain(local::supervised("daemon", &agent)).collect())
    }

    async fn converge(&self, run: &Run, request: Option<(&Project, &zirbana::local::Docker)>) -> Result<(), DeploymentError> {
        preparing(run, format_args!("guest {LIMA_INSTANCE}"));
        self.home.services().group(&service_name("lima")).recover().await?;
        Lima::install(&self.home.path(Location::LimaRelease)).await?;
        if request.is_none()
            && let Some(plan) = self.lima.resume(LIMA_INSTANCE, Lifecycle::START_TIMEOUT.into()).await?
        {
            return Ok(self.apply(run, plan).await?);
        }
        let (project, request) = request.unzip();
        let others = self.requests(project).await?;
        let requests = || others.iter().map(|(_, other)| other).chain(request);
        let size = largest(requests(), self.lima.capabilities().await?.allocation);
        let plan = self.lima.plan(LIMA_INSTANCE, Lifecycle::START_TIMEOUT.into(), &template(size)).await?;
        self.apply(run, plan).await?;
        let agents = self.agents(requests())?;
        Ok(self.home.services().group(&service_name("lima")).reconcile(&agents).await?)
    }

    async fn restart_unless_docker_answers<'lima>(&self, plan: Plan<'lima>) -> Plan<'lima> {
        match &plan.change {
            Change::Unchanged if self.host.clone().answer(Lifecycle::START_TIMEOUT.into()).await.is_err() => plan.with_restart(),
            Change::Create(_) | Change::Start(_) | Change::Restart(_) | Change::Unchanged => plan,
        }
    }

    async fn apply(&self, run: &Run, plan: Plan<'_>) -> Result<(), LimaError> {
        let plan = self.restart_unless_docker_answers(plan).await;
        if let Some(containers) = self.interrupted(Some(&plan.change)).await {
            tracing::warn!(containers = containers.join(", "), "the Linux guest restarts, which stops its containers");
        }
        let progress = |requirement: Requirement| preparing(run, format_args!("guest {LIMA_INSTANCE}, {} of {}: {}", requirement.step, requirement.total, requirement.description));
        plan.apply(progress).await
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

    async fn interrupted(&self, change: Option<&Change>) -> Option<Vec<String>> {
        let Some(Change::Restart(_)) = change else { return None };
        let listing = async {
            match self.host.clone().answer(Duration::ZERO).await {
                Err(refused) if refused.is_stopped() => Ok(Vec::new()),
                answer => Ok::<_, DockerError>(answer?.with_request_timeout(Lifecycle::START_TIMEOUT.into()).api().list_containers(None::<ListContainersOptions>).await?),
            }
        };
        let listed = listing.await.unwrap_or_else(|unread| {
            tracing::warn!(error = %Report::new(unread), "the containers of the Linux guest could not be listed");
            Vec::new()
        });
        let described = listed.iter().flat_map(|container| {
            let folder = labelled(container.labels.as_ref(), Label::Folder);
            names(container).map(move |name| folder.map_or_else(|| name.to_owned(), |folder| format!("{name} of {folder}")))
        });
        Some(described.collect())
    }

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

impl<'home> LocalEngine<'home> {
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
            Ok::<_, DeploymentError>(identified(self.reached(self.host().answer(Lifecycle::START_TIMEOUT.into()).await).await?).await?)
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

    async fn examine(&self, declared: Option<&Context<'_>>) -> Result<(Option<Docker>, Option<Remedy<'home>>), DeploymentError> {
        let remedy = match (self.provider, self.host().answer(Duration::ZERO).await) {
            (Provider::Guest, Ok(docker)) if declared.is_some() => return Ok((Some(docker), Some(Remedy::Guest(Guest::new(self))))),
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
            (Provider::Guest, Err(_)) => Remedy::Guest(Guest::new(self)),
            (Provider::Desktop, Err(_)) => Remedy::Program(self.provider, &["docker", "desktop", "start"]),
            (Provider::Rootless, Err(_)) => Remedy::Program(self.provider, &["systemctl", "--user", "start", "docker.service"]),
            (Provider::Other, Err(refused)) => Remedy::Unknown(refused),
        };
        Ok((None, Some(remedy)))
    }

    async fn while_locked<T>(&self, changing: impl Future<Output = Result<T, DeploymentError>>) -> Result<T, DeploymentError> {
        let (lock, privilege) = match self.provider {
            Provider::System => (EngineHome::System.path(Location::InstallLock), Privilege::Root),
            Provider::Guest | Provider::Desktop | Provider::Rootless | Provider::Other => (self.home.path(Location::DockerLock), Privilege::User),
        };
        Box::pin(Machine::LOCAL.with_privilege(privilege).while_locked(&lock, changing)).await?
    }

    async fn missing_registries(&self, context: &Context<'_>) -> Result<Option<Remedy<'home>>, DeploymentError> {
        let registry = context.registry()?;
        if registry.connections.is_empty() {
            return Ok(None);
        }
        let (machine, configuration) = match self.provider {
            Provider::Guest => (Guest::new(self).machine().await?.root(), Configuration::System),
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

pub fn largest<'checkout>(requests: impl IntoIterator<Item = &'checkout zirbana::local::Docker>, default: Allocation) -> Allocation {
    let sizes = requests.into_iter().map(|request| Allocation { cpus: request.cpus.unwrap_or(default.cpus), memory: request.memory.map_or(default.memory, |Size(bytes)| bytes) });
    sizes.reduce(|left, right| Allocation { cpus: left.cpus.max(right.cpus), memory: left.memory.max(right.memory) }).unwrap_or(default)
}

fn template(Allocation { cpus, memory }: Allocation) -> Template {
    Template { cpus: Some(cpus), memory: Some(memory), ..Template::docker("template:_images/debian-13", RELEASE, &INSTALLER, GUEST_SOCKET) }
}
