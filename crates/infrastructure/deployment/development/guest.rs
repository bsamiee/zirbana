use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use backon::{ExponentialBuilder, Retryable};
use bollard::query_parameters::ListContainersOptions;
use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use semver::Version;
use sha2::{Digest, Sha256};
use zirbana::app::process::Ready;
use zirbana::local::DockerStart;
use zirbana::quantities::Size;
use zirbana_docker::client::hosts::{SYSTEM_SOCKET, configured, desktop, rootless};
use zirbana_docker::containers::names;
use zirbana_docker::networks::HOST_ALIAS;
use zirbana_docker::{ConnectionError, Daemon, Docker, DockerError, Host, Label, Project};
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_lima::configuration::{DEFAULT_CPUS, DEFAULT_MEMORY, Image, Provision, SocketForward};
use zirbana_lima::{Change, Configuration, Instance, Lima, LimaError};
use zirbana_machine::commands::Privilege;
use zirbana_machine::docker::{self, GROUP, INSTALLER, Installation, Membership, RELEASE, prepare};
use zirbana_machine::{Machine, MachineError};
use zirbana_placement::resources::Os;
use zirbana_service_manager::plan::Plan;
use zirbana_service_manager::supervision::{Restart, Scope};
use zirbana_service_manager::{Manager, Service, ServiceId};

use super::checkouts;
use crate::DeploymentError;
use crate::errors::both;
use crate::host::SYSTEM;
use crate::host::paths::{Directory, EngineHome, LIMA_INSTANCE, Location};
use crate::machines::daemons::{manager, service_name};
use crate::ownership::labelled;
use crate::report::local::{self, Effect};

// --- [VALUES] --------------------------------------------------------------------------

const SOCKET: &str = "sock/docker.sock";

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Guest<'run> {
    pub(super) asked: zirbana::local::Docker,
    home: PathBuf,
    path: &'run OsStr,
    project: &'run Project,
}

impl<'run> Guest<'run> {
    pub(super) async fn managed(asked: zirbana::local::Docker, client: &'run crate::host::Host, project: &'run Project) -> Result<Option<Self>, DeploymentError> {
        match SYSTEM {
            Os::Macos if matches!(endpoint(EngineHome::User(&client.home))?, Some(Host::VirtualMachine(_))) =>
                Ok(Some(Self { asked, home: fs_err::tokio::canonicalize(&client.home).await?, path: &client.path, project })),
            Os::Macos | Os::Linux => Ok(None),
        }
    }

    fn lima(&self, path: &OsStr) -> Result<Lima, LimaError> {
        let home = EngineHome::User(&self.home);
        Lima::new(home.path(Location::Limactl), home.path(Location::Directory(Directory::Lima)), path)
    }

    // --- [CHECKOUTS]

    async fn shared(&self) -> Result<(zirbana::local::Docker, Vec<(PathBuf, zirbana::local::Docker)>), DeploymentError> {
        let (records, unread) = checkouts::Records::read(EngineHome::User(&self.home)).await?;
        let remaining = records.projects.into_iter().filter(|(project, _)| *project != self.project.name).filter_map(|(_, held)| held.guest.map(|request| (held, request)));
        let active = remaining.map(async |(held, request)| Ok::<_, DeploymentError>((!held.is_gone().await?).then(|| (PathBuf::from(held.folder), request))));
        let (others, missing): (Vec<_>, Vec<_>) = join_all(active).await.into_iter().filter_map(Result::transpose).partition_result();
        DeploymentError::all(unread.into_iter().chain(missing))?;
        let requests = others.iter().map(|(_, request)| request);
        let mixed_cpus = requests.clone().any(|held| held.cpus.is_some() != self.asked.cpus.is_some());
        let mixed_memory = requests.clone().any(|held| held.memory.is_some() != self.asked.memory.is_some());
        let observe = (mixed_cpus || mixed_memory).then(|| zirbana_machine::facts::Host::observe(&Machine::Local));
        let (cpus, memory) = OptionFuture::from(observe).await.transpose()?.map(|host| (host.cpus.0, host.memory.0)).unzip();
        let unavailable = |source: Arc<MachineError>| DeploymentError::foreign(source.as_ref().into(), source);
        let (cpus, memory) = both(cpus.filter(|_| mixed_cpus).transpose().map_err(unavailable), memory.filter(|_| mixed_memory).transpose().map_err(unavailable))?;
        Ok((largest(iter::once(&self.asked).chain(requests), cpus.map_or_default(NonZero::get), memory.map_or_default(|memory| memory.total.get())), others))
    }

    // --- [LIFECYCLE]

    pub(super) async fn effects(&self) -> Result<Vec<Effect>, DeploymentError> {
        let (settings, others) = self.shared().await?;
        let changing = async {
            let home = EngineHome::User(&self.home).path(Location::LimaRelease);
            let lima = self.lima(self.path)?;
            let (installed, observed) = tokio::join!(Lima::is_installed(&home), instance(&lima));
            let installed = installed?;
            let change = match observed {
                Err(LimaError::NotInstalled { .. }) if !installed => None,
                Ok(None) => Some(Change::Create),
                Ok(Some(held)) => Some(provisioned(&settings, Some(&held)).await?.change(Some(&held))),
                Err(unread) => return Err(unread.into()),
            };
            let stopped = self.stopped(change.as_ref()).await?;
            let shared = others
                .iter()
                .flat_map(|(folder, request)| {
                    let cpus =
                        (request.cpus == settings.cpus && settings.cpus != self.asked.cpus).then(|| settings.cpus.map_or_else(|| "default CPU count".to_owned(), |count| format!("{count} CPUs")));
                    let memory = (request.memory == settings.memory && settings.memory != self.asked.memory)
                        .then(|| settings.memory.map_or_else(|| "default memory".to_owned(), |Size(size)| format!("{} of memory", bytesize::ByteSize(size.get()))));
                    [cpus, memory].into_iter().flatten().map(move |size| format!("{size} for `{}`", folder.display()))
                })
                .collect::<Vec<_>>();
            Ok::<_, DeploymentError>(local::guest(!installed, change.as_ref(), &stopped, &shared))
        };
        let (changing, agent) = tokio::join!(changing, self.login(settings.start));
        let (changing, agent) = both(changing, agent)?;
        Ok(changing.into_iter().chain(local::supervised("daemon", &agent)).collect())
    }

    pub(super) async fn converge(&self, bound: NonZero<usize>) -> Result<(), DeploymentError> {
        let (home, services) = (EngineHome::User(&self.home), manager(Machine::Local, &self.home));
        let _starting = Lock::acquire_async(home.path(Location::GuestLock), Access::Exclusive).await?;
        services.recover(&service_name("lima"), bound).await?;
        let (settings, _) = self.shared().await?;
        Lima::install(&home.path(Location::LimaRelease)).await?;
        let lima = self.lima(self.path)?;
        let held = instance(&lima).await?;
        let configuration = provisioned(&settings, held.as_ref()).await?;
        let change = configuration.change(held.as_ref());
        match self.stopped(Some(&change)).await {
            Ok(stopped) if stopped.is_empty() => (),
            Ok(stopped) => tracing::warn!(containers = stopped.join(", "), "the Linux guest restarts, which stops its containers"),
            Err(unread) => tracing::warn!(error = %Report::new(unread), "the Linux guest restarts, which stops its containers, and they could not be listed"),
        }
        lima.apply(LIMA_INSTANCE, &configuration, &change).await?;
        Ok(services.apply(&self.login(settings.start).await?, bound).await?)
    }

    async fn stopped(&self, change: Option<&Change>) -> Result<Vec<String>, DockerError> {
        let Some(Change::Restart(_)) = change else { return Ok(Vec::new()) };
        let listed = match virtual_machine(EngineHome::User(&self.home)).answer().await {
            Err(refused) if refused.is_stopped() => Vec::new(),
            reached => reached?.with_request_timeout(Ready::within().into()).api().list_containers(None::<ListContainersOptions>).await?,
        };
        let named = listed.iter().flat_map(|held| {
            let folder = labelled(held.labels.as_ref(), Label::Folder);
            names(held).map(move |name| folder.map_or_else(|| name.to_owned(), |folder| format!("{name} of {folder}")))
        });
        Ok(named.collect())
    }

    // --- [LOGIN]

    async fn login(&self, start: Option<DockerStart>) -> Result<Plan, DeploymentError> {
        let (home, services, name) = (EngineHome::User(&self.home), manager(Machine::Local, &self.home), service_name("lima"));
        let wanted = start.map(|DockerStart::Login| self.agent(home, &name)).transpose()?;
        let observed = services.observe(&name, &[]).await?;
        Ok(services.plan(&name, wanted.as_slice(), &observed)?)
    }

    fn agent(&self, home: EngineHome<'_>, name: &str) -> Result<Service, DeploymentError> {
        let lima = self.lima(OsStr::new(Manager::Launchd.default_path()))?;
        let (command, lock) = (lima.command(&Lima::start_arguments(LIMA_INSTANCE)), home.path(Location::GuestLock));
        let runner = command.as_std();
        let text = |path: &OsStr| path.to_str().map(str::to_owned).ok_or_else(|| DeploymentError::from(io::Error::from(ErrorKind::InvalidFilename)));
        Ok(Service {
            id: ServiceId::new(name.to_owned(), Scope::User),
            program: "/usr/bin/lockf".to_owned(),
            arguments: iter::chain([OsStr::new("-k"), lock.as_os_str(), runner.get_program()], runner.get_args()).map(text).collect::<Result<_, _>>()?,
            environment: runner.get_envs().map(|(key, value)| Ok((text(key)?, text(value.unwrap_or_default())?))).collect::<Result<_, DeploymentError>>()?,
            restart: Restart::OnFailure,
            ..
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENDPOINT]

fn canonical(path: PathBuf) -> Arc<Path> { fs_err::canonicalize(&path).unwrap_or(path).into() }

fn virtual_machine(home: EngineHome<'_>) -> Host { Host::VirtualMachine(canonical(home.path(Location::Guest).join(SOCKET))) }

fn endpoint(home: EngineHome<'_>) -> Result<Option<Host>, DockerError> {
    let selected = match (configured()?, SYSTEM, home) {
        (Some(socket), ..) => Some(socket),
        (None, Os::Macos, EngineHome::User(path)) if !fs_err::exists(home.path(Location::Guest))? => desktop(path)?,
        (None, Os::Linux, EngineHome::User(_)) => rootless()?,
        (None, ..) => None,
    };
    Ok(match (selected, SYSTEM) {
        (Some(socket), _) => Some(Host::Socket(canonical(socket))),
        (None, Os::Macos) => Some(virtual_machine(home)),
        (None, Os::Linux) => None,
    })
}

fn system() -> Host { Host::Socket(canonical(PathBuf::from(SYSTEM_SOCKET))) }

pub fn host(home: EngineHome<'_>) -> Result<Host, DockerError> { Ok(endpoint(home)?.unwrap_or_else(system)) }

pub async fn connect(home: EngineHome<'_>) -> Result<Docker, DockerError> { host(home)?.answer().await }

pub(crate) async fn observe(home: EngineHome<'_>) -> Result<(Option<(Docker, Daemon)>, Vec<docker::Change>), DeploymentError> {
    match reached(home).await? {
        Ok(docker) => Ok((Some(observed(docker).await?), Vec::new())),
        Err((refused, installation)) if refused.is_stopped() || installation.as_ref().is_some_and(|held| held.membership == Membership::Absent) =>
            Ok((None, installation.map_or_default(|held| steps(&held).1))),
        Err((refused, _)) => Err(refused.into()),
    }
}

pub(crate) async fn reached(home: EngineHome<'_>) -> Result<Result<Docker, (DockerError, Option<Installation>)>, DeploymentError> { reach(endpoint(home)?).await }

async fn reach(selected: Option<Host>) -> Result<Result<Docker, (DockerError, Option<Installation>)>, DeploymentError> {
    let is_system = selected.is_none();
    let refused = match selected.unwrap_or_else(system).answer().await {
        Ok(docker) => return Ok(Ok(docker)),
        Err(refused) => refused,
    };
    let kind = match &refused {
        DockerError::Unreachable(ConnectionError::Socket { source, .. }) if refused.is_stopped() || source.kind() == ErrorKind::PermissionDenied => source.kind(),
        _ => return Err(refused.into()),
    };
    let installation = OptionFuture::from(is_system.then(|| Installation::observe(&Machine::Local, GROUP))).await.transpose()?;
    match &installation {
        Some(Installation { membership: Membership::NextLogin, .. }) if kind == ErrorKind::PermissionDenied => Err(DeploymentError::Regroup),
        _ => Ok(Err((refused, installation))),
    }
}

async fn observed(docker: Docker) -> Result<(Docker, Daemon), DockerError> {
    let daemon = docker.clone().with_request_timeout(Ready::within().into()).daemon().await?;
    Ok((docker, daemon))
}

pub(crate) async fn docker(home: EngineHome<'_>) -> Result<(Docker, Daemon), DeploymentError> {
    let is_booting = |failure: &DockerError| matches!(failure, DockerError::Unreachable { .. } | DockerError::Engine(_));
    Ok(match endpoint(home)? {
        Some(guest @ Host::VirtualMachine(_)) => (async || observed(guest.clone().answer().await?).await).retry(waits()).when(is_booting).await?,
        Some(selected) => observed(selected.answer().await?).await?,
        None => observed(Box::pin(installed()).await?).await?,
    })
}

async fn installed() -> Result<Docker, DeploymentError> {
    let installing = async {
        let (refused, installation) = match reach(None).await? {
            Ok(docker) => return Ok(docker),
            Err(missing) => missing,
        };
        let installation = installation.ok_or(refused)?;
        let (release, changes) = steps(&installation);
        prepare(&mut Machine::Local, &changes, &release, GROUP, &EngineHome::System.path(Location::DockerReceipt), Duration::from_mins(2)).await?;
        reach(None).await?.map_err(|(unreached, _)| unreached.into())
    };
    match reach(None).await? {
        Ok(docker) => Ok(docker),
        Err(_) => Box::pin(Machine::Local.while_locked(&EngineHome::System.path(Location::InstallLock), Privilege::Root, installing, DeploymentError::from)).await,
    }
}

fn steps(installation: &Installation) -> (Version, Vec<docker::Change>) {
    let release = installation.release.clone().unwrap_or(RELEASE);
    let changes = installation.changes(&release);
    (release, changes)
}

fn waits() -> ExponentialBuilder {
    ExponentialBuilder::default().with_min_delay(Duration::from_millis(100)).with_max_delay(Duration::from_secs(1)).without_max_times().with_total_delay(Some(Ready::within().into()))
}

// --- [VIRTUAL_MACHINE]

#[must_use]
pub fn largest<'checkout>(asked: impl IntoIterator<Item = &'checkout zirbana::local::Docker>, host_cpus: u32, host_memory: u64) -> zirbana::local::Docker {
    fn most<T: Copy + Ord>(left: Option<T>, right: Option<T>, default: Option<T>) -> Option<T> { core::cmp::max_by_key(left, right, |size| (size.or(default), size.is_none())) }
    let cpus = DEFAULT_CPUS.and_then(|cap| NonZero::new(cap.get().min(u16::try_from(host_cpus).unwrap_or(u16::MAX))));
    let memory = DEFAULT_MEMORY.and_then(|cap| NonZero::new(cap.get().min(host_memory / 2))).map(Size);
    asked
        .into_iter()
        .copied()
        .reduce(|left, right| zirbana::local::Docker { cpus: most(left.cpus, right.cpus, cpus), memory: most(left.memory, right.memory, memory), start: left.start.or(right.start) })
        .unwrap_or_default()
}

#[must_use]
pub fn configuration(settings: &zirbana::local::Docker) -> Configuration {
    let zirbana::local::Docker { cpus, memory, start: _ } = *settings;
    Configuration {
        images: Image::debian_13(),
        cpus,
        memory: memory.map(|Size(bytes)| bytes),
        disk: None,
        parameters: BTreeMap::from([("release".to_owned(), RELEASE.to_string())]),
        provision: Vec::new(),
        hosts: BTreeMap::from([(HOST_ALIAS.to_owned(), "host.lima.internal".to_owned())]),
        forwards: vec![SocketForward { guest: SYSTEM_SOCKET.to_owned(), host: format!("{{{{.Dir}}}}/{SOCKET}") }],
    }
}

#[must_use]
pub fn provision(installer: String) -> Vec<Provision> {
    const INSTALL: &str = "/usr/local/lib/zirbana/install.sh";
    let update = format!(
        "#!/bin/sh\nset -eu\n\
         case \"$(command -v resolvectl || true)\" in\n\
         '') ;;\n\
         *) resolved=/etc/systemd/resolved.conf.d/10-lima-disable-llmnr.conf\n\
         content='[Resolve]\nLLMNR=no'\n\
         case \"$(cat \"$resolved\" 2>/dev/null || true)\" in\n\
         \"$content\") ;;\n\
         *) mkdir -p \"${{resolved%/*}}\" && printf '%s\\n' \"$content\" >\"$resolved\" && systemctl try-restart systemd-resolved.service ;;\n\
         esac ;;\n\
         esac\n\
         export DEBIAN_FRONTEND=noninteractive\n\
         held() {{ dpkg-query -W -f '${{db:Status-Status}} ${{Version}}' docker-ce 2>/dev/null || true; }}\n\
         version=5:\"$PARAM_release\"-\n\
         case \"$(held)\" in \"installed $version\"*) exit 0 ;; esac\n\
         dpkg --configure -a\n\
         case \"$(held)\" in\n\
         \"installed $version\"*) ;;\n\
         installed*) apt-get update && exec apt-get install --yes --allow-downgrades \"docker-ce=$version*\" \"docker-ce-cli=$version*\" ;;\n\
         *) exec sh {INSTALL} --version \"$PARAM_release\" ;;\n\
         esac\n"
    );
    vec![Provision::Data { path: INSTALL.to_owned(), content: installer, permissions: "755".to_owned() }, Provision::System { script: update }, Provision::Yq {
        path: "/etc/systemd/system/docker.socket.d/override.conf".to_owned(),
        format: "ini".to_owned(),
        expression: ".Socket.SocketUser=\"{{.User}}\"".to_owned(),
    }]
}

async fn instance(lima: &Lima) -> Result<Option<Instance>, LimaError> { (|| lima.instance(LIMA_INSTANCE)).retry(waits()).when(|failure| matches!(failure, LimaError::Busy { .. })).await }

async fn provisioned(settings: &zirbana::local::Docker, held: Option<&Instance>) -> Result<Configuration, LimaError> {
    let steps = held.and_then(|held| held.template.get("provision")?.as_array()).into_iter().flatten();
    let kept = steps.filter_map(|step| step.get("content")?.as_str()).find(|content| Sha256::digest(content.as_bytes()).0 == INSTALLER.sha256);
    let installer = match kept {
        Some(content) => content.to_owned(),
        None => String::from_utf8_lossy_owned(INSTALLER.read().await?),
    };
    Ok(Configuration { provision: provision(installer), ..configuration(settings) })
}
