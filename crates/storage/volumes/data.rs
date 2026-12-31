use core::mem;
use core::pin::{Pin, pin};
use core::time::Duration;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use tokio::io::AsyncRead;
use tokio::time::{Instant, timeout};
use uuid::Uuid;
use zirbana_machine::commands::shell;
use zirbana_machine::{Machine, MachineError};

use crate::directory::{Capture, Depth, Directory, Restoration};
use crate::errors::{Look, VolumeError, VolumeRefusal};
use crate::folders::{DataFolders, Folders, Permissions, Record, Restored};
use crate::ledger::{Access, Ledger};
use crate::mounts::{Mount, identity};
use crate::trees::{Attributes, Basis, Copied, Tree, Writers, clones};

// --- [VALUES] --------------------------------------------------------------------------

const FORMER: &str = "former";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [VOLUMES]

#[derive(Debug, Clone)]
pub struct Data {
    pub(crate) directory: Directory,
    pub(crate) folder: Uuid,
}

impl Data {
    pub const fn folder(&self) -> Uuid { self.folder }

    pub fn path(&self) -> PathBuf { self.directory.files(self.folder) }

    pub fn tree(&self) -> Tree { Tree::new(self.directory.machine.clone(), self.path()) }

    pub const fn restoration(&self, id: Uuid) -> Restoration<'_, Self> { Restoration { id, volume: self } }

    pub fn snapshots(&self) -> Snapshots<'_> { Snapshots { data: self, site: self.directory.clone() } }

    pub async fn empty(&self) -> Result<Self, VolumeError> {
        let Self { directory, .. } = self;
        let current = directory.read(Folders::try_as_data, |folders| folders.current).await?;
        directory.require_unused(&directory.files(current)).await?;
        let admit = |folders: &mut DataFolders, folder, ()| {
            let former = mem::replace(&mut folders.current, folder);
            (former == current).ok_or_else(|| VolumeError::Changed { host: directory.machine.host().into_owned(), path: directory.files(current) })?;
            Ok(Self { directory: directory.clone(), folder })
        };
        let emptied = directory.transfer(Folders::try_as_data_mut, async |folder| directory.imitate(folder, current).await, admit).await;
        drop(directory.sweep().await);
        emptied
    }

    pub async fn permit(&self, permissions: &Permissions) -> Result<(), VolumeError> {
        let permitting = async |folders: &mut DataFolders| {
            folders.permissions = permissions.clone();
            Ok(folders.current)
        };
        let current = self.directory.change(Folders::try_as_data_mut, permitting).await?;
        self.directory.dress(current, permissions, Depth::Root).await
    }

    // --- [MACHINE]

    pub async fn assign(&self) -> Result<(), VolumeError> {
        let own = identity(&self.directory.machine).await?;
        self.give(|_| Some(own)).await.map(drop)
    }

    pub async fn claim(&self) -> Result<bool, VolumeError> {
        let own = identity(&self.directory.machine).await?;
        self.give(|assigned| assigned.or(Some(own))).await.map(|assigned| assigned == Some(own))
    }

    pub async fn unassign(&self) -> Result<(), VolumeError> { self.give(|_| None).await.map(drop) }

    async fn give(&self, choose: impl FnOnce(Option<Uuid>) -> Option<Uuid>) -> Result<Option<Uuid>, VolumeError> {
        let giving = async |folders: &mut DataFolders| {
            folders.machine = choose(folders.machine);
            Ok(folders.machine)
        };
        self.directory.change(Folders::try_as_data_mut, giving).await
    }
}

// --- [SNAPSHOTS]

#[derive(Debug)]
pub struct Snapshots<'data> {
    data: &'data Data,
    site: Directory,
}

impl Snapshots<'_> {
    pub fn at_server(self, server: &Machine, export: &Path) -> Self { Self { site: Directory { machine: server.root(), mount: export.to_owned(), ..self.site }, ..self } }

    // --- [CAPTURE]

    pub async fn capture<E: From<VolumeError>>(&self, id: Uuid, writers: &[(&Machine, &Mount)], limit: Duration, within: Duration, pausing: impl Future<Output = Result<(), E>>) -> Result<Capture, E> {
        if let Some(folder) = self.data.directory.read(Folders::try_as_data, |folders| folders.snapshots.get(&id).copied()).await? {
            return Ok(self.captured(id, folder));
        }
        let mut pausing = pin!(pausing);
        let captured = match self.pass(id, writers, limit, within, pausing.as_mut()).await? {
            Err(_) => self.pass(id, writers, limit, within, pausing).await?,
            captured => captured,
        };
        captured.map_err(|look| self.slow(limit, Some(look)).into())
    }

    async fn pass<E: From<VolumeError>>(
        &self,
        id: Uuid,
        writers: &[(&Machine, &Mount)],
        limit: Duration,
        within: Duration,
        pausing: Pin<&mut impl Future<Output = Result<(), E>>>,
    ) -> Result<Result<Capture, Look>, E> {
        const CLONE: &str = r#"cp -a --reflink=always -T -- "$1" "$2" && exec sync --file-system -- "$2""#;
        let Self { data: Data { directory, .. }, site } = self;
        let fill = async |folder: Uuid| {
            let (current, former) = directory.read(Folders::try_as_data, |folders| (folders.current, folders.copy)).await?;
            let (source, target) = (Tree::new(site.machine.clone(), site.files(current)), site.files(folder));
            if clones(&site.machine, &target).await? {
                pausing.await?;
                let cloning = async {
                    Writers::Stopped(writers).flush().await?;
                    Ok::<_, VolumeError>(site.machine.exec(shell(CLONE).args([source.path(), &target])).await.map(drop)?)
                };
                timeout(limit, cloning).await.map_err(|_| self.slow(limit, None))??;
                return Ok((None, Ok(())));
            }
            let started = Instant::now();
            let Copied { files, attributes, .. } = source.copy(&target, former.map(|former| Basis::Linked(site.files(former))), Attributes::ALL, Writers::Running, within).await?;
            let look = Look { files, took: started.elapsed() };
            if look.took > limit {
                return Ok((Some(folder), Err(look)));
            }
            pausing.await?;
            timeout(limit, source.copy(&target, None, attributes, Writers::Stopped(writers), within)).await.map_err(|_| self.slow(limit, Some(look)))??;
            Ok::<_, E>((Some(folder), Ok(())))
        };
        let admit = |folders: &mut DataFolders, folder, (copy, passed): (Option<Uuid>, Result<(), Look>)| {
            folders.copy = copy.or(folders.copy);
            Ok(passed.map(|()| {
                folders.snapshots.insert(id, folder);
                self.captured(id, folder)
            }))
        };
        directory.transfer(Folders::try_as_data_mut, fill, admit).await
    }

    fn captured(&self, id: Uuid, folder: Uuid) -> Capture {
        let Self { data, site } = self;
        Capture { machine: site.machine.clone(), path: site.files(folder), snapshot: Some((data.directory.clone(), id)) }
    }

    fn slow(&self, limit: Duration, look: Option<Look>) -> VolumeError { VolumeError::Slow { host: self.site.machine.host().into_owned(), name: self.data.directory.name.clone(), limit, look } }

    // --- [RETENTION]

    pub async fn list(&self) -> Result<BTreeMap<Uuid, Capture>, VolumeError> {
        let snapshots = self.data.directory.read(Folders::try_as_data, |folders| folders.snapshots).await?;
        Ok(snapshots.into_iter().map(|(id, folder)| (id, self.captured(id, folder))).collect())
    }
}

// --- [RESTORATIONS]

impl Restoration<'_, Data> {
    pub async fn former(&self) -> Result<Option<PathBuf>, VolumeError> {
        match self.restored().await? {
            Some(Restored::Installed { former }) => Ok(Some(self.volume.directory.files(former))),
            Some(Restored::Copied(_) | Restored::Staged(_)) | None => Ok(None),
        }
    }

    pub async fn stage(&self, archive: impl AsyncRead) -> Result<String, VolumeError> {
        let directory = &self.volume.directory;
        if self.restored().await?.is_some_and(Restored::is_complete) {
            return Ok(String::new());
        }
        self.receive(async |folder| directory.unpack(folder, archive).await.map(|remarks| (None, remarks)), Restored::Staged).await
    }

    pub async fn copy(&self, source: &Path, writers: Writers<'_>, within: Duration) -> Result<String, VolumeError> {
        let directory = &self.volume.directory;
        let (current, restored, attributes) = directory.read(Folders::try_as_data, |folders| (folders.current, folders.restorations.get(&self.id).copied(), folders.attributes)).await?;
        let present = directory.files(current);
        let basis = match restored {
            Some(Restored::Staged(_) | Restored::Installed { .. }) => return Ok(String::new()),
            Some(Restored::Copied(former)) => Some(Basis::Linked(directory.files(former))),
            None => directory.uses(&present).await?.is_empty().then_some(Basis::Copied(present)),
        };
        let source = Tree::new(directory.machine.clone(), source);
        let (attributes, restored): (_, fn(Uuid) -> Restored) = match writers {
            Writers::Running => (Attributes::ALL, Restored::Copied),
            Writers::Stopped(_) => (attributes, Restored::Staged),
        };
        let copying = async |folder| source.copy(&directory.files(folder), basis, attributes, writers, within).await.map(|copied| (Some(copied.attributes), copied.remarks));
        self.receive(copying, restored).await
    }

    async fn receive(&self, fill: impl AsyncFnOnce(Uuid) -> Result<(Option<Attributes>, String), VolumeError>, restored: fn(Uuid) -> Restored) -> Result<String, VolumeError> {
        let directory = &self.volume.directory;
        let admit = |folders: &mut DataFolders, folder, (attributes, remarks): (Option<Attributes>, String)| {
            folders.attributes = attributes.unwrap_or(folders.attributes);
            let present = folders.restorations.entry(self.id).or_insert_with(|| restored(folder));
            if !present.is_complete() {
                *present = restored(folder);
            }
            Ok(remarks)
        };
        let received = directory.transfer(Folders::try_as_data_mut, fill, admit).await;
        drop(directory.sweep().await);
        received
    }

    pub async fn install(&self) -> Result<Data, VolumeError> {
        let directory = &self.volume.directory;
        let installing = async |folders: &mut DataFolders| {
            match folders.restorations.get(&self.id) {
                Some(Restored::Copied(_)) | None => return Err(VolumeError::Unstaged { id: self.id }),
                Some(Restored::Installed { .. }) => (),
                Some(&Restored::Staged(folder)) => {
                    directory.require_unused(&directory.files(folders.current)).await?;
                    directory.dress(folder, &folders.permissions, Depth::Root).await?;
                    folders.restorations.insert(self.id, Restored::Installed { former: folders.current });
                    folders.current = folder;
                }
            }
            Ok(Data { directory: directory.clone(), folder: folders.current })
        };
        directory.change(Folders::try_as_data_mut, installing).await
    }

    pub async fn replace(&self) -> Result<(), VolumeError> {
        const EXCHANGE: &str = r#"
            set -e
            test -e "$3" || mv -T -- "$1" "$3"
            test -e "$1" || mv -T -- "$2" "$1"
            exec sync --file-system -- "$1""#;
        const RETURN: &str = r#"test ! -e "$1" || mv -T -- "$1" "$2""#;
        let directory = &self.volume.directory;
        let replacing = async |folders: &mut DataFolders| {
            let (present, held) = (directory.files(folders.current), directory.folder(folders.current).join(FORMER));
            match folders.restorations.get(&self.id) {
                Some(Restored::Copied(_)) | None => Err(VolumeError::Unstaged { id: self.id }),
                Some(&Restored::Installed { former }) => Ok((held, directory.files(former))),
                Some(&Restored::Staged(folder)) => {
                    directory.require_unused(&present).await?;
                    let staged = directory.files(folder);
                    directory.machine.exec(shell(EXCHANGE).args([&present, &staged, &held])).await?;
                    directory.dress(folders.current, &folders.permissions, Depth::Root).await?;
                    folders.restorations.insert(self.id, Restored::Installed { former: folder });
                    Ok((held, staged))
                }
            }
        };
        let (held, former) = directory.change(Folders::try_as_data_mut, replacing).await?;
        Ok(directory.machine.exec(shell(RETURN).args([&held, &former])).await.map(drop)?)
    }

    pub async fn discard(&self) -> Result<(), VolumeError> {
        let directory = &self.volume.directory;
        let discarding = async |folders: &mut DataFolders| {
            folders.restorations.remove(&self.id);
            Ok(())
        };
        directory.change(Folders::try_as_data_mut, discarding).await?;
        directory.sweep().await
    }

    async fn restored(&self) -> Result<Option<Restored>, VolumeError> { self.volume.directory.read(Folders::try_as_data, |folders| folders.restorations.get(&self.id).copied()).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Mount {
    pub async fn while_assigned<T>(&self, machine: &Machine, volume: Uuid, within: Duration, work: impl Future<Output = T>) -> Result<Option<T>, VolumeError> {
        let machine = machine.root();
        let own = identity(&machine).await?;
        let directory = Directory { machine: machine.clone(), mount: self.path.clone(), id: volume, name: volume.to_string() };
        let working = async |record: Record, _: Ledger| match record.folders.ok_or_else(|| directory.refused(VolumeRefusal::Removing))? {
            Folders::Data(DataFolders { machine: Some(assigned), .. }) if assigned == own => Ok(Some(work.await)),
            Folders::Data(_) | Folders::Versions(_) => Ok(None),
        };
        let assigned = async {
            self.filesystem(&machine).await?;
            directory.while_locked(Access::Read, working).await
        };
        timeout(within, assigned).await.map_err(|_| MachineError::Timeout { host: machine.host().into_owned(), operation: format!("the use of volume {volume}") })?
    }
}
