use core::iter;
use core::time::Duration;
use std::path::{Path, PathBuf};

use futures::future::join_all;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_machine::commands::shell;
use zirbana_machine::facts::storage::{BlockDevice, Filesystem, MountInfo, mount_table};
use zirbana_machine::{Machine, MachineError};
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::units::{AutomountUnit, MountOptions, MountUnit, Unit, UnitName, UnitOptions, UnitType, Units};

use crate::Export;
use crate::errors::{MountRefusal, VolumeError};
use crate::handshake::Identity;
use crate::ledger::CATALOG;

// --- [MODULES] -------------------------------------------------------------------------

mod disks;
mod shares;

// --- [VALUES] --------------------------------------------------------------------------

const AUTOMOUNT: &str = "autofs";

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
    pub persists: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mount {
    pub path: PathBuf,
    pub source: Source,
}

impl Mount {
    // --- [PREPARATION]

    pub async fn review(machine: &Machine, device: &BlockDevice, path: &Path, expected: Expected) -> Result<Result<DiskFilesystem, MountRefusal>, MachineError> {
        let is_whole_disk = device.kind == "disk" && !device.read_only && device.children.is_empty();
        let is_free = device.mounts.is_empty() || device.mounts.iter().any(|mounted| mounted == path) && device.mounted_at(machine, path).await?;
        Ok((is_whole_disk && is_free).ok_or(MountRefusal::Unavailable).and_then(|()| expected.on(device)))
    }

    pub async fn disk(machine: &Machine, device: &BlockDevice, path: &Path, expected: Expected, within: Duration) -> Result<(Self, Filesystem), VolumeError> {
        let machine = &machine.root();
        let filesystem = Self::review(machine, device, path, expected).await?.map_err(|refusal| refused(machine, path, refusal))?;
        filesystem.create(machine, device, path, within).await?;
        filesystem.link(machine, device, path).await?;
        let mount = Self { path: path.to_owned(), source: Source::Device(filesystem) };
        mount.install(machine).await?;
        let filesystem = mount.start(machine).await?;
        Ok((mount, filesystem))
    }

    pub async fn share(machine: &Machine, path: &Path, export: Export, identity: Option<&Identity>, within: Duration) -> Result<(Self, Filesystem), VolumeError> {
        let machine = &machine.root();
        let mount = Self { path: path.to_owned(), source: Source::Nfs(export.clone()) };
        let installing = async {
            export.prepare(machine, path, mount.id(), identity, within).await?;
            mount.install(machine).await
        };
        let was_installed = machine.while_locked(LOCK, installing).await??;
        let mounted = mount.start(machine).await;
        if mounted.is_err() && !was_installed {
            drop(mount.release(machine, within).await);
        }
        mounted.map(|filesystem| (mount, filesystem))
    }

    pub fn shows(&self, export: &Export) -> bool { self.units() == Self { path: self.path.clone(), source: Source::Nfs(export.clone()) }.units() }

    async fn install(&self, machine: &Machine) -> Result<bool, VolumeError> {
        const CONTENTS: &str = r#"
            { test ! -h "$1" && { test -d "$1" || test ! -e "$1"; }; } || { echo occupied; exit; }
            test ! -d "$1" || exec find "$1" -mindepth 1 -maxdepth 1 -print -quit"#;
        let units = self.units();
        let manager = Units::connect(machine, Scope::System).await?;
        if manager.are_installed(&units).await? {
            return Ok(true);
        }
        self.require_own(machine, &manager, &units).await?;
        let is_free = match mount_table(machine).await?.get(&self.path) {
            Some(mount) => mount.fs_type == AUTOMOUNT || self.is_source_of(machine, mount).await?,
            None => machine.exec(shell(CONTENTS).args([&self.path])).await?.is_empty(),
        };
        is_free.ok_or_else(|| self.refused(machine, MountRefusal::Occupied))?;
        manager.install(&units).await?;
        Ok(false)
    }

    async fn start(&self, machine: &Machine) -> Result<Filesystem, VolumeError> {
        Units::connect(machine, Scope::System).await?.start(&self.units()).await?;
        if let Source::Device(_) = self.source {
            machine.exec([Path::new("/usr/lib/systemd/systemd-growfs"), &self.path]).await?;
        }
        self.filesystem(machine).await
    }

    // --- [OBSERVATION]

    pub async fn observe(&self, machine: &Machine) -> Result<Observation, VolumeError> {
        let machine = &machine.root();
        let filesystem = match self.filesystem(machine).await {
            Err(VolumeError::Mount { refusal, .. }) => Err(refusal),
            answer => Ok(answer?),
        };
        let is_linked = match &self.source {
            Source::Device(filesystem) => filesystem.is_linked(machine).await?,
            Source::Nfs(_) => true,
        };
        let persists = is_linked && Units::connect(machine, Scope::System).await?.are_installed(&self.units()).await?;
        Ok(Observation { filesystem, persists })
    }

    pub(crate) async fn filesystem(&self, machine: &Machine) -> Result<Filesystem, VolumeError> {
        let answer = Filesystem::observe(machine, &self.path).await;
        let table = mount_table(machine).await?;
        let refusal = match (table.get(&self.path), &self.source) {
            (Some(mount), Source::Nfs(export)) if answer.is_err() && (mount.fs_type == AUTOMOUNT || export.is_source_of(mount)) => Some(MountRefusal::Unresponsive),
            (Some(mount), Source::Nfs(export)) if export.is_source_of(mount) => export.other_transport(mount, table.values()),
            (Some(mount), Source::Device(_)) if self.is_source_of(machine, mount).await? => None,
            (Some(_) | None, Source::Nfs(_) | Source::Device(_)) => Some(MountRefusal::Unmounted),
        };
        refusal.map_or(Ok(()), |refusal| Err(self.refused(machine, refusal)))?;
        Some(answer?).filter(|filesystem| !filesystem.read_only).ok_or_else(|| self.refused(machine, MountRefusal::Unmounted))
    }

    async fn is_source_of(&self, machine: &Machine, mount: &MountInfo) -> Result<bool, VolumeError> {
        match &self.source {
            Source::Device(filesystem) => filesystem.is_source_of(machine, mount).await,
            Source::Nfs(export) => Ok(export.is_source_of(mount)),
        }
    }

    // --- [REMOVAL]

    pub async fn release(&self, machine: &Machine, within: Duration) -> Result<(), VolumeError> {
        const DETACH: [&str; 6] = ["umount", "--internal-only", "--no-canonicalize", "--force", "--lazy", "--"];
        let (machine, units, export) = (&machine.root(), self.units(), self.source.try_as_nfs_ref());
        let manager = Units::connect(machine, Scope::System).await?;
        self.require_own(machine, &manager, &units).await?;
        let remove = async || timeout(within, manager.remove(&units)).await.ok().transpose();
        let is_attached = mount_table(machine).await?.get(&self.path).is_some_and(|mount| mount.fs_type != AUTOMOUNT);
        let is_silent = export.is_some() && is_attached && Filesystem::observe(machine, &self.path).await.is_err();
        let removed = if is_silent { None } else { remove().await? };
        let removed = match removed {
            None if export.is_some() => {
                drop(timeout(within, machine.run(DETACH.iter().map(Path::new).chain([self.path.as_path()]))).await);
                remove().await?
            }
            removed => removed,
        };
        removed.ok_or_else(|| self.refused(machine, MountRefusal::Unresponsive))?;
        machine.remove_empty([&self.path]).await?;
        match export {
            Some(export) => machine.while_locked(LOCK, export.release(machine, self.id(), within)).await?,
            None => Ok(()),
        }
    }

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

    async fn require_own(&self, machine: &Machine, manager: &Units, units: &[Unit]) -> Result<(), VolumeError> {
        let files = units.iter().map(|unit| Ok((manager.path(&unit.name()), unit.contents()?))).collect::<Result<Vec<_>, VolumeError>>()?;
        let installed = machine.contents::<Vec<u8>>(files.iter().map(|(path, _)| path)).await?;
        let foreign = files.into_iter().find(|(path, contents)| installed.get(path).is_some_and(|installed| installed != contents.as_bytes()));
        foreign.map_or(Ok(()), |(path, _)| Err(self.refused(machine, MountRefusal::ForeignUnit(path))))
    }

    fn refused(&self, machine: &Machine, refusal: MountRefusal) -> VolumeError { refused(machine, &self.path, refusal) }

    // --- [VOLUMES]

    pub fn directory(&self, volume: Uuid) -> PathBuf { self.path.join(CATALOG).join(volume.to_string()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn release<'mount>(machine: &Machine, mounts: impl IntoIterator<Item = &'mount Mount>, within: Duration) -> Result<(), NEVec<VolumeError>> {
    let released = join_all(mounts.into_iter().map(|mount| mount.release(machine, within))).await;
    NEVec::try_from_vec(released.into_iter().filter_map(Result::err).collect()).map_or(Ok(()), Err)
}

fn refused(machine: &Machine, path: &Path, refusal: MountRefusal) -> VolumeError { VolumeError::Mount { host: machine.host().into_owned(), path: path.to_owned(), refusal } }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use disks::{DiskFilesystem, Expected, Format};
pub(crate) use shares::identity;
