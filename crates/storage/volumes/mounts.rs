use core::iter;
use core::time::Duration;
use std::path::{Path, PathBuf};

use futures::future::join_all;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_machine::Machine;
use zirbana_machine::commands::shell;
use zirbana_machine::facts::storage::{BlockDevice, Filesystem, MountInfo, mount_table};
use zirbana_machine::files::Node;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::units::{AutomountUnit, MountOptions, MountUnit, Unit, UnitName, UnitOptions, UnitType, Units};
use zirbana_terminal::process::ExitStatus;

use crate::directory::CATALOG;
use crate::errors::{MountRefusal, VolumeError};
use crate::handshake::Identity;
use crate::{Authentication, Export};

// --- [MODULES] -------------------------------------------------------------------------

mod disks;
mod shares;

// --- [VALUES] --------------------------------------------------------------------------

const LOCK: &str = concat!("/run/lock/", env!("CARGO_PKG_NAME"), "-mounts.lock");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, strum::EnumTryAs)]
#[serde(rename_all = "camelCase")]
pub enum Source {
    Device(DiskFilesystem),
    Nfs(Export),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observation {
    pub filesystem: Result<Filesystem, MountRefusal>,
    pub encryption: Option<Authentication>,
    pub persists: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mount {
    pub path: PathBuf,
    pub source: Source,
}

impl Mount {
    // --- [PREPARATION]

    pub async fn disk(machine: &Machine, device: &BlockDevice, path: &Path, expected: Expected, within: Duration) -> Result<(Self, Filesystem), VolumeError> {
        let machine = &machine.root();
        let refused = |refusal| refused(machine, path, refusal);
        is_available(machine, device, path).await?.ok_or_else(|| refused(MountRefusal::Unavailable))?;
        let filesystem = match (DiskFilesystem::read(device, expected.format()), expected) {
            (Some(present), Expected::Any(_)) => Ok(present),
            (Some(present), Expected::Ordered(filesystem) | Expected::Recorded(filesystem)) if present == filesystem => Ok(present),
            (Some(_), Expected::Ordered(filesystem)) | (_, Expected::Recorded(filesystem)) => Err(MountRefusal::Changed(filesystem.uuid)),
            (None, Expected::Ordered(filesystem)) if disks::is_blank(device) => filesystem.create(machine, device, path, within).await.map(|()| Ok(filesystem))?,
            (None, Expected::Any(format) | Expected::Ordered(DiskFilesystem { format, .. })) => Err(MountRefusal::Unformatted(format)),
        };
        let filesystem = filesystem.map_err(refused)?;
        filesystem.link(machine, device, path).await?;
        let mount = Self { path: path.to_owned(), source: Source::Device(filesystem) };
        mount.install(machine).await?;
        mount.start(machine).await?;
        machine.exec([Path::new("/usr/lib/systemd/systemd-growfs"), path]).await?;
        let filesystem = mount.filesystem(machine).await?;
        Ok((mount, filesystem))
    }

    pub async fn share(machine: &Machine, path: &Path, export: Export, identity: Option<&Identity>, within: Duration) -> Result<(Self, Filesystem), VolumeError> {
        let machine = &machine.root();
        let mount = Self { path: path.to_owned(), source: Source::Nfs(export.clone()) };
        let installing = async {
            export.prepare(machine, path, mount.id(), identity, within).await?;
            mount.install(machine).await
        };
        machine.while_locked(Path::new(LOCK), installing, VolumeError::from).await?;
        mount.start(machine).await?;
        match mount.filesystem(machine).await {
            Ok(filesystem) => Ok((mount, filesystem)),
            Err(failure) => {
                drop(mount.release(machine, within).await);
                Err(failure)
            }
        }
    }

    async fn install(&self, machine: &Machine) -> Result<(), VolumeError> {
        const CONTENTS: &str = r#"exec find "$1" -mindepth 1 -maxdepth 1 -print -quit"#;
        let units = self.units();
        let manager = Units::connect(machine, Scope::System).await?;
        self.require_own(machine, &manager, &units).await?;
        let is_free = match mount_table(machine).await?.get(&self.path) {
            Some(mount) => mount.fs_type == "autofs" || self.is_source_of(machine, mount).await?,
            None => match machine.observe::<()>([self.path.as_path()]).await?.remove(&self.path) {
                None => true,
                Some(Node::Folder) => machine.exec(shell(CONTENTS).args([&self.path])).await?.is_empty(),
                Some(Node::File(_) | Node::Link { .. } | Node::Other) => false,
            },
        };
        is_free.ok_or_else(|| self.refused(machine, MountRefusal::Occupied))?;
        Ok(manager.install(&units).await?)
    }

    async fn start(&self, machine: &Machine) -> Result<(), VolumeError> { Ok(Units::connect(machine, Scope::System).await?.start(&self.units()).await?) }

    // --- [OBSERVATION]

    pub async fn observe(&self, machine: &Machine) -> Result<Observation, VolumeError> {
        let machine = &machine.root();
        let filesystem = match self.filesystem(machine).await {
            Ok(filesystem) => Ok(filesystem),
            Err(VolumeError::Mount { refusal, .. }) => Err(refusal),
            Err(failure) => return Err(failure),
        };
        let is_linked = match &self.source {
            Source::Device(filesystem) => filesystem.is_linked(machine).await?,
            Source::Nfs(_) => true,
        };
        let persists = is_linked && Units::connect(machine, Scope::System).await?.are_installed(&self.units()).await?;
        let encryption = match &self.source {
            Source::Device(_) => None,
            Source::Nfs(export) => mount_table(machine).await?.get(&self.path).and_then(|mount| export.encryption_of(mount)),
        };
        Ok(Observation { filesystem, encryption, persists })
    }

    pub(crate) async fn filesystem(&self, machine: &Machine) -> Result<Filesystem, VolumeError> {
        const ENTER: &str = r#"exec timeout -s KILL 5 stat -- "$1/.""#;
        let answer = machine.run(shell(ENTER).args([&self.path])).await?;
        let table = mount_table(machine).await?;
        let refusal = match (table.get(&self.path), &self.source) {
            (Some(mount), Source::Nfs(export)) if answer.status == ExitStatus::Exited(0) && export.is_source_of(mount) => export.other_transport(mount, table.values()),
            (Some(mount), Source::Nfs(export)) if answer.status != ExitStatus::Exited(0) && (mount.fs_type == "autofs" || export.is_source_of(mount)) => Some(MountRefusal::Unresponsive),
            (Some(mount), Source::Device(_)) if self.is_source_of(machine, mount).await? => None,
            (Some(_) | None, Source::Nfs(_) | Source::Device(_)) => Some(MountRefusal::Unmounted),
        };
        refusal.map_or(Ok(()), |refusal| Err(self.refused(machine, refusal)))?;
        let filesystem = Filesystem::observe(machine, &self.path).await?;
        (!filesystem.read_only && filesystem.mount == self.path).then_some(filesystem).ok_or_else(|| self.refused(machine, MountRefusal::Unmounted))
    }

    async fn is_source_of(&self, machine: &Machine, mount: &MountInfo) -> Result<bool, VolumeError> {
        match &self.source {
            Source::Device(filesystem) if filesystem.is_source_of(mount) => filesystem.is_on(machine, &mount.majmin).await?.map_err(|refusal| self.refused(machine, refusal)),
            Source::Device(_) => Ok(false),
            Source::Nfs(export) => Ok(export.is_source_of(mount)),
        }
    }

    // --- [REMOVAL]

    pub async fn release(&self, machine: &Machine, within: Duration) -> Result<(), VolumeError> {
        let (machine, units) = (&machine.root(), self.units());
        let manager = Units::connect(machine, Scope::System).await?;
        self.require_own(machine, &manager, &units).await?;
        let is_silent = match &self.source {
            Source::Device(_) => false,
            Source::Nfs(_) => self.is_attached(machine).await? && Filesystem::observe(machine, &self.path).await.is_err(),
        };
        let removed = if is_silent { None } else { timeout(within, manager.remove(&units)).await.ok() };
        match (removed, &self.source) {
            (Some(removed), _) => removed?,
            (None, Source::Nfs(_)) => {
                self.detach(machine, within).await?;
                timeout(within, manager.remove(&units)).await.map_err(|_| self.refused(machine, MountRefusal::Unresponsive))??;
            }
            (None, Source::Device(_)) => return Err(self.refused(machine, MountRefusal::Unresponsive)),
        }
        machine.remove_empty([self.path.as_path()]).await?;
        match &self.source {
            Source::Device(_) => Ok(()),
            Source::Nfs(export) => machine.while_locked(Path::new(LOCK), export.release(machine, self.id(), within), VolumeError::from).await,
        }
    }

    async fn detach(&self, machine: &Machine, within: Duration) -> Result<(), VolumeError> {
        const DETACH: [&str; 6] = ["umount", "--internal-only", "--no-canonicalize", "--force", "--lazy", "--"];
        drop(timeout(within, machine.run(DETACH.iter().map(Path::new).chain([self.path.as_path()]))).await);
        self.is_attached(machine).await?.then(|| self.refused(machine, MountRefusal::Unresponsive)).map_or(Ok(()), Err)
    }

    async fn is_attached(&self, machine: &Machine) -> Result<bool, VolumeError> { Ok(mount_table(machine).await?.get(&self.path).is_some_and(|mount| mount.fs_type != "autofs")) }

    // --- [UNITS]

    fn id(&self) -> Uuid { Uuid::new_v5(&Uuid::NAMESPACE_URL, self.path.as_os_str().as_encoded_bytes()) }

    fn units(&self) -> [Unit; 2] {
        let docker = UnitName::new("docker", UnitType::Service);
        let (target, mount) = match &self.source {
            Source::Device(filesystem) => {
                let target = UnitName::new("local-fs", UnitType::Target);
                let options = MountOptions(vec!["nofail".to_owned()]);
                let definition = MountUnit { what: filesystem.path().display().to_string(), r#where: self.path.clone(), r#type: Some(filesystem.format.to_string()), options, .. };
                (target.clone(), Unit { definition: definition.into(), wanted_by: [target].into(), .. })
            }
            Source::Nfs(export) => {
                let definition = MountUnit { what: export.device(), r#where: self.path.clone(), r#type: Some(shares::FILESYSTEM.to_owned()), options: MountOptions(export.mount_options()), .. };
                let (service, server) = (export.service(), UnitName::new("nfs-server", UnitType::Service));
                let options = UnitOptions { wants: service.iter().cloned().collect(), after: iter::chain([server], service).collect(), .. };
                (UnitName::new("remote-fs", UnitType::Target), Unit { definition: definition.into(), options, .. })
            }
        };
        let automount = AutomountUnit { r#where: self.path.clone(), .. };
        [Unit { definition: automount.into(), options: UnitOptions { before: [docker.clone()].into(), .. }, wanted_by: [target, docker].into() }, mount]
    }

    async fn require_own(&self, machine: &Machine, manager: &Units<'_>, units: &[Unit]) -> Result<(), VolumeError> {
        let files = units.iter().map(|unit| Ok((manager.path(&unit.name()), unit.contents()?))).collect::<Result<Vec<_>, VolumeError>>()?;
        let installed = machine.contents::<Vec<u8>>(files.iter().map(|(path, _)| path.as_path())).await?;
        let foreign = files.into_iter().find(|(path, contents)| installed.get(path).is_some_and(|installed| installed != contents.as_bytes()));
        foreign.map_or(Ok(()), |(path, _)| Err(self.refused(machine, MountRefusal::ForeignUnit(path))))
    }

    fn refused(&self, machine: &Machine, refusal: MountRefusal) -> VolumeError { refused(machine, &self.path, refusal) }

    // --- [VOLUMES]

    #[must_use]
    pub fn directory(&self, volume: Uuid) -> PathBuf { self.path.join(CATALOG).join(volume.to_string()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn release<'mount>(machine: &Machine, mounts: impl IntoIterator<Item = &'mount Mount>, within: Duration) -> Result<(), NEVec<VolumeError>> {
    let released = join_all(mounts.into_iter().map(|mount| mount.release(machine, within))).await;
    NEVec::try_from_vec(released.into_iter().filter_map(Result::err).collect()).map_or(Ok(()), Err)
}

pub async fn is_available(machine: &Machine, device: &BlockDevice, path: &Path) -> Result<bool, VolumeError> {
    let is_whole_disk = device.kind == "disk" && !device.read_only && device.children.is_empty();
    Ok(is_whole_disk && (device.mounts.is_empty() || device.mounts.iter().any(|mounted| mounted == path) && device.mounted_at(machine, path).await?))
}

fn refused(machine: &Machine, path: &Path, refusal: MountRefusal) -> VolumeError { VolumeError::Mount { host: machine.host().into_owned(), path: path.to_owned(), refusal } }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use disks::{DiskFilesystem, Expected, Format};
pub(crate) use shares::identity;
