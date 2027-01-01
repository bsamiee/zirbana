use core::mem;
use core::time::Duration;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use tokio::io::AsyncRead;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_machine::commands::shell;
use zirbana_machine::{Machine, MachineError};

use crate::catalog::Volume;
use crate::directory::{Access, Directory, Ledger, Use};
use crate::errors::{VolumeError, VolumeRefusal};
use crate::folders::{Data, Direction, Record, Restored};
use crate::mounts::{Mount, Source, identity};
use crate::trees::{Basis, Depth, Pause, Tree};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Volume<Data> {
    pub fn path(&self) -> PathBuf { self.directory.files(self.contents.current) }
    pub fn tree(&self) -> Tree { self.directory.tree(self.contents.current) }
    pub async fn uses(&self) -> Result<BTreeSet<Use>, VolumeError> { self.directory.uses(&self.path()).await }

    // --- [CAPTURE]

    pub async fn capture<E: From<VolumeError>>(&mut self, id: Uuid, pause: Pause<'_>, pausing: impl Future<Output = Result<(), E>>) -> Result<Tree, E> {
        let capturing = async |volume: &mut Self, folder: Uuid| {
            let (present, stage) = (volume.tree(), volume.directory.tree(folder));
            let copying = async |source: Tree| {
                if stage.clones().await? {
                    pausing.await?;
                    let cloning = async {
                        pause.flush().await?;
                        source.reflink(&stage, &[]).await?;
                        stage.flush().await
                    };
                    let slow = |_| source.refused(VolumeRefusal::Slow { limit: pause.limit, look: None });
                    return Ok(timeout(pause.limit, cloning).await.map_err(slow)??);
                }
                let basis = volume.contents.basis.map(|basis| Basis::Linked(volume.directory.tree(basis).path));
                let keeping = |record: &mut Record<Data>| {
                    record.contents.basis = Some(folder);
                    record.require_transfer(folder)
                };
                source.copy_at_standstill(&stage, basis, volume.change(keeping), pause, pausing).await.map(drop)
            };
            present.while_open(copying).await
        };
        let admit = |data: &mut Data, folder, ()| {
            data.captures.insert(id, folder);
            folder
        };
        self.settle(|_| false).await?;
        let folder = self.transfer(Direction::Outbound, |data| data.captures.get(&id).copied(), capturing, admit).await?;
        Ok(self.directory.tree(folder))
    }

    // --- [STAGING]

    pub async fn stage(&mut self, id: Uuid, archive: impl AsyncRead) -> Result<String, VolumeError> {
        self.receive(id, async |volume: &mut Self, folder: Uuid| Ok((volume.directory.tree(folder).unpack(archive).await?, Restored::Staged(folder)))).await
    }

    pub async fn copy<E: From<VolumeError>>(&mut self, id: Uuid, source: &Path, pause: Pause<'_>, pausing: impl Future<Output = Result<(), E>>) -> Result<String, E> {
        let copying = async |volume: &mut Self, folder: Uuid| {
            let directory = volume.directory.clone();
            let [source, present, stage] = [source, &volume.path(), &directory.files(folder)].map(|path| Tree::new(directory.machine.clone(), path));
            let copying = async |present: Tree| {
                let basis = match volume.contents.restorations.get(&id) {
                    Some(Restored::Copied(former)) => Some(Basis::Linked(directory.files(*former))),
                    _ if !directory.uses(present.path()).await?.is_empty() => None,
                    _ if stage.clones().await? => present.reflink(&stage, &["--no-preserve=links"]).await.map(|()| None)?,
                    Some(Restored::Staged(_) | Restored::Installed { .. }) | None => Some(Basis::Copied(present.files().to_owned())),
                };
                let keeping = |record: &mut Record<Data>| {
                    record.contents.restorations.insert(id, Restored::Copied(folder));
                    record.require_transfer(folder)
                };
                source.copy_at_standstill(&stage, basis, volume.change(keeping), pause, pausing).await
            };
            Ok((present.while_open(copying).await?, Restored::Staged(folder)))
        };
        self.receive(id, copying).await
    }

    pub async fn empty(&mut self, id: Uuid) -> Result<(), VolumeError> {
        const IMITATE: &str = r#"chown --reference="$2" -- "$1" && exec chmod --reference="$2" -- "$1""#;
        let emptying = async |volume: &mut Self, folder: Uuid| {
            let stage = volume.directory.tree(folder);
            stage.machine.exec(shell(IMITATE).args([&stage.path, &volume.tree().path])).await?;
            Ok((String::new(), Restored::Staged(folder)))
        };
        self.receive(id, emptying).await.map(drop)
    }

    async fn receive<E: From<VolumeError>>(&mut self, id: Uuid, fill: impl AsyncFnOnce(&mut Self, Uuid) -> Result<(String, Restored), E>) -> Result<String, E> {
        let staged = |data: &mut Data| matches!(data.restorations.get(&id), Some(Restored::Staged(_) | Restored::Installed { .. })).then(String::new);
        let admit = |data: &mut Data, _, (remarks, restored)| {
            data.restorations.insert(id, restored);
            remarks
        };
        self.settle(|_| false).await?;
        self.transfer(Direction::Inbound, staged, fill, admit).await
    }

    // --- [INSTALLATION]

    pub async fn install(&mut self, id: Uuid) -> Result<PathBuf, VolumeError> {
        const EXCHANGE: &str = r#"mv -T -- "$1" "$3" && mv -T -- "$2" "$1" && exec sync --file-system -- "$1""#;
        let installing = async |directory: &Directory, record: &mut Record<Data>| {
            let data = &mut record.contents;
            directory.settle(data, |_| true).await?;
            let folder = match data.restorations.get(&id) {
                Some(Restored::Staged(folder)) => *folder,
                Some(Restored::Installed { .. }) => return Ok(()),
                Some(Restored::Copied(_)) | None => return Err(directory.refused(VolumeRefusal::Unstaged(id))),
            };
            let present = directory.files(data.current);
            directory.require_unused(&present).await?;
            let former = match &directory.mount.source {
                Source::Device(_) => {
                    directory.machine.exec(shell(EXCHANGE).args([&present, &directory.files(folder), &directory.aside(data, id)])).await?;
                    folder
                }
                Source::Nfs(_) => mem::replace(&mut data.current, folder),
            };
            directory.tree(data.current).dress(&data.permissions, Depth::Root).await?;
            data.restorations.insert(id, Restored::Installed { former });
            Ok::<_, VolumeError>(())
        };
        let installed = self.edit(installing).await.map(drop);
        let settled = self.settle(|open| *open == id).await;
        installed.and(settled).map(|()| self.path())
    }

    pub fn former(&self, id: Uuid) -> Option<PathBuf> {
        match self.contents.restorations.get(&id)? {
            Restored::Installed { former } => Some(self.directory.files(*former)),
            Restored::Copied(_) | Restored::Staged(_) => None,
        }
    }

    async fn settle(&mut self, is_required: impl Fn(&Uuid) -> bool) -> Result<(), VolumeError> {
        self.edit(async |directory: &Directory, record: &mut Record<Data>| directory.settle(&record.contents, is_required).await).await.map(drop)
    }

    // --- [RETENTION]

    pub async fn discard(&mut self, id: Uuid) -> Result<(), VolumeError> {
        let discarding = async |directory: &Directory, record: &mut Record<Data>| {
            directory.settle(&record.contents, |open| *open == id).await?;
            record.contents.captures.remove(&id);
            record.contents.restorations.remove(&id);
            Ok::<_, VolumeError>(())
        };
        let ((), unnamed) = self.edit(discarding).await?;
        self.directory.delete(&unnamed).await
    }

    // --- [MACHINES]

    pub async fn assign(&mut self) -> Result<(), VolumeError> { self.hand_over(|_, own| Some(own)).await.map(drop) }
    pub async fn claim(&mut self) -> Result<bool, VolumeError> { self.hand_over(|holder, own| holder.or(Some(own))).await }
    pub async fn unassign(&mut self) -> Result<(), VolumeError> { self.hand_over(|_, _| None).await.map(drop) }

    async fn hand_over(&mut self, next: impl FnOnce(Option<Uuid>, Uuid) -> Option<Uuid>) -> Result<bool, VolumeError> {
        let own = identity(&self.directory.machine).await?;
        let assigning = |record: &mut Record<Data>| {
            record.contents.machine = next(record.contents.machine, own);
            Ok(record.contents.machine == Some(own))
        };
        self.change(assigning).await
    }
}

impl Mount {
    pub async fn while_assigned<T>(&self, machine: &Machine, volume: Uuid, within: Duration, work: impl Future<Output = T>) -> Result<Option<T>, VolumeError> {
        let machine = machine.root();
        let own = identity(&machine).await?;
        let working = async |ledger: Ledger| match ledger.open::<Data>()?.contents.machine {
            Some(assigned) if assigned == own => Ok(Some(work.await)),
            Some(_) | None => Ok(None),
        };
        let assigned = async { self.locate(&machine, volume).await?.while_locked(Access::Read, working).await };
        timeout(within, assigned).await.map_err(|_| MachineError::Timeout { host: machine.host().into_owned(), operation: format!("the use of volume {volume}") })?
    }
}

impl Directory {
    fn aside(&self, data: &Data, id: Uuid) -> PathBuf { self.files(data.current).with_file_name(id.to_string()) }

    async fn settle(&self, data: &Data, is_required: impl Fn(&Uuid) -> bool) -> Result<(), VolumeError> {
        const SETTLE: &str = r#"
            set -e
            test -z "$3" || test -e "$3" || mv -T -- "$2" "$3"
            mv -T -- "$1" "$2"
            exec sync --file-system -- "$2""#;
        let stopped = self.machine.observe::<()>(data.restorations.keys().map(|id| self.aside(data, *id))).await?;
        for (id, restored) in &data.restorations {
            let aside = self.aside(data, *id);
            let (place, displaced, moved) = match restored {
                _ if !stopped.contains_key(&aside) => continue,
                Restored::Copied(folder) | Restored::Staged(folder) => (self.files(data.current), self.files(*folder), self.path().join(data.current.to_string())),
                Restored::Installed { former } => (self.files(*former), PathBuf::new(), aside.clone()),
            };
            match self.require_unused(&moved).await {
                Err(VolumeError::Volume { refusal: VolumeRefusal::InUse(_), .. }) if !is_required(id) => continue,
                unused => unused?,
            }
            self.machine.exec(shell(SETTLE).args([&aside, &place, &displaced])).await?;
        }
        Ok(())
    }
}
