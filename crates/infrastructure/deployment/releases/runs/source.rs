use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::{io, sync::Arc};

use futures::future::{join_all, join3};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_with::{Bytes, serde_as};
use tempfile::TempDir;
use tokio::task::spawn_blocking;
use uuid::Uuid;
use zirbana::daemon::Binary;
use zirbana::environment;
use zirbana::errors::Site;
use zirbana::project::Document;
use zirbana_build::{ArchivedTree, WorkingTree};
use zirbana_filesystem::existing;
use zirbana_state::{Blob, Partition, Scope};

use crate::DeploymentError;
use crate::definition::target::Target;
use crate::host::{Host, Sql};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum Source {
    Local { folder: PathBuf },
    Portable { archive: Blob },
}

#[derive(Serialize, Deserialize)]
struct Archive {
    tree: ArchivedTree,
    sql: Sql,
    programs: Programs,
}

#[serde_as]
#[derive(Serialize, Deserialize)]
struct Programs(#[serde_as(as = "BTreeMap<_, Bytes>")] BTreeMap<PathBuf, Vec<u8>>);

impl Programs {
    async fn capture(root: &Path, environment: Option<&environment::Environment>) -> Result<Self, DeploymentError> {
        let uploads = environment.into_iter().flat_map(|named| &named.daemons).filter_map(|daemon| match &daemon.binary {
            Binary::File(path) if path.is_relative() => Some((daemon, path)),
            Binary::File(_) | Binary::Present => None,
        });
        let reading = uploads.map(async |(daemon, path)| {
            let is_inside = path.components().all(|part| matches!(part, Component::Normal(_) | Component::CurDir));
            is_inside.ok_or_else(|| Site::from(&daemon.id).keys(&["binary", "file"]).refuse("leads out of the project, and a run in a named environment takes its inputs from the project alone"))?;
            let bytes = existing(fs_err::tokio::read(root.join(path)).await).map_err(|error| DeploymentError::from(error).at(&daemon.id))?;
            Ok::<_, DeploymentError>(bytes.map(|bytes| (path.clone(), bytes)))
        });
        DeploymentError::collected(join_all(reading).await).map(|programs| Self(programs.into_iter().flatten().collect()))
    }

    async fn place(self, root: &Path) -> io::Result<()> {
        let placing = self.0.into_iter().map(async |(path, bytes)| {
            let path = root.join(path);
            fs_err::tokio::create_dir_all(path.parent().unwrap_or(root)).await?;
            fs_err::tokio::write(path, bytes).await
        });
        join_all(placing).await.into_iter().collect()
    }
}

pub(super) enum Checkout {
    Local,
    Staged { folder: TempDir, sql: Arc<Sql>, archive: Blob },
}

impl Checkout {
    pub(super) fn host(&self, host: &Host) -> Host {
        match self {
            Self::Local => host.clone(),
            Self::Staged { folder, sql, archive } => Host { sql: Some(Arc::clone(sql)), retained: Some(archive.clone()), ..host.staged(folder.path().to_path_buf()) },
        }
    }
}

impl Source {
    pub(super) async fn capture(runs: &Partition, target: &Target, host: &Host, document: &Document) -> Result<Self, DeploymentError> {
        match target {
            Target::Local => Ok(Self::Local { folder: host.root.clone() }),
            Target::Named(name) => {
                let source = async { WorkingTree::read(&host.root, None).await?.archive().await };
                let named = document.environment(name);
                let apps = document.apps.iter().filter(|app| named.is_none_or(|environment| environment.runs(&app.id)));
                let (tree, sql, programs) = join3(source, Sql::capture(host, apps, |_| true), Programs::capture(&host.root, named)).await;
                let (tree, programs) = (tree?, programs?);
                let packing = spawn_blocking(move || {
                    let mut bytes = Vec::new();
                    ciborium::into_writer(&Archive { tree, sql, programs }, &mut bytes).map_err(io::Error::other)?;
                    Ok::<_, io::Error>(bytes)
                });
                let packed = packing.await.map_err(io::Error::other)??;
                let checkout = Uuid::new_v4();
                let claim = runs.claim::<Uuid, Timestamp>(Scope::write([checkout]), &host.claimant("retain a checkout")).await?;
                let saved = claim.attachments(&checkout).save(packed).await.map_err(DeploymentError::from);
                let archive = DeploymentError::cleaned(saved, claim.release().await.map_err(DeploymentError::from))?;
                Ok(Self::Portable { archive })
            }
        }
    }

    pub(super) async fn open(&self, runs: &Partition, host: &Host) -> Result<Checkout, DeploymentError> {
        match self {
            Self::Local { folder } => {
                (host.root == *folder).ok_or_else(|| DeploymentError::Destination { name: folder.display().to_string(), reason: "resume this local run from its original checkout".to_owned() })?;
                Ok(Checkout::Local)
            }
            Self::Portable { archive } => {
                let bytes = runs.open(archive).await?;
                let Archive { tree, sql, programs } = spawn_blocking(move || ciborium::from_reader(bytes.as_slice())).await.map_err(io::Error::other)?.map_err(io::Error::other)?;
                let folder = tree.materialize().await?;
                programs.place(folder.path()).await?;
                Ok(Checkout::Staged { folder, sql: Arc::new(sql), archive: archive.clone() })
            }
        }
    }
}
