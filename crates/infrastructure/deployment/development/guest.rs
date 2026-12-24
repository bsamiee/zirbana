use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::PathBuf;

use bollard::query_parameters::ListContainersOptions;
use futures::future::OptionFuture;
use hmac_sha256::Hash;
use zirbana::machine::DockerStart;
use zirbana::project::Document;
use zirbana::quantities::Size;
use zirbana_docker::client::hosts::{SYSTEM_SOCKET, configured, desktop, rootless};
use zirbana_docker::{Daemon, Docker, DockerError, Host};
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_lima::configuration::{DEBIAN_13, Provision, SocketForward};
use zirbana_lima::{Change, Configuration, Instance, Lima, LimaError};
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
        disk: None,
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

async fn provisioned(settings: &zirbana::machine::Docker, held: Option<&Instance>) -> Result<Configuration, LimaError> {
    let steps = held.and_then(|held| held.template.get("provision")?.as_array()).into_iter().flatten();
    let kept = steps.filter_map(|step| step.get("content")?.as_str()).find(|content| Hash::hash(content.as_bytes()) == INSTALLER.sha256);
    let installer = match kept {
        Some(content) => content.to_owned(),
        None => String::from_utf8_lossy_owned(INSTALLER.read(&reqwest::Client::new()).await?),
    };
    Ok(Configuration { provision: provision(installer), ..configuration(settings) })
}

pub(crate) async fn needed(document: &Document, client: &crate::host::Host, needs: bool) -> Result<Option<Change>, DriverError> {
    let home = EngineHome::User(&client.home);
    match SYSTEM {
        Os::Macos if endpoint(home)?.is_none() => {
            let canonical = fs_err::tokio::canonicalize(&client.home).await?;
            let lima = lima(EngineHome::User(&canonical), &client.path)?;
            let change = match lima.instance(LIMA_INSTANCE).await? {
                None => Change::Create,
                Some(held) => provisioned(&document.local.docker, Some(&held)).await?.change(LIMA_INSTANCE, Some(&held))?,
            };
            let change = (needs || change.keeps_running()).then_some(change);
            change.is_some().then(|| lima.require_socket_room(LIMA_INSTANCE)).transpose()?;
            Ok(change)
        }
        Os::Linux | Os::Macos => Ok(None),
    }
}

pub(crate) async fn prepare_guest(document: &Document, client: &crate::host::Host, needs: bool, bound: NonZero<usize>) -> Result<(Option<Change>, Option<Lock>), DeploymentError> {
    collect_if_due(&client.home, bound).await;
    let home = EngineHome::User(&client.home);
    let managed = SYSTEM == Os::Macos && endpoint(home)?.is_none();
    let lock = OptionFuture::from(managed.then(|| Lock::acquire_async(home.path(Location::GuestLock), Access::Exclusive))).await.transpose()?;
    if managed {
        manager(Machine::Local, &client.home).recover(&service_name("lima"), bound).await?;
    }
    let change = match needed(document, client, needs).await {
        Err(DriverError::Lima(LimaError::NotInstalled { .. })) => {
            Lima::install(&reqwest::Client::new(), &home.path(Location::LimaRelease)).await?;
            needed(document, client, needs).await?
        }
        change => change?,
    };
    Ok((change, lock))
}

pub(crate) async fn start_guest(document: &Document, client: &crate::host::Host, change: Option<&Change>, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let Some(change) = change.filter(|change| !matches!(change, Change::Unchanged)) else { return Ok(()) };
    let canonical = fs_err::tokio::canonicalize(&client.home).await?;
    let home = EngineHome::User(&canonical);
    manager(Machine::Local, &client.home).apply(&agent(client, None).await?, bound).await?;
    let http = reqwest::Client::new();
    Lima::install(&http, &home.path(Location::LimaRelease)).await?;
    let configuration = match change {
        Change::Create => provisioned(&document.local.docker, None).await?,
        _ => configuration(&document.local.docker),
    };
    Ok(lima(home, &client.path)?.apply(LIMA_INSTANCE, &configuration, change).await?)
}

pub(crate) async fn running(docker: &Docker) -> Result<Vec<String>, DockerError> {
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
        arguments: iter::chain(arguments, Lima::start_arguments(LIMA_INSTANCE).map(str::to_owned)).collect(),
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
