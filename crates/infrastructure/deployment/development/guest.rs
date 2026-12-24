use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::PathBuf;

use bollard::query_parameters::ListContainersOptions;
use futures::future::OptionFuture;
use zirbana::machine::DockerStart;
use zirbana::project::Document;
use zirbana::quantities::Size;
use zirbana_docker::client::hosts::{SYSTEM_SOCKET, configured, desktop, rootless};
use zirbana_docker::{Daemon, Docker, DockerError, Host};
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_lima::configuration::{DEBIAN_13, Provision, SocketForward};
use zirbana_lima::{Change, Configuration, Lima, LimaError};
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_machine::docker::{GROUP, INSTALLER, Installation, Membership, RELEASE, prepare};
use zirbana_placement::resources::Os;
use zirbana_service_manager::plan::Plan;
use zirbana_service_manager::{Attempts, Limits, Manager, Observation, ProcessState, Restart, Scope, Service, ServiceId, Start, Stop};

use crate::development::cleanup::collect_if_due;
use crate::host::SYSTEM;
use crate::host::paths::{Directory, EngineHome, LIMA_INSTANCE, Location};
use crate::machines::daemons::{manager, service_name};
use crate::{DeploymentError, DriverError};

// --- [VALUES] --------------------------------------------------------------------------

const SOCKET: &str = "sock/docker.sock";

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENDPOINT]

pub fn endpoint(home: EngineHome<'_>) -> Result<Option<PathBuf>, DockerError> {
    match (configured()?, SYSTEM, home) {
        (Some(socket), _, _) => Ok(Some(socket)),
        (None, Os::Macos, EngineHome::User(path)) if !fs_err::exists(home.path(Location::Guest))? => desktop(path),
        (None, Os::Linux, EngineHome::User(_)) => rootless(),
        (None, _, _) => Ok(None),
    }
}

fn host(home: EngineHome<'_>) -> Result<Host, DockerError> {
    Ok(match (endpoint(home)?, SYSTEM) {
        (Some(socket), _) => Host::socket(&socket),
        (None, Os::Linux) => Host::socket(SYSTEM_SOCKET.as_ref()),
        (None, Os::Macos) => Host::VirtualMachine(home.path(Location::Guest).join(SOCKET).into()),
    })
}

pub async fn connect(home: EngineHome<'_>) -> Result<Option<Docker>, DockerError> { host(home)?.answer().await }

pub(crate) async fn reached(home: EngineHome<'_>) -> Result<Docker, DockerError> { connect(home).await?.ok_or_else(|| stopped(home)) }

#[must_use]
pub fn stopped(home: EngineHome<'_>) -> DockerError {
    match host(home) {
        Ok(Host::Socket(socket) | Host::VirtualMachine(socket)) => DockerError::Stopped { socket: socket.to_path_buf() },
        Ok(_) => DockerError::Missing { subject: "a local socket".to_owned() },
        Err(failure) => failure,
    }
}

pub(crate) async fn observe(home: EngineHome<'_>) -> Result<Option<(Docker, Daemon)>, DeploymentError> { observed(connect(home).await?).await }

async fn observed(connection: Option<Docker>) -> Result<Option<(Docker, Daemon)>, DeploymentError> {
    let observing = connection.map(async |docker| docker.daemon().await.map(|daemon| (docker, daemon)));
    Ok(OptionFuture::from(observing).await.transpose()?)
}

pub(crate) async fn docker(home: EngineHome<'_>) -> Result<Option<(Docker, Daemon)>, DeploymentError> {
    match SYSTEM {
        Os::Linux if endpoint(home)?.is_none() && !is_answered(home).await? =>
            Machine::Local
                .while_locked(
                    &EngineHome::System.path(Location::InstallLock),
                    Privilege::Root,
                    async {
                        if is_answered(home).await? {
                            return observe(home).await;
                        }
                        let installation = Installation::observe(&Machine::Local, GROUP).await?;
                        let release = installation.release.clone().unwrap_or(RELEASE);
                        let fetch = async || INSTALLER.read(&reqwest::Client::new()).await;
                        prepare(&mut Machine::Local, &installation.changes(&release), &release, GROUP, fetch).await.map_err(DriverError::from)?;
                        match (installation.membership, connect(home).await) {
                            (Membership::Absent | Membership::NextLogin, Err(refused)) if is_denied(&refused) => Err(DeploymentError::Regroup),
                            (_, answered) => observed(answered?).await,
                        }
                    },
                    DeploymentError::from,
                )
                .await,
        Os::Linux | Os::Macos => observe(home).await,
    }
}

async fn is_answered(home: EngineHome<'_>) -> Result<bool, DockerError> {
    match connect(home).await {
        Err(refused) if is_denied(&refused) => Ok(false),
        answered => answered.map(|docker| docker.is_some()),
    }
}

fn is_denied(failure: &DockerError) -> bool { matches!(failure, DockerError::Unreachable { source, .. } if source.kind() == std::io::ErrorKind::PermissionDenied) }

// --- [VIRTUAL_MACHINE]

fn lima(home: EngineHome<'_>, path: &OsStr) -> Result<Lima, LimaError> { Lima::new(home.path(Location::Limactl), home.path(Location::Directory(Directory::Lima)), path) }

#[must_use]
pub fn configuration(settings: &zirbana::machine::Docker) -> Configuration {
    let zirbana::machine::Docker { cpus, memory, start: _ } = *settings;
    Configuration {
        images: DEBIAN_13.to_vec(),
        cpus,
        memory: memory.map(|Size(bytes)| bytes),
        parameters: BTreeMap::from([("release".to_owned(), RELEASE.to_string())]),
        provision: Vec::new(),
        hosts: BTreeMap::from([("host.docker.internal".to_owned(), "host.lima.internal".to_owned())]),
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
         version=5:\"$PARAM_release\"-\n\
         case \"$(dpkg-query -W -f '${{Version}}' docker-ce 2>/dev/null || true)\" in\n\
         \"$version\"*) exit 0 ;;\n\
         '') exec sh {INSTALL} --version \"$PARAM_release\" ;;\n\
         *) apt-get update && exec env DEBIAN_FRONTEND=noninteractive apt-get install --yes --allow-downgrades \"docker-ce=$version*\" \"docker-ce-cli=$version*\" ;;\n\
         esac\n"
    );
    vec![
        Provision::Data { path: INSTALL.to_owned(), content: installer, permissions: "755".to_owned() },
        Provision::System { script: update },
        Provision::Yq { path: "/etc/systemd/system/docker.socket.d/override.conf".to_owned(), format: "ini".to_owned(), expression: ".Socket.SocketUser=\"{{.User}}\"".to_owned() },
    ]
}

pub(crate) async fn needed(document: &Document, client: &crate::host::Host, needs: bool) -> Result<Option<Change>, DriverError> {
    let home = EngineHome::User(&client.home);
    match SYSTEM {
        Os::Macos if endpoint(home)?.is_none() => {
            let canonical = fs_err::tokio::canonicalize(&client.home).await?;
            let lima = lima(EngineHome::User(&canonical), &client.path)?;
            let change = configuration(&document.local.docker).change(LIMA_INSTANCE, lima.instance(LIMA_INSTANCE).await?.as_ref())?;
            let change = (needs || change.keeps_running()).then_some(change);
            change.is_some().then(|| lima.require_socket_room(LIMA_INSTANCE)).transpose()?;
            Ok(change)
        }
        Os::Linux | Os::Macos => Ok(None),
    }
}

pub(crate) async fn converge(document: &Document, client: &crate::host::Host, needs: bool, bound: NonZero<usize>) -> Result<(Option<Change>, Vec<String>), DeploymentError> {
    collect_if_due(&client.home).await;
    let home = EngineHome::User(&client.home);
    if SYSTEM == Os::Linux || endpoint(home)?.is_some() {
        return Ok((None, Vec::new()));
    }
    let _starting = Lock::acquire_async(home.path(Location::GuestLock), Access::Exclusive).await?;
    let services = manager(Machine::Local, &client.home);
    services.recover(&service_name("lima"), bound).await?;
    let (http, release) = (reqwest::Client::new(), home.path(Location::LimaRelease));
    let change = match needed(document, client, needs).await {
        Err(DriverError::Lima(LimaError::NotInstalled { .. })) => {
            Lima::install(&http, &release).await?;
            needed(document, client, needs).await?
        }
        change => change?,
    };
    let restarted = restarted(home, change.as_ref()).await?;
    if let Some(change) = change.as_ref().filter(|change| !matches!(change, Change::Unchanged)) {
        services.apply(&agent(client, None).await?, bound).await?;
        Lima::install(&http, &release).await?;
        let installing = matches!(change, Change::Create).then(|| INSTALLER.read(&http));
        let installer = OptionFuture::from(installing).await.transpose().map_err(LimaError::from)?.map(String::from_utf8_lossy_owned);
        let configuration = Configuration { provision: installer.map_or_default(provision), ..configuration(&document.local.docker) };
        let canonical = fs_err::tokio::canonicalize(&client.home).await?;
        lima(EngineHome::User(&canonical), &client.path)?.apply(LIMA_INSTANCE, &configuration, change).await?;
    }
    Ok((change, restarted))
}

pub(crate) async fn restarted(home: EngineHome<'_>, change: Option<&Change>) -> Result<Vec<String>, DockerError> {
    let Some(docker) = OptionFuture::from(change.filter(|change| change.restarts()).map(|_| connect(home))).await.transpose()?.flatten() else { return Ok(Vec::new()) };
    let listed = docker.api().list_containers(None::<ListContainersOptions>).await?;
    Ok(listed.into_iter().flat_map(|held| held.names.unwrap_or_default()).map(|name| name.trim_start_matches('/').to_owned()).collect())
}

pub(crate) async fn agent(client: &crate::host::Host, start: Option<DockerStart>) -> Result<Plan, DeploymentError> {
    let home = EngineHome::User(&client.home);
    match SYSTEM {
        Os::Macos if endpoint(home)?.is_none() => {
            let services = manager(Machine::Local, &client.home);
            let canonical = fs_err::tokio::canonicalize(&client.home).await?;
            let agent = login_service(EngineHome::User(&canonical))?;
            let ServiceId { name, scope } = &agent.id;
            let files = services.machine.read_all([services.unit_path(&agent.id, agent.start).as_path()], (*scope).into()).await?;
            let shown = services.status(*scope, name).await?;
            let loaded = (shown.process != ProcessState::NotLoaded).then(|| (agent.id.clone(), shown));
            let wanted = matches!(start, Some(DockerStart::Login)).then_some(agent);
            Ok(services.plan(&service_name(""), wanted.as_slice(), &Observation { files, services: loaded.into_iter().collect(), ..Observation::default() })?)
        }
        Os::Linux | Os::Macos => Ok(Plan::default()),
    }
}

pub fn login_service(home: EngineHome<'_>) -> Result<Service, DeploymentError> {
    let folders = home.path(Location::Directory(Directory::Lima));
    let lima = lima(home, OsStr::new(Manager::Launchd.default_path()))?;
    let text = |path: &OsStr| path.to_str().map(str::to_owned).ok_or_else(|| DeploymentError::from(std::io::Error::from(std::io::ErrorKind::InvalidFilename)));
    let arguments = ["-k".to_owned(), text(home.path(Location::GuestLock).as_os_str())?, text(home.path(Location::Limactl).as_os_str())?];
    Ok(Service {
        id: ServiceId::new(service_name("lima"), Scope::User),
        program: "/usr/bin/lockf".to_owned(),
        arguments: iter::chain(arguments, Lima::start_arguments(LIMA_INSTANCE)).collect(),
        upload: None,
        environment: BTreeMap::from([("LIMA_HOME".to_owned(), text(folders.as_os_str())?), ("PATH".to_owned(), text(lima.search_path())?)]),
        working_directory: None,
        user: None,
        limits: Limits::default(),
        after: iter::empty().collect(),
        start: Start::Login,
        restart: Restart::Always,
        attempts: Attempts::Unlimited,
        readiness: None,
        stop: Stop { signal: None, within: zirbana::app::process::Stop::within().into() },
    })
}
