use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::ffi::OsString;
use std::fs::Metadata;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};

use futures::future;
use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use semver::Version;
use tokio::task;
use validated::Validated;
use zirbana_build::{BuildError, WorkingTree};
use zirbana_docker::expiry::Sweep;
use zirbana_docker::projects::removal::Scope;
use zirbana_docker::{Docker, Project};
use zirbana_filesystem::locks::{Access, Lock};
use zirbana_machine::Machine;
use zirbana_registry::AuthConfig;
use zirbana_service_manager::plan::Plan;
use zirbana_service_manager::supervision::{Logs, Start};
use zirbana_service_manager::{InstalledService, Manager, Schedule, Service, ServiceError, ServiceId, ServiceManager};

use crate::application::image::evaluator;
use crate::development::{guest, sessions};
use crate::host::paths::{Directory, EngineHome, Location, RESOURCE_PREFIX, SESSION_NAME, path_digest};
use crate::host::{Engine, processors};
use crate::machines::bootstrap::{current_engine, engine_path};
use crate::machines::daemons::{manager, scope_of, service_prefix};
use crate::ownership::{CheckoutDocker, CheckoutError, NAMESPACE, WorkloadLabel, home_identity};
use crate::{DeploymentError, DriverError};

// --- [VALUES] --------------------------------------------------------------------------

const INTERVAL_MINUTES: u32 = 15;

const RETENTION: SignedDuration = SignedDuration::from_hours(30 * 24);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub struct Installation {
    pub version: String,
    pub scope: zirbana_service_manager::supervision::Scope,
    pub differs: bool,
    pub timer: Plan,
}

#[derive(Debug, Default)]
pub struct EngineFiles {
    pub engines: BTreeMap<String, PathBuf>,
    pub current: Option<PathBuf>,
    pub services: Vec<InstalledService>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COLLECTION]

pub async fn collect(home: EngineHome<'_>) -> Result<(), DeploymentError> { collect_garbage(home, processors()?).await }

pub(crate) async fn collect_if_due(folder: &Path, bound: NonZero<usize>) {
    let home = EngineHome::User(folder);
    let timer = manager(Machine::Local, folder).status(zirbana_service_manager::supervision::Scope::User, &service_name(home)).await.unwrap_or_else(|failure| {
        tracing::warn!(error = %Report::new(failure), "could not observe the cleanup timer");
        None
    });
    OptionFuture::from((!timer.is_some_and(|timer| timer.is_active() && timer.enabled != Some(false))).then(async || {
        collect_garbage(home, bound).await.unwrap_or_else(|failure| tracing::warn!(error = %Report::new(failure), "cleanup could not finish"));
    }))
    .await;
}

async fn collect_garbage(home: EngineHome<'_>, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let path = home.path(Location::MaintenanceLock);
    let holding = task::spawn_blocking(move || {
        Lock::try_acquire(&path, Access::Exclusive).inspect(|held| {
            if held.is_none() {
                tracing::info!(lock = %path.display(), "cleanup is running");
            }
        })
    });
    let Some(_holding) = holding.await.map_err(io::Error::from)?? else { return Ok(()) };
    let now = Timestamp::now();
    let oldest = now - SignedDuration::from_mins(INTERVAL_MINUTES.into());
    let installation = home.path(Location::InstallLock);
    let services = Machine::Local.while_locked(
        &installation,
        scope_of(home.scope()).into(),
        async {
            let engines = plan(home, &observe(home).await?);
            tracing::info!(engines = engines.len(), "removing unused engines");
            let services = services(home);
            let (pruned, rotated) = tokio::join!(prune(home, engines), services.rotate_logs(RESOURCE_PREFIX, scope_of(home.scope())));
            let failures = pruned.err().into_iter().chain(rotated.err()).flatten().collect();
            NEVec::try_from_vec(failures).map_or(Ok(()), Err)
        },
        |failed| NEVec::new(ServiceError::from(failed)),
    );
    let caches = async {
        let (snapshots, readings) =
            tokio::join!(WorkingTree::prune(home.path(Location::Directory(Directory::Snapshots)), oldest), async { evaluator(home, AuthConfig::default()).prune(now - RETENTION).await });
        let (snapshots, unread) = snapshots.unwrap_or_else(|failure| (0, vec![failure.into()]));
        tracing::info!(snapshots, readings = readings.as_ref().copied().unwrap_or_default(), "removed expired build inputs");
        unread.into_iter().map(BuildError::from).chain(readings.err()).map(DriverError::from).collect::<Vec<_>>()
    };
    let objects = async {
        let (docker, unreachable) = match guest::connect(home).await {
            Ok(docker) => (docker, None),
            Err(failure) => (None, Some(DriverError::from(failure))),
        };
        let collected = match &docker {
            Some(docker) => collect_docker(docker, home, now, bound).await,
            None => collect_sessions(None, home, bound).await,
        };
        let abandoned = match home {
            EngineHome::User(folder) => collect_checkouts(docker.as_ref(), folder, bound).await,
            EngineHome::System => Ok(()),
        };
        let failures = unreachable.into_iter().chain([collected, abandoned].into_iter().filter_map(Result::err).flatten()).collect();
        NEVec::try_from_vec(failures).map_or(Ok(()), Err)
    };
    let (services, caches, docker) = tokio::join!(services, caches, Box::pin(objects));
    let failures = services.err().into_iter().flatten().map(DriverError::from).chain(caches).chain(docker.err().into_iter().flatten()).collect();
    NEVec::try_from_vec(failures).map_or(Ok(()), |failures| Err(DeploymentError::Driver(failures)))
}

async fn collect_checkouts(docker: Option<&Docker>, folder: &Path, bound: NonZero<usize>) -> Result<(), NEVec<DriverError>> {
    let mut failures = Vec::new();
    let recorded = entries(EngineHome::User(folder).path(Location::Directory(Directory::Checkouts))).await.map_err(DriverError::from)?;
    for (records, name) in recorded.iter().filter(|(_, metadata)| metadata.is_dir()).filter_map(|(path, _)| Some((path, path.file_name()?.to_str()?))) {
        failures.extend(collect_checkout(docker, folder, &Project::new(NAMESPACE, name), records, bound).await.err().into_iter().flatten());
    }
    NEVec::try_from_vec(failures).map_or(Ok(()), Err)
}

async fn collect_checkout(docker: Option<&Docker>, folder: &Path, project: &Project, records: &Path, bound: NonZero<usize>) -> Result<(), NEVec<DriverError>> {
    let home = EngineHome::User(folder);
    let path = home.path(Location::CheckoutLock { project: &project.name });
    let locking = task::spawn_blocking(move || Lock::try_acquire(&path, Access::Exclusive)).await.map_err(|failure| DriverError::from(io::Error::from(failure)))?;
    let Some(holding) = locking.map_err(DriverError::from)? else { return Ok(()) };
    let root = match fs_err::tokio::read(home.path(Location::CheckoutFolder { project: &project.name })).await {
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => return Ok(()),
        read => PathBuf::from(OsString::from_vec(read.map_err(DriverError::from)?)),
    };
    if fs_err::tokio::try_exists(&root).await.map_err(DriverError::from)? {
        return Ok(());
    }
    manager(Machine::Local, folder).reconcile(&service_prefix(project), &[], bound).await.map_err(drivers)?;
    let owner = CheckoutDocker::read(records).await.map_err(DriverError::from)?;
    if matches!(owner, CheckoutDocker::Empty) {
        return forget_checkout(records, holding).await;
    }
    let Some(docker) = docker else { return owner.require(&root, None).map_err(|failure| DriverError::from(failure).into()) };
    let incomplete = |source| DriverError::from(CheckoutError::Cleanup { root: root.clone(), source: Box::new(source) });
    let native = docker.api().info().await.map_err(|source| incomplete(DriverError::from(source).into()))?;
    owner.require(&root, native.id.as_deref()).map_err(DriverError::from)?;
    let inspection = async {
        let observed = docker.observe_project(project, bound).await?;
        let plan = zirbana_docker::projects::plan::Plan::new(project, &[], &[], &observed).map_err(DriverError::from)?;
        docker.apply_plan(project, plan, Vec::new(), &BTreeSet::new(), bound).await?;
        Ok::<_, DeploymentError>(observed)
    };
    let observed = inspection.await.map_err(incomplete)?;
    if !observed.volumes.is_empty() {
        let volumes = observed.volumes.iter().format_with(" ", |volume, write| write(&volume.name)).to_string();
        tracing::warn!(folder = %root.display(), volumes, "the checkout is gone and its volumes remain until `docker volume rm` removes them");
    }
    if !observed.volumes_complete {
        return Err(DriverError::from(CheckoutError::Volumes { root, records: records.to_owned() }).into());
    }
    match (owner, observed.volumes.as_slice()) {
        (CheckoutDocker::Bound { legacy: false, .. }, []) => forget_checkout(records, holding).await,
        (CheckoutDocker::Legacy | CheckoutDocker::Bound { legacy: true, .. }, []) => {
            tracing::warn!(folder = %root.display(), records = %records.display(), "legacy checkout records remain. Recover data from its original Docker daemon before discarding the records");
            Ok(())
        }
        (_, [_, ..]) | (CheckoutDocker::Empty, []) => Ok(()),
    }
}

async fn forget_checkout(records: &Path, holding: Lock) -> Result<(), NEVec<DriverError>> {
    let directory = records.to_owned();
    task::spawn_blocking(move || {
        let _holding = holding;
        fs_err::remove_dir_all(directory)
    })
    .await
    .map_err(io::Error::from)
    .and_then(core::convert::identity)
    .map_err(|source| DriverError::from(source).into())
}

fn drivers<E>(failures: NEVec<E>) -> NEVec<DriverError>
where DriverError: From<E> {
    failures.into_nonempty_iter().map(DriverError::from).collect()
}

async fn collect_docker(docker: &Docker, home: EngineHome<'_>, now: Timestamp, bound: NonZero<usize>) -> Result<(), NEVec<DriverError>> {
    let identity = home_identity(home).map_err(DriverError::from)?;
    let deadlines = home.path(Location::Directory(Directory::Deadlines));
    let helpers_before = now - SignedDuration::from_mins(INTERVAL_MINUTES.into());
    let sweep = Sweep { namespace: &NAMESPACE, home: &identity, deadlines: &deadlines, now, helpers_before, bound };
    let (expired, sessions) = future::join(docker.remove_expired(sweep), collect_sessions(Some((docker, &identity)), home, bound)).await;
    let images = docker.prune_images(&NAMESPACE.key(WorkloadLabel::Build), &[], now - RETENTION, bound).await;
    let failures = expired.err().into_iter().chain(images.err()).flatten().map(DriverError::from).chain(sessions.err().into_iter().flatten()).collect();
    NEVec::try_from_vec(failures).map_or(Ok(()), Err)
}

async fn collect_sessions(docker: Option<(&Docker, &str)>, home: EngineHome<'_>, bound: NonZero<usize>) -> Result<(), NEVec<DriverError>> {
    let labels = OptionFuture::from(docker.map(|(docker, identity)| docker.engines(const { &NAMESPACE }, identity)));
    let (sockets, labels) = future::join(entries(home.path(Location::Directory(Directory::Session))), labels).await;
    let sockets = sockets.map_err(DriverError::from)?;
    let sockets = sockets.iter().filter(|(_, metadata)| metadata.file_type().is_socket()).filter_map(|(path, _)| path.file_name()?.to_str()?.strip_suffix(".sock"));
    let (engines, mut failures) = match labels {
        Some(Ok(engines)) => (engines, Vec::new()),
        Some(Err(failures)) => (BTreeSet::new(), Vec::from(drivers(failures))),
        None => (BTreeSet::new(), Vec::new()),
    };
    let abandoned = engines.iter().map(String::as_str).chain(sockets).filter(|version| Version::parse(version).is_ok()).collect::<BTreeSet<_>>();
    for engine in abandoned {
        match sessions::endpoint(home, engine).try_reclaim() {
            Ok(Some(_locks)) if let Some((docker, identity)) = docker.filter(|_| engines.contains(engine)) => {
                let removed = docker.remove_scope(Scope { namespace: &NAMESPACE, home: identity, engine, session: None, project: None }, bound).await;
                failures.extend(removed.err().into_iter().flatten().map(DriverError::from));
            }
            Ok(_) => (),
            Err(source) => failures.push(io::Error::other(source).into()),
        }
    }
    NEVec::try_from_vec(failures).map_or(Ok(()), Err)
}

// --- [TIMER]

#[must_use]
pub fn service_name(home: EngineHome<'_>) -> String { crate::machines::daemons::service_name(&format!("prune.{}", path_digest(&home.path(Location::Data)))) }

pub fn timer(services: &ServiceManager, home: EngineHome<'_>) -> Result<Service, ServiceError> {
    let id = ServiceId::new(service_name(home), scope_of(home.scope()));
    let text = |path: &Path| path.to_str().map(str::to_owned).ok_or_else(|| ServiceError::from(io::Error::new(io::ErrorKind::InvalidFilename, path.display().to_string())));
    let unit = services.unit_path(&id, Start::Login);
    let (script, owned) = match services.manager {
        Manager::Launchd => (
            r#"test -e "$5" || { rm -f "$1" "$2"; rmdir "$3" "$4"; exec launchctl remove "$0"; }; shift 4; exec "$@""#,
            vec![unit, services.log_path(&id), home.path(Location::Directory(Directory::Logs)), home.path(Location::Data)],
        ),
        Manager::Systemd => (
            r#"test -e "$4" || { systemctl "$1" disable --now "$0.timer"; systemctl "$1" clean --what=state "$0.timer"; rm -f "$2" "$3"; exec systemctl "$1" daemon-reload; }; shift 3; exec "$@""#,
            vec![PathBuf::from(format!("--{}", home.scope())), unit.with_extension("timer"), unit],
        ),
    };
    let selection = match home {
        EngineHome::User(folder) => vec!["--home".to_owned(), text(folder)?],
        EngineHome::System => vec!["--system".to_owned()],
    };
    let paths = owned.iter().map(PathBuf::as_path).chain([engine_path(home).as_path()]).map(text).collect::<Result<Vec<_>, _>>()?;
    let arguments = ["-c".to_owned(), script.to_owned(), id.name.clone()].into_iter().chain(paths).chain(["prune".to_owned()]).chain(selection).collect();
    let every = core::time::Duration::from_mins(INTERVAL_MINUTES.into());
    Ok(Service { id, program: "/bin/sh".to_owned(), arguments, schedule: Some(Schedule::Interval(every)), background: true, .. })
}

pub async fn installations(home: &Path, engine: &Engine, scopes: impl IntoIterator<Item = zirbana::daemon::Scope>) -> Result<Vec<Installation>, NEVec<ServiceError>> {
    let scopes = scopes.into_iter().collect::<BTreeSet<_>>();
    if scopes.is_empty() {
        return Ok(Vec::new());
    }
    let services = manager(Machine::Local, home);
    let digest = engine.digest().await.map_err(|source| NEVec::new(ServiceError::from(source)))?;
    let version = crate::machines::bootstrap::installation(
        std::env::consts::ARCH,
        std::env::consts::OS,
        cfg_select! {
            target_env = "musl" => "musl",
            target_env = "gnu" => "gnu",
            _ => std::env::consts::FAMILY,
        },
        digest,
    );
    let planned = scopes.into_iter().map(async |scope| {
        let folder = EngineHome::new(scope, home);
        let installed = folder.path(Location::Engine { version: &version });
        let selected = fs_err::read_link(current_engine(folder)).is_ok_and(|current| current.as_os_str() == version.as_str());
        let matches = selected && Machine::Local.digests([installed.as_path()], true, scope_of(scope).into()).await.map_err(ServiceError::from)?.get(&installed) == Some(digest);
        let (name, timer) = (service_name(folder), [timer(&services, folder)?]);
        let timer = services.plan(&name, &timer, &services.observe(&name, &timer).await?)?;
        Ok::<_, NEVec<ServiceError>>(Installation { version: version.clone(), scope: scope_of(scope), differs: !matches, timer })
    });
    let (planned, failed): (Vec<_>, Vec<_>) = future::join_all(planned).await.into_iter().partition_result();
    NEVec::try_from_vec(failed.into_iter().flatten().collect()).map_or(Ok(planned), Err)
}

// --- [ENGINE_FILES]

fn services(home: EngineHome<'_>) -> ServiceManager {
    match home {
        EngineHome::User(folder) => manager(Machine::Local, folder),
        EngineHome::System => manager(Machine::Local, Path::new("/")),
    }
}

async fn entries(folder: PathBuf) -> Result<Vec<(PathBuf, Metadata)>, ServiceError> {
    let listed = task::spawn_blocking(move || match fs_err::read_dir(&folder) {
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        listing => listing?
            .filter_map(|read| match read.and_then(|entry| entry.metadata().map(|metadata| (entry.path(), metadata))) {
                Err(absent) if absent.kind() == io::ErrorKind::NotFound => None,
                outcome => Some(outcome),
            })
            .collect::<io::Result<Vec<_>>>(),
    });
    Ok(listed.await.map_err(io::Error::from)??)
}

pub async fn observe(home: EngineHome<'_>) -> Result<EngineFiles, NEVec<ServiceError>> {
    let supervised = services(home);
    let (engines, installed) = future::join(entries(home.path(Location::Directory(Directory::Engine))), supervised.installed(RESOURCE_PREFIX, scope_of(home.scope()))).await;
    let engines = engines?.into_iter().filter(|(path, metadata)| metadata.is_dir() && path.file_name().is_some_and(|name| !name.as_bytes().starts_with(b".")));
    let engines = engines.filter_map(|(path, _)| path.file_name()?.to_str().map(|version| (version.to_owned(), home.path(Location::Engine { version })))).collect::<BTreeMap<_, _>>();
    let current = fs_err::read_link(current_engine(home)).ok().and_then(|version| engines.get(version.to_str()?).cloned());
    Ok(EngineFiles { engines, current, services: installed? })
}

#[must_use]
pub fn plan(home: EngineHome<'_>, EngineFiles { engines, current, services }: &EngineFiles) -> BTreeSet<String> {
    let complete = services.iter().all(|service| service.command.is_some());
    let words = services.iter().filter_map(|service| service.command.as_ref()).flatten().map(Path::new).collect::<BTreeSet<_>>();
    let uses_current = words.contains(engine_path(home).as_path());
    let selected = current.as_deref().filter(|_| uses_current);
    let known_engines = complete && (!uses_current || selected.is_some());
    engines.iter().filter(|(_, engine)| known_engines && !words.contains(engine.as_path()) && selected != Some(engine.as_path())).map(|(version, _)| version.clone()).collect()
}

pub async fn prune(home: EngineHome<'_>, engines: BTreeSet<String>) -> Result<(), NEVec<ServiceError>> {
    let (folder, session) = (home.path(Location::Directory(Directory::Engine)), home.path(Location::Log { name: SESSION_NAME }));
    let pruned = task::spawn_blocking(move || {
        let removed = engines.into_iter().map(|version| match fs_err::remove_dir_all(folder.join(version)) {
            Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(()),
            removal => removal,
        });
        removed.chain([Logs::default().rotate(&session)]).map(|step| step.map_err(ServiceError::from)).collect::<Validated<(), _>>()
    });
    pruned.await.map_err(io::Error::from).map_err(ServiceError::from)?.ok()
}
