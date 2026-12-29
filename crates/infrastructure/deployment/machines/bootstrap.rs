use core::{iter, num::NonZero};
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use futures::future::join_all;
use itertools::Itertools;
use nonempty_collections::NEVec;
use oci_spec::image::Arch;
use zirbana::names::Name;
use zirbana_machine::Machine;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::files::Content;
use zirbana_service_manager::plan::Plan;
use zirbana_service_manager::supervision::{Period, Scope};
use zirbana_service_manager::{Schedule, Service, ServiceError, ServiceId, ServiceManager, Timing};

use super::daemons::{manager, service_name};
use crate::DeploymentError;
use crate::accounts::suppliers::unsupported_by;
use crate::host::Host;
use crate::host::engine::Release;
use crate::host::paths::{EngineHome, Location, path_digest};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct Destination {
    pub(crate) home: PathBuf,
    pub(crate) architecture: Arch,
}

impl Destination {
    pub(crate) async fn read(machine: &Machine, target: &Name) -> Result<Self, DeploymentError> {
        let answered = machine.exec(shell(r#"printf '%s\n' "$HOME"; exec uname -sm"#, [""; 0]), &[], Privilege::User).await?;
        let read = || {
            let (home, platform) = str::from_utf8(&answered).ok()?.split_once('\n')?;
            let architecture = zirbana_machine::facts::architecture(platform.trim_ascii().strip_prefix("Linux ")?);
            Some(Self { home: PathBuf::from(home), architecture }).filter(|destination| destination.home.is_absolute())
        };
        read().ok_or_else(|| unsupported_by(target, format!("needs a Linux home and a released engine architecture, got {:?}", String::from_utf8_lossy(&answered))))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Installation {
    pub scope: Scope,
    pub engine: Option<String>,
    pub timer: Plan,
}

impl Installation {
    async fn observe(services: &ServiceManager, release: &Release, scope: Scope) -> Result<Self, NEVec<ServiceError>> {
        let home = EngineHome::new(scope, &services.home);
        let (name, timer) = (cleanup_name(home), [timer(home)?]);
        let is_current = release.is_at(&engine_path(home), &services.machine, scope.into()).await.map_err(ServiceError::from)?;
        Ok(Self { scope, engine: (!is_current).then(|| release.version.clone()), timer: services.plan(&name, &timer, &services.observe(&name, &timer).await?)? })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn engine_path(home: EngineHome<'_>) -> PathBuf { home.path(Location::CurrentEngine) }

pub(crate) fn cleanup_name(home: EngineHome<'_>) -> String { service_name(&format!("prune.{}", path_digest(&home.path(Location::Data)))) }

pub fn timer(home: EngineHome<'_>) -> Result<Service, ServiceError> {
    const INTERVAL: Period = Period::from_mins(15).unwrap();
    let text = |path: &Path| path.to_str().map(str::to_owned).ok_or_else(|| ServiceError::from(io::Error::new(io::ErrorKind::InvalidFilename, path.display().to_string())));
    let engine = engine_path(home);
    let selection = match home {
        EngineHome::User(folder) => vec!["--home".to_owned(), text(folder)?],
        EngineHome::System => vec!["--system".to_owned()],
    };
    Ok(Service {
        id: ServiceId::new(cleanup_name(home), home.scope()),
        program: text(&engine)?,
        arguments: iter::once("prune".to_owned()).chain(selection).collect(),
        while_exists: Some(engine),
        schedule: Some(Schedule { timing: Timing::Interval(INTERVAL), within: INTERVAL.into() }),
        background: true,
        ..
    })
}

pub(crate) async fn installations(host: &Host, scopes: &BTreeSet<Scope>) -> Result<Vec<Installation>, NEVec<ServiceError>> {
    if scopes.is_empty() {
        return Ok(Vec::new());
    }
    let (services, release) = (manager(Machine::Local, &host.home), host.engine.own_release().await.map_err(ServiceError::from)?);
    let observed = scopes.iter().map(async |&scope| Installation::observe(&services, &release, scope).await);
    let (planned, failed): (Vec<_>, Vec<_>) = join_all(observed).await.into_iter().partition_result();
    NEVec::try_from_vec(failed.into_iter().flatten().collect()).map_or(Ok(planned), Err)
}

pub(crate) async fn while_locked<T>(machine: &Machine, home: EngineHome<'_>, work: impl Future<Output = Result<T, DeploymentError>>) -> Result<T, DeploymentError> {
    machine.while_locked(&home.path(Location::InstallLock), home.scope().into(), work, DeploymentError::from).await
}

pub(crate) async fn install(services: &ServiceManager, release: &Release, scopes: &BTreeSet<Scope>) -> Result<(), DeploymentError> {
    let machine = &services.machine;
    for &scope in scopes {
        let home = EngineHome::new(scope, &services.home);
        let installing = async {
            services.recover(&cleanup_name(home), NonZero::<usize>::MIN).await?;
            let Installation { engine, timer, .. } = Installation::observe(services, release, scope).await?;
            if let Some(version) = engine {
                release.place(machine, &home.path(Location::Engine { version: &version }), scope.into()).await?;
                machine.place([(home.path(Location::CurrentVersion), Content::Link(version.into()))], scope.into()).await?;
            }
            Ok(services.apply(&timer, NonZero::<usize>::MIN).await?)
        };
        while_locked(machine, home, installing).await?;
    }
    Ok(())
}
