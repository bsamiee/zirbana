use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::path::PathBuf;

use backon::{ExponentialBuilder, Retryable};
use bollard::query_parameters::ListContainersOptions;
use futures::future::{OptionFuture, join_all};
use itertools::{Either, Itertools};
use semver::Version;
use sha2::{Digest, Sha256};
use zirbana::app::process::Ready;
use zirbana::local::DockerStart;
use zirbana::project::Document;
use zirbana::quantities::Size;
use zirbana_docker::client::hosts::{SYSTEM_SOCKET, configured, desktop, rootless};
use zirbana_docker::containers::names;
use zirbana_docker::networks::HOST_ALIAS;
use zirbana_docker::{ConnectionError, Daemon, Docker, DockerError, Host, Label};
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_lima::configuration::{DEBIAN_13, DEFAULT_CPUS, DEFAULT_MEMORY, Provision, SocketForward};
use zirbana_lima::{Change, Configuration, Instance, Lima, LimaError};
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_machine::docker::{self, GROUP, INSTALLER, Installation, Membership, RELEASE, prepare};
use zirbana_placement::resources::Os;
use zirbana_service_manager::plan::Plan;
use zirbana_service_manager::supervision::{Restart, Scope};
use zirbana_service_manager::{Manager, Service, ServiceId, ServiceManager};

use super::checkouts;
use crate::DeploymentError;
use crate::host::SYSTEM;
use crate::host::paths::{Directory, EngineHome, LIMA_INSTANCE, Location};
use crate::machines::daemons::{manager, service_name};
use crate::ownership::{checkout, labelled};

// --- [VALUES] --------------------------------------------------------------------------

const SOCKET: &str = "sock/docker.sock";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct Needed {
    pub needs_tools: bool,
    pub change: Option<Change>,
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

pub(crate) async fn observe(home: EngineHome<'_>) -> Result<Either<(Docker, Daemon), Vec<docker::Change>>, DeploymentError> {
    match reached(home).await? {
        Ok(docker) => Ok(Either::Left(observed(docker).await?)),
        Err((refused, installation)) if refused.is_stopped() || installation.as_ref().is_some_and(|held| held.membership == Membership::Absent) =>
            Ok(Either::Right(installation.map_or_default(|held| steps(&held).1))),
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

async fn lima(client: &crate::host::Host) -> Result<Lima, DeploymentError> {
    let canonical = fs_err::tokio::canonicalize(&client.home).await?;
    let home = EngineHome::User(&canonical);
    Ok(Lima::new(home.path(Location::Limactl), home.path(Location::Directory(Directory::Lima)), &client.path)?)
}

fn is_managed(home: EngineHome<'_>) -> Result<bool, DockerError> { Ok(SYSTEM == Os::Macos && endpoint(home)?.is_none()) }

pub(crate) fn asked(document: &Document, client: &crate::host::Host, needs: bool) -> Result<Option<zirbana::local::Docker>, DockerError> {
    Ok((needs && is_managed(EngineHome::User(&client.home))?).then_some(document.local.docker))
}

async fn shared(document: &Document, client: &crate::host::Host) -> Result<zirbana::local::Docker, DeploymentError> {
    let own = checkout(&document.backend, &client.root).name;
    let others = checkouts::recorded(&client.home).await?.into_iter().filter(|(project, _)| *project != own);
    let asked = others.map(async |(_, held)| {
        let is_gone = held.is_gone().await.unwrap_or(false);
        held.guest.filter(|_| !is_gone)
    });
    Ok(largest(iter::chain([document.local.docker], join_all(asked).await.into_iter().flatten())))
}

#[must_use]
pub fn largest(asked: impl IntoIterator<Item = zirbana::local::Docker>) -> zirbana::local::Docker {
    let both = |left: zirbana::local::Docker, right: zirbana::local::Docker| zirbana::local::Docker {
        cpus: larger(left.cpus, right.cpus, DEFAULT_CPUS),
        memory: larger(left.memory, right.memory, DEFAULT_MEMORY.map(Size)),
        start: left.start.or(right.start),
    };
    asked.into_iter().reduce(both).unwrap_or_default()
}

fn larger<T: Copy + Ord>(left: Option<T>, right: Option<T>, default: Option<T>) -> Option<T> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.max(right)),
        (asked, None) | (None, asked) => asked.filter(|size| Some(*size) > default),
    }
}

#[must_use]
pub fn configuration(settings: &zirbana::local::Docker) -> Configuration {
    let zirbana::local::Docker { cpus, memory, start: _ } = *settings;
    Configuration {
        images: DEBIAN_13.to_vec(),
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

pub(crate) async fn needed(document: &Document, client: &crate::host::Host, needs: bool) -> Result<Needed, DeploymentError> {
    if !needs || !is_managed(EngineHome::User(&client.home))? {
        return Ok(Needed::default());
    }
    missing(&shared(document, client).await?, client).await
}

async fn missing(settings: &zirbana::local::Docker, client: &crate::host::Host) -> Result<Needed, DeploymentError> {
    let home = EngineHome::User(&client.home);
    let lima = lima(client).await?;
    lima.require_socket_room(LIMA_INSTANCE)?;
    let reading = async || match lima.instance(LIMA_INSTANCE).await? {
        None => Ok(Change::Create),
        Some(held) => provisioned(settings, Some(&held)).await?.change(LIMA_INSTANCE, Some(&held)),
    };
    let change = match reading.retry(waits()).when(|failure| matches!(failure, LimaError::Busy { .. })).await {
        Err(LimaError::NotInstalled { .. }) => None,
        found => Some(found?).filter(|change| !matches!(change, Change::Unchanged)),
    };
    Ok(Needed { needs_tools: !fs_err::tokio::try_exists(home.path(Location::Limactl)).await?, change })
}

pub(crate) async fn converge(document: &Document, client: &crate::host::Host, needs: bool, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let home = EngineHome::User(&client.home);
    if !needs || !is_managed(home)? {
        return Ok(());
    }
    let _starting = Lock::acquire_async(home.path(Location::GuestLock), Access::Exclusive).await?;
    let services = manager(Machine::Local, &client.home);
    services.recover(&service_name("lima"), bound).await?;
    let settings = shared(document, client).await?;
    let found = missing(&settings, client).await?;
    if found.needs_tools || found.change.is_some() {
        services.apply(&login(&services, None).await?, bound).await?;
        Lima::install(&home.path(Location::LimaRelease)).await?;
    }
    let change = match found {
        Needed { needs_tools: true, change: None } => missing(&settings, client).await?.change,
        Needed { change, .. } => change,
    };
    if let Some(change) = change {
        let configuration = match change {
            Change::Create => provisioned(&settings, None).await?,
            _ => configuration(&settings),
        };
        let stopped = restarted(home, Some(&change)).await.unwrap_or_default();
        (!stopped.is_empty()).then(|| tracing::warn!(containers = stopped.iter().join(", "), "the Linux guest restarts, which stops its containers"));
        lima(client).await?.apply(LIMA_INSTANCE, &configuration, &change).await?;
    }
    Ok(services.apply(&login(&services, settings.start).await?, bound).await?)
}

pub(crate) async fn restarted(home: EngineHome<'_>, change: Option<&Change>) -> Result<Vec<String>, DockerError> {
    if !matches!(change, Some(Change::Restart(_))) {
        return Ok(Vec::new());
    }
    let listed = match connect(home).await {
        Err(refused) if refused.is_stopped() => Vec::new(),
        reached => reached?.with_request_timeout(Ready::within().into()).api().list_containers(None::<ListContainersOptions>).await?,
    };
    let named = listed.iter().flat_map(|held| {
        let folder = labelled(held.labels.as_ref(), Label::Folder);
        names(held).map(move |name| folder.map_or_else(|| name.to_owned(), |folder| format!("{name} of {folder}")))
    });
    Ok(named.collect())
}

pub(crate) async fn agent(document: &Document, client: &crate::host::Host, needs: bool) -> Result<Plan, DeploymentError> {
    if !needs || !is_managed(EngineHome::User(&client.home))? {
        return Ok(Plan::default());
    }
    login(&manager(Machine::Local, &client.home), shared(document, client).await?.start).await
}

async fn login(services: &ServiceManager, start: Option<DockerStart>) -> Result<Plan, DeploymentError> {
    let canonical = fs_err::tokio::canonicalize(&services.home).await?;
    let (home, name) = (EngineHome::User(&canonical), service_name("lima"));
    let folders = home.path(Location::Directory(Directory::Lima));
    let lima = Lima::new(home.path(Location::Limactl), folders.clone(), OsStr::new(Manager::Launchd.default_path()))?;
    let text = |path: &OsStr| path.to_str().map(str::to_owned).ok_or_else(|| DeploymentError::from(io::Error::from(ErrorKind::InvalidFilename)));
    let arguments = ["-k".to_owned(), text(home.path(Location::GuestLock).as_os_str())?, text(home.path(Location::Limactl).as_os_str())?];
    let agent = Service {
        id: ServiceId::new(name.clone(), Scope::User),
        program: "/usr/bin/lockf".to_owned(),
        arguments: iter::chain(arguments, Lima::start_arguments(LIMA_INSTANCE).map(str::to_owned)).collect(),
        environment: BTreeMap::from([("LIMA_HOME".to_owned(), text(folders.as_os_str())?), ("PATH".to_owned(), text(lima.search_path())?)]),
        restart: Restart::OnFailure,
        ..
    };
    let observed = services.observe(&name, &[]).await?;
    let wanted = matches!(start, Some(DockerStart::Login)).then_some(agent);
    Ok(services.plan(&name, wanted.as_slice(), &observed)?)
}
