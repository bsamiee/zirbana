use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;
use zirbana_machine::commands::shell;
use zirbana_machine::{Machine, MachineError};

use crate::directory::{Access, CATALOG, Directory, Ledger, Page};
use crate::errors::{MountRefusal, VolumeError, VolumeRefusal};
use crate::folders::{Contents, Direction, Kind, Permissions, Record};
use crate::mounts::{Mount, Source};
use crate::server::Table;
use crate::trees::{Depth, Tree};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Volume<C> {
    pub contents: C,
    pub(crate) directory: Directory,
}

impl<C: Kind> Volume<C> {
    pub fn directory(&self) -> PathBuf { self.directory.path() }

    pub fn at_server(self, server: &Machine, export: &Path) -> Self {
        let path = export.join(CATALOG).join(self.directory.id.to_string());
        Self { directory: Directory { site: Tree::new(server.root(), path), ..self.directory }, ..self }
    }

    pub async fn read(&mut self) -> Result<&C, VolumeError> {
        let reading = async |ledger: Ledger| ledger.open::<C>();
        self.contents = self.directory.while_locked(Access::Read, reading).await?.contents;
        Ok(&self.contents)
    }

    // --- [CHANGES]

    pub async fn permit(&mut self, permissions: &Permissions) -> Result<(), VolumeError> {
        let permitting = |record: &mut Record<C>| {
            record.contents.permissions().clone_from(permissions);
            Ok(())
        };
        self.change(permitting).await?;
        match self.contents.current() {
            Some(folder) => self.directory.tree(folder).dress(permissions, Depth::Root).await,
            None => Ok(()),
        }
    }

    pub async fn change_owner(mut self, owner: &impl Serialize) -> Result<Self, VolumeError> {
        let owner = serde_json::to_value(owner)?;
        let changing = |record: &mut Record<C>| {
            record.owner = owner;
            Ok(())
        };
        self.change(changing).await?;
        Ok(self)
    }

    pub(crate) async fn change<T>(&mut self, work: impl FnOnce(&mut Record<C>) -> Result<T, VolumeRefusal>) -> Result<T, VolumeError> {
        let changing = async |directory: &Directory, record: &mut Record<C>| work(record).map_err(|refusal| directory.refused(refusal));
        self.edit(changing).await.map(|(outcome, _)| outcome)
    }

    pub(crate) async fn edit<T>(&mut self, work: impl AsyncFnOnce(&Directory, &mut Record<C>) -> Result<T, VolumeError>) -> Result<(T, BTreeSet<Uuid>), VolumeError> {
        let (contents, directory) = (&mut self.contents, &self.directory);
        let editing = async |ledger: Ledger| {
            let former = ledger.open::<C>()?;
            let mut record = former.clone();
            let outcome = work(directory, &mut record).await?;
            let is_former = |direction: &Direction, folder: &Uuid| former.transfers.get(direction) == Some(folder);
            record.transfers.retain(|direction, folder| !is_former(direction, folder) || ledger.page.transfers.contains(direction));
            let is_read = record.transfers.iter().any(|(direction, folder)| is_former(direction, folder));
            let (edited, named) = (record.contents.clone(), record.folders());
            let present = ledger.page.folders.iter().flatten().copied().chain(former.folders());
            let unnamed = present.filter(|folder| !is_read && !named.contains(folder)).collect::<BTreeSet<_>>();
            if record != former || !unnamed.is_empty() {
                ledger.save(&Record { contents: record.contents.into(), ..record }).await?;
            }
            *contents = edited;
            Ok::<_, VolumeError>((outcome, unnamed))
        };
        directory.while_locked(Access::Change, editing).await
    }

    // --- [TRANSFERS]

    pub(crate) async fn transfer<S, T, E: From<VolumeError>>(
        &mut self,
        direction: Direction,
        present: impl FnOnce(&mut C) -> Option<T>,
        fill: impl AsyncFnOnce(&mut Self, Uuid) -> Result<S, E>,
        admit: impl FnOnce(&mut C, Uuid, S) -> T,
    ) -> Result<T, E> {
        const MAKE: &str = r#"exec mkdir -- "${1%/*}" "$1""#;
        let directory = self.directory.clone();
        let transferring = Box::pin(async {
            let folder = Uuid::new_v4();
            let beginning = async |_: &Directory, record: &mut Record<C>| {
                let present = present(&mut record.contents);
                record.transfers.extend(present.is_none().then_some((direction, folder)));
                Ok::<_, VolumeError>(present)
            };
            let (present, abandoned) = self.edit(beginning).await?;
            if let Some(present) = present {
                return Ok(present);
            }
            drop(directory.delete(&abandoned).await);
            let filling = async {
                let stage = directory.tree(folder);
                stage.machine.exec(shell(MAKE).args([&stage.path])).await.map_err(VolumeError::from)?;
                let filled = fill(self, folder).await?;
                stage.flush().await?;
                Ok::<_, E>(filled)
            };
            match filling.await {
                Ok(filled) => Ok(self.finish(folder, |contents| admit(contents, folder, filled)).await?),
                Err(failure) => {
                    drop(self.finish(folder, |_| ()).await);
                    Err(failure)
                }
            }
        });
        directory.machine.while_locked(directory.path().with_extension(format!("{direction}.transfer")), transferring).await.map_err(VolumeError::from)?
    }

    async fn finish<T>(&mut self, folder: Uuid, admit: impl FnOnce(&mut C) -> T) -> Result<T, VolumeError> {
        let finishing = async |directory: &Directory, record: &mut Record<C>| {
            record.require_transfer(folder).map_err(|refusal| directory.refused(refusal))?;
            record.transfers.retain(|_, transfer| *transfer != folder);
            Ok::<_, VolumeError>(admit(&mut record.contents))
        };
        let (outcome, unnamed) = self.edit(finishing).await?;
        drop(self.directory.delete(&unnamed).await);
        Ok(outcome)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing<T> {
    pub owner: Option<T>,
    pub contents: Result<Contents, VolumeRefusal>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Mount {
    pub async fn volume<C: Kind>(&self, machine: &Machine, id: Uuid) -> Result<Option<Volume<C>>, VolumeError> {
        let directory = self.locate(machine, id).await?;
        let opening = async |ledger: Ledger| match ledger.open::<C>() {
            Ok(record) => Ok(Some(record.contents)),
            Err(VolumeError::Volume { refusal: VolumeRefusal::Vacant | VolumeRefusal::Missing, .. }) => Ok(None),
            Err(failure) => Err(failure),
        };
        let contents = directory.while_locked(Access::Read, opening).await?;
        Ok(contents.map(|contents| Volume { contents, directory }))
    }

    pub async fn records<T: DeserializeOwned>(&self, machine: &Machine) -> Result<BTreeMap<Uuid, Listing<T>>, VolumeError> {
        let machine = &machine.root();
        self.filesystem(machine).await?;
        let pages = Page::read_catalog(machine, &self.path.join(CATALOG)).await?.into_iter().filter(|page| page.record != Err(VolumeRefusal::Vacant));
        let listings = pages.map(|page| {
            let owner = page.record.as_ref().ok().map(|record| decoded(machine, record)).transpose()?;
            Ok((page.id, Listing { owner, contents: page.open().map(|record| record.contents.clone()) }))
        });
        listings.collect()
    }

    // --- [CHANGES]

    pub async fn create<C: Kind>(&self, machine: &Machine, id: Uuid, permissions: &Permissions, owner: &impl Serialize) -> Result<Volume<C>, VolumeError> {
        const MAKE: &str = r#"exec mkdir -p -- "$@""#;
        const SETTLE: &str = r#"exec find "$1" -type d -exec sync -- {} +"#;
        let directory = self.locate(machine, id).await?;
        let owner = serde_json::to_value(owner)?;
        let creating = async |ledger: Ledger| {
            if ledger.page.record != Err(VolumeRefusal::Vacant) {
                let record = ledger.open::<C>()?;
                return (record.owner == owner).then_some(record.contents).ok_or_else(|| directory.refused(VolumeRefusal::Taken));
            }
            let contents = C::new(permissions.clone());
            let files = contents.current().map(|folder| directory.tree(folder));
            directory.machine.exec(shell(MAKE).args([&directory.path()]).args(files.as_ref().map(|files| &files.path))).await?;
            if let Some(files) = files {
                files.dress(permissions, Depth::Root).await?;
            }
            directory.machine.exec(shell(SETTLE).args([directory.path()])).await?;
            ledger.save(&Record { owner, contents: contents.clone().into(), transfers: BTreeMap::new() }).await?;
            Ok::<_, VolumeError>(contents)
        };
        let contents = directory.while_locked(Access::Create, creating).await?;
        Ok(Volume { contents, directory })
    }

    // --- [REMOVAL]

    pub async fn removable<T: DeserializeOwned>(&self, machine: &Machine, id: Uuid) -> Result<Option<T>, VolumeError> {
        let directory = self.locate(machine, id).await?;
        let reviewing = async |ledger: Ledger| Ok(directory.removable(&ledger.page).await?.map(|record| decoded(&directory.machine, &record)).transpose()?);
        directory.while_locked(Access::Read, reviewing).await
    }

    pub async fn remove<T: DeserializeOwned, E: From<VolumeError>>(&self, machine: &Machine, id: Uuid, admit: impl AsyncFnOnce(Option<T>) -> Result<(), E>) -> Result<(), E> {
        const DELETE: &str = r#"
            { test ! -d "$1" || mv -T -- "$1" "$1.removed" || test ! -d "$1"; } &&
                rm -rf --one-file-system -- "$1.removed" && : >"$1.lock" && rm -f -- "$1".*.json "$1".*.transfer"#;
        let directory = self.locate(machine, id).await?;
        let removing = async |ledger: Ledger| {
            let Some(record) = directory.removable(&ledger.page).await? else { return admit(None).await };
            admit(Some(decoded(&directory.machine, &record).map_err(VolumeError::from)?)).await?;
            ledger.save(&record).await?;
            directory.machine.exec(shell(DELETE).args([directory.path()])).await.map_err(VolumeError::from)?;
            Ok(())
        };
        directory.while_locked(Access::Change, removing).await
    }

    // --- [ACCESS]

    pub(crate) async fn locate(&self, machine: &Machine, id: Uuid) -> Result<Directory, VolumeError> {
        let machine = machine.root();
        self.filesystem(&machine).await?;
        match &self.source {
            Source::Device(_) if Table::read(&machine).await?.serves(&self.path) => Err(self.refused(&machine, MountRefusal::Exported)),
            Source::Device(_) | Source::Nfs(_) => {
                let site = Tree::new(machine.clone(), self.directory(id));
                Ok(Directory { machine, mount: self.clone(), id, site })
            }
        }
    }
}

fn decoded<T: DeserializeOwned>(machine: &Machine, record: &Record) -> Result<T, MachineError> {
    T::deserialize(&record.owner).map_err(|source| machine.malformed("owner of a volume", Some(source.into())))
}
