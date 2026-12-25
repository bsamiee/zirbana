use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::path::PathBuf;

use backon::{ExponentialBuilder, Retryable};
use bollard::query_parameters::ListContainersOptions;
use futures::future::{OptionFuture, join_all};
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
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_machine::docker::{self, GROUP, INSTALLER, Installation, Membership, RELEASE, prepare};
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

#[derive(Debug, Default)]
pub struct Needed {
    pub needs_tools: bool,
    pub change: Option<Change>,
}

pub(super) struct Guest<'run> {
    pub(super) asked: zirbana::local::Docker,
    home: PathBuf,
    path: &'run OsStr,
    project: &'run Project,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENDPOINT]

fn endpoint(home: EngineHome<'_>) -> Result<Option<PathBuf>, DockerError> {
    match (configured()?, SYSTEM, home) {
        (Some(socket), ..) => Ok(Some(socket)),
        (None, Os::Macos, EngineHome::User(path)) if !fs_err::exists(home.path(Location::Guest))? => desktop(path),
        (None, Os::Linux, EngineHome::User(_)) => rootless(),
        (None, ..) => Ok(None),
    }
}

pub fn host(home: EngineHome<'_>) -> Result<Host, DockerError> {
    Ok(match (endpoint(home)?, SYSTEM) {
        (Some(socket), _) => Host::socket(&socket),
        (None, Os::Linux) => Host::socket(SYSTEM_SOCKET.as_ref()),
        (None, Os::Macos) => Host::VirtualMachine(home.path(Location::Guest).join(SOCKET).into()),
    })
}

pub async fn connect(home: EngineHome<'_>) -> Result<Docker, DockerError> { host(home)?.answer().await }

pub(crate) async fn observe(home: EngineHome<'_>) -> Result<(Option<(Docker, Daemon)>, Vec<docker::Change>), DeploymentError> {
    match reached(home).await? {
        Ok(docker) => Ok((Some(observed(docker).await?), Vec::new())),
        Err((refused, installation)) if refused.is_stopped() || installation.as_ref().is_some_and(|held| held.membership == Membership::Absent) =>
            Ok((None, installation.map_or_default(|held| steps(&held).1))),
        Err((refused, _)) => Err(refused.into()),
    }
}

pub(crate) async fn reached(home: EngineHome<'_>) -> Result<Result<Docker, (DockerError, Option<Installation>)>, DeploymentError> {
    let is_denied = |failure: &DockerError| matches!(failure, DockerError::Unreachable(ConnectionError::Socket { source, .. }) if source.kind() == ErrorKind::PermissionDenied);
    let refused = match connect(home).await {
        Err(refused) if refused.is_stopped() || is_denied(&refused) => refused,
        answered => return Ok(Ok(answered?)),
    };
    let is_system = SYSTEM == Os::Linux && endpoint(home)?.is_none();
    let installation = OptionFuture::from(is_system.then(|| Installation::observe(&Machine::Local, GROUP))).await.transpose()?;
    match &installation {
        Some(Installation { membership: Membership::NextLogin, .. }) if is_denied(&refused) => Err(DeploymentError::Regroup),
        _ => Ok(Err((refused, installation))),
    }
}

async fn observed(docker: Docker) -> Result<(Docker, Daemon), DockerError> {
    let daemon = docker.clone().with_request_timeout(Ready::within().into()).daemon().await?;
    Ok((docker, daemon))
}

pub(crate) async fn docker(home: EngineHome<'_>) -> Result<(Docker, Daemon), DeploymentError> {
    let reach = async || observed(connect(home).await?).await;
    let is_booting = |failure: &DockerError| matches!(failure, DockerError::Unreachable { .. } | DockerError::Engine(_));
    Ok(match (endpoint(home)?, SYSTEM) {
        (Some(_), _) => reach().await?,
        (None, Os::Macos) => reach.retry(waits()).when(is_booting).await?,
        (None, Os::Linux) => observed(Box::pin(installed(home)).await?).await?,
    })
}

async fn installed(home: EngineHome<'_>) -> Result<Docker, DeploymentError> {
    let installing = async {
        let (refused, installation) = match reached(home).await? {
            Ok(docker) => return Ok(docker),
            Err(missing) => missing,
        };
        let installation = installation.ok_or(refused)?;
        let (release, changes) = steps(&installation);
        prepare(&mut Machine::Local, &changes, &release, GROUP, &EngineHome::System.path(Location::DockerReceipt), Duration::from_mins(2)).await?;
        reached(home).await?.map_err(|(unreached, _)| unreached.into())
    };
    match reached(home).await? {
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
pub fn largest(asked: &[zirbana::local::Docker]) -> zirbana::local::Docker {
    fn most<T: Copy + Ord>(asked: impl Iterator<Item = Option<T>>, default: Option<T>) -> Option<T> { asked.max_by_key(|size| (size.or(default), size.is_none())).flatten() }
    zirbana::local::Docker {
        cpus: most(asked.iter().map(|held| held.cpus), DEFAULT_CPUS),
        memory: most(asked.iter().map(|held| held.memory), DEFAULT_MEMORY.map(Size)),
        start: asked.iter().find_map(|held| held.start),
    }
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

async fn provisioned(settings: &zirbana::local::Docker, held: Option<&Instance>) -> Result<Configuration, LimaError> {
    let steps = held.and_then(|held| held.template.get("provision")?.as_array()).into_iter().flatten();
    let kept = steps.filter_map(|step| step.get("content")?.as_str()).find(|content| Sha256::digest(content.as_bytes()).0 == INSTALLER.sha256);
    let installer = match kept {
        Some(content) => content.to_owned(),
        None => String::from_utf8_lossy_owned(INSTALLER.read().await?),
    };
    Ok(Configuration { provision: provision(installer), ..configuration(settings) })
}

impl<'run> Guest<'run> {
    pub(super) async fn managed(asked: zirbana::local::Docker, client: &'run crate::host::Host, project: &'run Project) -> Result<Option<Self>, DeploymentError> {
        if SYSTEM != Os::Macos || endpoint(EngineHome::User(&client.home))?.is_some() {
            return Ok(None);
        }
        Ok(Some(Self { asked, home: fs_err::tokio::canonicalize(&client.home).await?, path: &client.path, project }))
    }

    fn lima(&self, path: &OsStr) -> Result<Lima, LimaError> {
        let home = EngineHome::User(&self.home);
        Lima::new(home.path(Location::Limactl), home.path(Location::Directory(Directory::Lima)), path)
    }

    async fn shared(&self) -> Result<zirbana::local::Docker, DeploymentError> {
        let others = checkouts::recorded(EngineHome::User(&self.home)).await?.into_iter().filter(|(project, _)| *project != self.project.name);
        let asked = others.map(async |(_, held)| {
            let is_gone = held.is_gone().await.unwrap_or(false);
            held.guest.filter(|_| !is_gone)
        });
        Ok(largest(&iter::chain([self.asked], join_all(asked).await.into_iter().flatten()).collect::<Vec<_>>()))
    }

    pub(super) async fn effects(&self) -> Result<Vec<Effect>, DeploymentError> {
        let settings = self.shared().await?;
        let changing = async {
            let needed = self.needed(&settings).await?;
            let alone = OptionFuture::from((settings != self.asked).then(|| self.needed(&self.asked))).await.transpose()?;
            let stopped = OptionFuture::from(needed.change.as_ref().map(|change| self.stopped(change))).await.transpose()?;
            Ok::<_, DeploymentError>(local::guest(&needed, &stopped.unwrap_or_default(), alone.is_some_and(|alone| alone.change != needed.change)))
        };
        let (changing, agent) = tokio::join!(changing, self.login(settings.start));
        let (changing, agent) = both(changing, agent)?;
        Ok(changing.into_iter().chain(local::supervised("daemon", &agent)).collect())
    }

    async fn needed(&self, settings: &zirbana::local::Docker) -> Result<Needed, DeploymentError> {
        let lima = self.lima(self.path)?;
        let change = match (|| lima.instance(LIMA_INSTANCE)).retry(waits()).when(|failure| matches!(failure, LimaError::Busy { .. })).await {
            Err(LimaError::NotInstalled { .. }) => None,
            Ok(None) => Some(Change::Create),
            Ok(held) => Some(provisioned(settings, held.as_ref()).await?.change(held.as_ref())).filter(|change| !matches!(change, Change::Unchanged)),
            Err(unread) => return Err(unread.into()),
        };
        Ok(Needed { needs_tools: !fs_err::tokio::try_exists(EngineHome::User(&self.home).path(Location::Limactl)).await?, change })
    }

    pub(super) async fn converge(&self, bound: NonZero<usize>) -> Result<(), DeploymentError> {
        let (home, services) = (EngineHome::User(&self.home), manager(Machine::Local, &self.home));
        let _starting = Lock::acquire_async(home.path(Location::GuestLock), Access::Exclusive).await?;
        services.recover(&service_name("lima"), bound).await?;
        let settings = self.shared().await?;
        let found = self.needed(&settings).await?;
        if found.needs_tools || found.change.is_some() {
            services.apply(&self.login(None).await?, bound).await?;
            Lima::install(&home.path(Location::LimaRelease)).await?;
        }
        let change = match found {
            Needed { needs_tools: true, change: None } => self.needed(&settings).await?.change,
            Needed { change, .. } => change,
        };
        if let Some(change) = change {
            let configuration = match change {
                Change::Create => provisioned(&settings, None).await?,
                _ => configuration(&settings),
            };
            match self.stopped(&change).await {
                Ok(stopped) if stopped.is_empty() => (),
                Ok(stopped) => tracing::warn!(containers = stopped.join(", "), "the Linux guest restarts, which stops its containers"),
                Err(unread) => tracing::warn!(error = %Report::new(unread), "the Linux guest restarts, which stops its containers, and they could not be listed"),
            }
            self.lima(self.path)?.apply(LIMA_INSTANCE, &configuration, &change).await?;
        }
        Ok(services.apply(&self.login(settings.start).await?, bound).await?)
    }

    async fn stopped(&self, change: &Change) -> Result<Vec<String>, DockerError> {
        if !matches!(change, Change::Restart(_)) {
            return Ok(Vec::new());
        }
        let listed = match connect(EngineHome::User(&self.home)).await {
            Err(refused) if refused.is_stopped() => Vec::new(),
            reached => reached?.with_request_timeout(Ready::within().into()).api().list_containers(None::<ListContainersOptions>).await?,
        };
        let named = listed.iter().flat_map(|held| {
            let folder = labelled(held.labels.as_ref(), Label::Folder);
            names(held).map(move |name| folder.map_or_else(|| name.to_owned(), |folder| format!("{name} of {folder}")))
        });
        Ok(named.collect())
    }

    async fn login(&self, start: Option<DockerStart>) -> Result<Plan, DeploymentError> {
        let (home, services, name) = (EngineHome::User(&self.home), manager(Machine::Local, &self.home), service_name("lima"));
        let lima = self.lima(OsStr::new(Manager::Launchd.default_path()))?;
        let (command, lock) = (lima.command(&Lima::start_arguments(LIMA_INSTANCE)), home.path(Location::GuestLock));
        let runner = command.as_std();
        let text = |path: &OsStr| path.to_str().map(str::to_owned).ok_or_else(|| DeploymentError::from(io::Error::from(ErrorKind::InvalidFilename)));
        let agent = Service {
            id: ServiceId::new(name.clone(), Scope::User),
            program: "/usr/bin/lockf".to_owned(),
            arguments: iter::chain([OsStr::new("-k"), lock.as_os_str(), runner.get_program()], runner.get_args()).map(text).collect::<Result<_, _>>()?,
            environment: runner.get_envs().map(|(key, value)| Ok((text(key)?, text(value.unwrap_or_default())?))).collect::<Result<_, DeploymentError>>()?,
            restart: Restart::OnFailure,
            ..
        };
        let observed = services.observe(&name, &[]).await?;
        let wanted = matches!(start, Some(DockerStart::Login)).then_some(agent);
        Ok(services.plan(&name, wanted.as_slice(), &observed)?)
    }
}
