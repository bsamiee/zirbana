use core::iter;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use futures::future::join_all;
use jiff::Timestamp;
use tokio::io::{AsyncRead, AsyncWriteExt};
use uuid::Uuid;
use zirbana_machine::Machine;
use zirbana_machine::commands::shell;
use zirbana_machine::facts::storage::{MountInfo, mount_table, mounts_of_all_namespaces};
use zirbana_machine::files::Owner;
use zirbana_terminal::process::line;

use crate::errors::{VolumeError, VolumeRefusal};
use crate::folders::{Contents, DataFolders, Folders, Permissions, Record, subpath};
use crate::ledger::{Access, Ledger};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const CATALOG: &str = ".volumes";

const TRANSFER: &str = "transfer";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) enum Depth {
    Root,
    Files,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Use {
    pub(crate) path: PathBuf,
    pub(crate) mount_point: PathBuf,
}

#[derive(Debug, Clone)]
pub(crate) struct Directory {
    pub(crate) machine: Machine,
    pub(crate) mount: PathBuf,
    pub(crate) id: Uuid,
    pub(crate) name: String,
}

impl Directory {
    pub(crate) async fn create(&self, contents: Contents, permissions: &Permissions) -> Result<Folders, VolumeError> {
        const SETTLE: &str = r#"exec sync -- "$1" "${1%/*}" "${1%/*/*}" "${1%/*/*/*}""#;
        let creating = async |record: Result<Record, VolumeRefusal>, ledger: Ledger| match record {
            Ok(record) => record.folders.ok_or_else(|| self.refused(VolumeRefusal::Removing)),
            Err(VolumeRefusal::Missing) => {
                let folders = Folders::new(contents, permissions.clone());
                let making = folders.all().into_iter().map(async |folder| {
                    self.make(folder).await?;
                    self.dress(folder, permissions, Depth::Root).await?;
                    self.machine.exec(shell(SETTLE).args([self.files(folder)])).await.map_err(VolumeError::from)
                });
                join_all(making).await.into_iter().collect::<Result<Vec<_>, _>>()?;
                let record = Record { name: self.name.clone(), created: Timestamp::now(), folders: Some(folders.clone()), transfer: None };
                ledger.save(&record, false).await.map(|()| folders)
            }
            Err(refusal) => Err(self.refused(refusal)),
        };
        Ledger::while_locked(&self.machine, &self.path(), Access::Create, creating).await
    }

    // --- [PATHS]

    pub(crate) fn path(&self) -> PathBuf { self.mount.join(CATALOG).join(self.id.to_string()) }

    pub(crate) fn folder(&self, folder: Uuid) -> PathBuf { self.path().join(folder.to_string()) }

    pub(crate) fn files(&self, folder: Uuid) -> PathBuf { self.path().join(subpath(folder)) }

    // --- [RECORD]

    pub(crate) fn refused(&self, refusal: VolumeRefusal) -> VolumeError { VolumeError::Volume { host: self.machine.host().into_owned(), mount: self.mount.clone(), name: self.name.clone(), refusal } }

    pub(crate) async fn while_locked<T, E: From<VolumeError>>(&self, access: Access, work: impl AsyncFnOnce(Record, Ledger) -> Result<T, E>) -> Result<T, E> {
        let working = async |record: Result<Record, VolumeRefusal>, ledger: Ledger| work(record.map_err(|refusal| self.refused(refusal))?, ledger).await;
        Ledger::while_locked(&self.machine, &self.path(), access, working).await
    }

    pub(crate) async fn read<F, T>(&self, select: fn(Folders) -> Option<F>, project: impl FnOnce(F) -> T) -> Result<T, VolumeError> {
        let reading = async |record: Record, _: Ledger| record.folders.and_then(select).map(project).ok_or_else(|| self.refused(VolumeRefusal::Removing));
        self.while_locked(Access::Read, reading).await
    }

    pub(crate) async fn edit<T>(&self, work: impl AsyncFnOnce(&mut Record) -> Result<T, VolumeError>) -> Result<T, VolumeError> {
        let editing = async |mut record: Record, ledger: Ledger| {
            let value = work(&mut record).await?;
            ledger.save(&record, false).await.map(|()| value)
        };
        self.while_locked(Access::Change, editing).await
    }

    pub(crate) async fn change<F, T>(&self, select: fn(&mut Folders) -> Option<&mut F>, work: impl AsyncFnOnce(&mut F) -> Result<T, VolumeError>) -> Result<T, VolumeError> {
        let changing = async |record: &mut Record| {
            let folders = record.folders.as_mut().and_then(select).ok_or_else(|| self.refused(VolumeRefusal::Removing))?;
            work(folders).await
        };
        self.edit(changing).await
    }

    // --- [TRANSFERS]

    pub(crate) async fn transfer<F, T, R, E: From<VolumeError>>(
        &self,
        select: fn(&mut Folders) -> Option<&mut F>,
        fill: impl AsyncFnOnce(Uuid) -> Result<T, E>,
        admit: impl FnOnce(&mut F, Uuid, T) -> Result<R, VolumeError>,
    ) -> Result<R, E> {
        let folder = Uuid::new_v4();
        let transferring = Box::pin(async {
            let abandoned = self.retire(Some(folder)).await?;
            drop(self.delete(abandoned).await);
            self.make(folder).await?;
            let filled = fill(folder).await?;
            self.machine.exec([Path::new("sync"), Path::new("--file-system"), Path::new("--"), &self.folder(folder)]).await.map_err(VolumeError::from)?;
            let finishing = async |record: &mut Record| {
                record.transfer.take_if(|current| *current == folder).ok_or_else(|| VolumeError::Superseded { host: self.machine.host().into_owned(), lock: self.path().join(TRANSFER) })?;
                let folders = record.folders.as_mut().and_then(select).ok_or_else(|| self.refused(VolumeRefusal::Removing))?;
                admit(folders, folder, filled)
            };
            Ok(self.edit(finishing).await?)
        });
        self.machine.while_locked(&self.path().join(TRANSFER), transferring, |failure| VolumeError::from(failure).into()).await
    }

    pub(crate) async fn sweep(&self) -> Result<(), VolumeError> { self.delete(self.retire(None).await?).await }

    async fn retire(&self, transfer: Option<Uuid>) -> Result<BTreeSet<Uuid>, VolumeError> {
        let retiring = async |record: Record, ledger: Ledger| {
            match transfer {
                Some(_) => record.folders.is_some().ok_or_else(|| self.refused(VolumeRefusal::Removing))?,
                None =>
                    if self.is_transferring(&record).await? {
                        return Ok(BTreeSet::new());
                    },
            }
            let record = Record { transfer, ..record };
            let unnamed = &ledger.folders - &record.named();
            ledger.save(&record, !unnamed.is_empty()).await.map(|()| unnamed)
        };
        self.while_locked(Access::Change, retiring).await
    }

    async fn delete(&self, folders: BTreeSet<Uuid>) -> Result<(), VolumeError> {
        const DELETE: &str = r#"cd -- "$1" && shift && exec rm -rf --one-file-system -- "$@""#;
        if folders.is_empty() {
            return Ok(());
        }
        let words = iter::once(self.path().into_os_string()).chain(folders.iter().map(|folder| OsString::from(folder.to_string())));
        Ok(self.machine.exec(shell(DELETE).args(words)).await.map(drop)?)
    }

    async fn is_transferring(&self, record: &Record) -> Result<bool, VolumeError> {
        const PROBE: &str = r#"exec 8<>"$1" || exit; flock --nonblock 8 || printf running"#;
        match record.transfer {
            None => Ok(false),
            Some(_) => Ok(!self.machine.exec(shell(PROBE).args([self.path().join(TRANSFER)])).await?.is_empty()),
        }
    }

    async fn require_no_transfer(&self, record: &Record) -> Result<(), VolumeError> { (!self.is_transferring(record).await?).ok_or_else(|| self.busy()) }

    fn busy(&self) -> VolumeError { VolumeError::Busy { host: self.machine.host().into_owned(), name: self.name.clone() } }

    // --- [USERS]

    pub(crate) async fn uses(&self, path: &Path) -> Result<BTreeSet<Use>, VolumeError> {
        let table = mount_table(&self.machine).await?;
        let place = path.ancestors().find_map(|folder| {
            let (filesystem, root) = origin(table.get(folder)?);
            Some((filesystem, root.join(path.strip_prefix(folder).ok()?)))
        });
        let uses = mounts_of_all_namespaces(&self.machine).await?.into_iter().filter_map(|mount| {
            let ((filesystem, root), (own, place)) = (origin(&mount), place.as_ref()?);
            let path = root.strip_prefix(place).ok().filter(|_| filesystem == *own)?.to_owned();
            Some(Use { path, mount_point: mount.mount_point })
        });
        Ok(uses.collect())
    }

    pub(crate) async fn require_unused(&self, path: &Path) -> Result<(), VolumeError> {
        match self.uses(path).await?.into_iter().map(|mount| mount.mount_point).collect::<BTreeSet<_>>() {
            mounts if mounts.is_empty() => Ok(()),
            mounts => Err(VolumeError::InUse { host: self.machine.host().into_owned(), path: path.to_owned(), mounts }),
        }
    }

    // --- [REMOVAL]

    pub(crate) async fn require_idle(&self) -> Result<(), VolumeError> {
        self.require_unused(&self.path()).await?;
        self.while_locked(Access::Read, async |record: Record, _: Ledger| self.require_no_transfer(&record).await).await
    }

    pub(crate) async fn remove(&self) -> Result<(), VolumeError> {
        const FORGET: &str = r#"{ rm -f -- "${1:?}/lock" && rm -rf --one-file-system -- "$1"; } 2>/dev/null || :"#;
        let removing = async |record: &mut Record| {
            self.require_no_transfer(record).await?;
            record.folders = None;
            Ok(())
        };
        self.edit(removing).await?;
        self.sweep().await?;
        Ok(self.machine.exec(shell(FORGET).args([self.path()])).await.map(drop)?)
    }

    // --- [CONTENTS]

    async fn make(&self, folder: Uuid) -> Result<(), VolumeError> { Ok(self.machine.exec([Path::new("mkdir"), Path::new("--"), &self.folder(folder), &self.files(folder)]).await.map(drop)?) }

    pub(crate) async fn dress(&self, folder: Uuid, Permissions { owner, mode }: &Permissions, depth: Depth) -> Result<(), VolumeError> {
        const DRESS: &str = r#"
            set -e
            case $2 in
                '') ;;
                *:*) chown "$4" -- "$2" "$1";;
                *) chown "$4" -- "$2:$(id -g -- "$2" 2>/dev/null || echo 0)" "$1";;
            esac
            test -z "$3" || chmod -- "$3" "$1""#;
        let reach = match depth {
            Depth::Root => "-h",
            Depth::Files => "-hR",
        };
        let words = [self.files(folder).into_os_string(), owner.as_ref().map_or_default(Owner::to_string).into(), mode.map_or_default(|mode| format!("{mode:o}")).into(), reach.into()];
        Ok(self.machine.exec(shell(DRESS).args(words)).await.map(drop)?)
    }

    pub(crate) async fn imitate(&self, folder: Uuid, template: Uuid) -> Result<(), VolumeError> {
        const IMITATE: &str = r#"chown --reference="$2" -- "$1" && exec chmod --reference="$2" -- "$1""#;
        Ok(self.machine.exec(shell(IMITATE).args([self.files(folder), self.files(template)])).await.map(drop)?)
    }

    pub(crate) async fn unpack(&self, folder: Uuid, archive: impl AsyncRead) -> Result<String, VolumeError> {
        const EXTRACT: &str =
            r#"chmod g-s -- "$1" && exec tar --extract --file=- --directory="$1" --numeric-owner --same-owner --same-permissions --acls --xattrs --xattrs-include='*' --warning=no-timestamp"#;
        let command = shell(EXTRACT).args([self.files(folder)]);
        let output = self.machine.open(&command).await?.output(archive).await?;
        let remarks = String::from_utf8_lossy(output.stderr.trim_ascii_end()).into_owned();
        Ok(self.machine.require_success(output, line(&command)).map(|_| remarks)?)
    }
}

// --- [CAPTURES]

#[derive(Debug)]
pub struct Capture {
    pub(crate) machine: Machine,
    pub(crate) path: PathBuf,
    pub(crate) snapshot: Option<(Directory, Uuid)>,
}

impl Capture {
    pub async fn read(&self) -> Result<impl AsyncRead + Send + Unpin + use<>, VolumeError> {
        const ARCHIVE: &str = r#"exec tar --create --file=- --directory="$1" --numeric-owner --acls --xattrs --sparse ."#;
        let mut archive = self.machine.hold(shell(ARCHIVE).args([&self.path])).await?;
        drop(archive.shutdown().await);
        Ok(archive)
    }

    pub async fn discard(self) -> Result<(), VolumeError> {
        let Some((directory, id)) = self.snapshot else { return Ok(()) };
        let discarding = async |folders: &mut DataFolders| {
            folders.snapshots.remove(&id);
            Ok(())
        };
        directory.change(Folders::try_as_data_mut, discarding).await?;
        directory.sweep().await
    }
}

// --- [RESTORATIONS]

#[derive(Debug)]
pub struct Restoration<'volume, Volume> {
    pub id: Uuid,
    pub(crate) volume: &'volume Volume,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn origin(mount: &MountInfo) -> (String, PathBuf) {
    match mount.mount_source.as_deref() {
        Some(source) if mount.fs_type.starts_with("nfs") => (String::new(), source.into()),
        Some(_) | None => (mount.majmin.clone(), mount.root.as_str().into()),
    }
}
