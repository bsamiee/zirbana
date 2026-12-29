use core::num::NonZero;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::Path;

use futures::future::join_all;
use zirbana_build::{Build, Development};
use zirbana_docker::containers::{Revision, name_of};
use zirbana_docker::{Docker, Project};
use zirbana_filesystem::existing;
use zirbana_filesystem::locks::{Access, Condition, Lock};

use super::workloads::revisions;
use crate::DeploymentError;
use crate::development::cleanup::entries;
use crate::errors::both;
use crate::host::paths::{EngineHome, Location};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct LockedRevision {
    pub revision: Revision,
    _locks: Vec<Lock>,
}

#[derive(Clone, Copy)]
pub(crate) struct Archives<'run> {
    pub home: EngineHome<'run>,
    pub project: &'run Project,
}

impl Archives<'_> {
    pub(super) async fn revision(self, development: &Development, build: &Build<'_>) -> Result<LockedRevision, DeploymentError> {
        let folder = self.home.path(Location::Revisions { project: &self.project.name });
        fs_err::tokio::create_dir_all(&folder).await?;
        loop {
            let revision = development.revision(&folder, build).await?;
            let archives = development.archives().map(|digest| Revision::new(&folder, digest.clone()).archive);
            let locks = join_all(archives.map(|archive| Lock::acquire_if_async(archive, Access::Shared, Condition::Exists))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
            if let [Some(_), ..] = locks.as_slice() {
                break Ok(LockedRevision { revision, _locks: locks.into_iter().flatten().collect() });
            }
        }
    }

    pub(crate) async fn discard_unneeded(self, docker: &Docker, bound: NonZero<usize>) -> Result<(), DeploymentError> {
        let observing = async { Ok::<_, DeploymentError>(docker.observe_project(self.project, bound).await?) };
        let (observed, registered) = tokio::join!(observing, revisions(self.home, self.project));
        let (observed, registered) = both(observed, registered)?;
        let running = observed.containers.iter().filter_map(name_of).filter_map(|name| observed.revision(name));
        let needed = running.chain(&registered).map(|digest| digest.digest().to_owned()).collect::<BTreeSet<_>>();
        let is_unneeded = |archive: &Path| archive.extension() == Some(OsStr::new("tar")) && archive.file_stem().and_then(OsStr::to_str).is_some_and(|digest| !needed.contains(digest));
        let archives = entries(self.home.path(Location::Revisions { project: &self.project.name })).await?;
        let removing = archives.into_iter().map(|(archive, _)| archive).filter(|archive| is_unneeded(archive)).map(async |archive| {
            let Some(_lock) = Lock::acquire_if_async(archive.as_path(), Access::Exclusive, Condition::ExistsAndFree).await? else { return Ok(()) };
            existing(fs_err::tokio::remove_file(&archive).await).map(drop)
        });
        DeploymentError::all(join_all(removing).await.into_iter().filter_map(Result::err).map(DeploymentError::from))
    }
}
