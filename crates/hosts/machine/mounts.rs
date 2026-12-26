use core::time::Duration;
use std::path::{Component, Path, PathBuf};

use futures::future::{OptionFuture, join};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::commands::{Privilege, shell};
use crate::facts::storage::{BlockDevice, Filesystem};
use crate::files::{Content, Placement};
use crate::{Machine, MachineError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, strum::Display)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum Format {
    Ext4,
    Xfs,
}

impl Format {
    const fn tools(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Ext4 => ("e2fsprogs", "mkfs.ext4", "resize2fs"),
            Self::Xfs => ("xfsprogs", "mkfs.xfs", "xfs_growfs"),
        }
    }

    pub async fn install(self, machine: &Machine, within: Duration) -> Result<(), MachineError> {
        let (package, _, grow) = self.tools();
        machine.ensure_program(grow, package, within).await
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mount {
    pub path: PathBuf,
    pub uuid: Uuid,
    pub format: Format,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::Display)]
#[strum(serialize_all = "lowercase")]
pub enum Directory {
    Read,
    Ensure,
    Remove,
}

impl Mount {
    #[must_use]
    pub fn filesystem(device: &BlockDevice, path: &Path, format: Format) -> Option<Self> {
        let uuid = device.uuid.as_deref()?.parse().ok()?;
        (device.filesystem.as_deref()? == format.to_string()).then(|| Self { path: path.to_owned(), uuid, format })
    }

    pub async fn available(machine: &Machine, device: &BlockDevice, path: &Path) -> Result<bool, MachineError> {
        Ok(device.kind == "disk"
            && !device.read_only
            && device.children.is_empty()
            && (device.mounts.is_empty() || device.mounts.iter().any(|mounted| mounted == path) && device.mounted_at(machine, path).await?))
    }

    pub async fn prepare(machine: &Machine, device: &BlockDevice, path: &Path, format: Format, previous: Option<&Self>, initialize: Option<Uuid>) -> Result<(Self, Filesystem), MachineError> {
        let refuse = |reason| machine.failed(format!("mount `{}` at `{}`: {reason}", device.path.display(), path.display()), None);
        Self::available(machine, device, path).await?.ok_or_else(|| refuse("the device must be a writable whole disk with no other root mounts"))?;
        let (_, make, grow) = format.tools();
        let mount = match (Self::filesystem(device, path, format), previous) {
            (Some(mount), _) if initialize.is_some_and(|uuid| uuid != mount.uuid) => return Err(refuse("the filesystem UUID differs from the disk order")),
            (Some(mount), held) if held.is_none_or(|prior| mount == *prior) => mount,
            (_, Some(_)) => return Err(refuse("the recorded filesystem is missing or has changed")),
            (None, None)
                if let Some(uuid) = initialize
                    && device.filesystem.is_none()
                    && device.uuid.is_none()
                    && device.mounts.is_empty() =>
            {
                const CREATE: &str = r#"
                    set -e
                    exec 9<"$4"
                    flock 9
                    number=$(lsblk --raw --noheadings --output MAJ:MIN -- "$4")
                    test "$number" = "$5"
                    serial=$(lsblk --nodeps --noheadings --output SERIAL -- "$4")
                    test "$serial" = "$6"
                    mounted=$(lsblk --raw --noheadings --output MOUNTPOINTS -- "$4")
                    test -z "$mounted"
                    owner=$(blkid -c /dev/null -t "UUID=$7" -o device) || test "$?" = 2
                    case $owner in
                        "$4") exit 0;;
                        "") ;;
                        *) printf 'filesystem UUID %s belongs to %s\n' "$7" "$owner" >&2; exit 1;;
                    esac
                    signatures=$(wipefs --noheadings --output TYPE -- "$4")
                    test -z "$signatures"
                    exec "$1" "$2" "$3" -- "$4""#;
                let (option, value) = match format {
                    Format::Ext4 => ("-U", uuid.to_string()),
                    Format::Xfs => ("-m", format!("uuid={uuid}")),
                };
                let serial = device.serial.as_deref().unwrap_or_default();
                let command = shell(CREATE, [Path::new(make), Path::new(option), Path::new(&value), &device.path, Path::new(&device.device_number), Path::new(serial), Path::new(&uuid.to_string())]);
                machine.exec(command, &[], Privilege::Root).await?;
                Self { path: path.to_owned(), uuid, format }
            }
            (_, None) => return Err(refuse("the disk needs an existing filesystem of the declared type")),
        };
        mount.persist(machine, device).await?;
        device.mounted_at(machine, path).await?.ok_or_else(|| refuse("the mount points to another device"))?;
        let source = match format {
            Format::Ext4 => &device.path,
            Format::Xfs => path,
        };
        machine.exec(shell(r#"exec "$1" -- "$2""#, [Path::new(grow), source]), &[], Privilege::Root).await?;
        let mounted = Filesystem::observe(machine, path).await?;
        (!mounted.read_only && mounted.mount == path).ok_or_else(|| refuse("the filesystem is not mounted read-write"))?;
        Ok((mount, mounted))
    }

    pub async fn persists(&self, machine: &Machine, device: &BlockDevice) -> Result<bool, MachineError> {
        let (units, linked) = self.device_units(machine, device).await?;
        let [automount, mount] = units.each_ref().map(|(unit, _)| unit.file_name().unwrap_or_default());
        let local = Path::new("/etc/systemd/system/local-fs.target.wants");
        let links = [local.join(automount), local.join(mount), Path::new("/etc/systemd/system/docker.service.wants").join(automount)];
        let (read, enabled) = join(machine.read_all(units.iter().map(|(path, _)| path.as_path()), Privilege::Root), machine.existing(links.iter().map(PathBuf::as_path), Privilege::Root)).await;
        let (read, enabled) = (read?, enabled?);
        Ok(linked && units.iter().all(|(unit, config)| read.get(unit) == Some(config)) && enabled.len() == links.len())
    }

    pub async fn release(&self, machine: &Machine) -> Result<(), MachineError> {
        let units = self.installed(machine).await?;
        OptionFuture::from((!units.is_empty()).then(async || {
            unit_command(machine, "stop", &units).await?;
            unit_command(machine, "disable", &units).await?;
            machine.place(units.into_iter().map(|path| Placement { path, content: Content::Absent }).collect(), Privilege::Root).await?;
            machine.exec(["systemctl", "daemon-reload"], &[], Privilege::Root).await?;
            machine.remove_empty([self.path.as_path()], Privilege::Root).await
        }))
        .await
        .transpose()
        .map(drop)
    }

    pub async fn disable(&self, machine: &Machine) -> Result<(), MachineError> {
        let units = self.installed(machine).await?;
        OptionFuture::from((!units.is_empty()).then(|| unit_command(machine, "disable", &units))).await.transpose().map(drop)
    }

    pub async fn directory(&self, machine: &Machine, name: &Path, action: Directory) -> Result<(PathBuf, bool), MachineError> {
        const OPEN: &str = r#"
            set -e
            cd -P -- "$1"
            test "$PWD" = "$1"
            device=$(blkid -c /dev/null -t "UUID=$2" -o device)
            source=$(findmnt --noheadings --output SOURCE --types "$5" --mountpoint "$1")
            test "$device" -ef "$source"
            test ! -L "$3"
            test ! -e "$3" || test "$(findmnt --first-only --noheadings --output TARGET --target "$3")" = "$1"
            case $4 in
                ensure) test -d "$3" || { mkdir -- "$3" && printf created; };;
                read) test -d "$3";;
                remove)
                    mounts=$(findmnt --noheadings --raw --output TARGET)
                    while IFS= read -r mounted; do
                        case $mounted/ in "$PWD/$3/"*) exit 1;; esac
                    done <<EOF
$mounts
EOF
                    rm -rf --one-file-system -- "$3";;
            esac"#;
        matches!(name.components().next(), Some(Component::Normal(part)) if part == name.as_os_str())
            .ok_or_else(|| machine.failed(format!("open a mount directory named `{}`", name.display()), None))?;
        let made = machine
            .exec(shell(OPEN, [self.path.as_path(), Path::new(&self.uuid.to_string()), name, Path::new(&action.to_string()), Path::new(&self.format.to_string())]), &[], Privilege::Root)
            .await?;
        Ok((self.path.join(name), !made.is_empty()))
    }

    async fn device_units(&self, machine: &Machine, device: &BlockDevice) -> Result<([(PathBuf, Vec<u8>); 2], bool), MachineError> {
        const DEVICE: &str = r#"
            set -e
            found=$(blkid -c /dev/null -t "UUID=$1" -o device)
            test "$found" -ef "$2"
            test "$(blkid -p -s TYPE -o value -- "$2")" = "$3"
            test ! "/dev/disk/by-uuid/$1" -ef "$2" || printf linked"#;
        let expected = self.uuid;
        let command = shell(DEVICE, [Path::new(&expected.to_string()), &device.path, Path::new(&self.format.to_string())]);
        let (devices, units) = join(machine.exec(command, &[], Privilege::Root), self.units(machine)).await;
        let linked = devices.map_err(|source| machine.failed(format!("find the sole device with filesystem UUID {expected} at `{}`", device.path.display()), Some(source.into())))?;
        Ok((units?, !linked.is_empty()))
    }

    async fn persist(&self, machine: &Machine, device: &BlockDevice) -> Result<(), MachineError> {
        const START: &str = r#"
            set -e
            test ! -L "$1"
            mounted=$(findmnt --first-only --noheadings --output UUID --types "$2" --mountpoint "$1") || :
            case $mounted in
                "$3") ;;
                "") findmnt --types autofs --mountpoint "$1" >/dev/null || {
                    ! findmnt --mountpoint "$1" >/dev/null || exit 1
                    mkdir -p -- "$1"
                    test -z "$(find "$1" -mindepth 1 -maxdepth 1 -print -quit)"
                };;
                *) exit 1;;
            esac
            test "/dev/disk/by-uuid/$3" -ef "$4"
            shift 4
            exec systemctl enable --now "$@""#;
        let (units, linked) = self.device_units(machine, device).await?;
        OptionFuture::from((!linked).then(async || machine.exec(["udevadm", "trigger", "--settle", &format!("/sys/dev/block/{}", device.device_number)], &[], Privilege::Root).await))
            .await
            .transpose()?;
        let held = machine.read_all(units.iter().map(|(path, _)| path.as_path()), Privilege::Root).await?;
        let replacement = units
            .iter()
            .filter_map(|(unit, config)| match held.get(unit) {
                None => Some(Ok(Placement { path: unit.clone(), content: Content::File { bytes: config.clone(), mode: 0o644 } })),
                Some(held) if held == config => None,
                Some(_) => Some(Err(machine.failed(format!("replace the mount unit `{}`", unit.display()), None))),
            })
            .collect::<Result<Vec<_>, _>>()?;
        machine.place(replacement, Privilege::Root).await?;
        let [(automount, _), (mount, _)] = units;
        let (format, uuid) = (self.format.to_string(), self.uuid.to_string());
        machine.exec(shell(START, [self.path.as_path(), Path::new(&format), Path::new(&uuid), &device.path, &automount, &mount]), &[], Privilege::Root).await.map(drop)
    }

    async fn installed(&self, machine: &Machine) -> Result<Vec<PathBuf>, MachineError> {
        let units = self.units(machine).await?;
        let held = machine.read_all(units.iter().map(|(path, _)| path.as_path()), Privilege::Root).await?;
        units
            .into_iter()
            .filter_map(|(unit, config)| {
                let stored = held.get(&unit)?;
                Some((stored == &config).ok_or_else(|| machine.failed(format!("disable the replaced mount unit `{}`", unit.display()), None)).map(|()| unit))
            })
            .collect()
    }

    async fn units(&self, machine: &Machine) -> Result<[(PathBuf, Vec<u8>); 2], MachineError> {
        let path = self.path.to_str().filter(|path| self.path.is_absolute() && !path.contains(['\n', '\r'])).ok_or_else(|| machine.malformed("absolute mount path", None))?;
        let name = machine.exec(["systemd-escape", "--path", "--", path], &[], Privilege::User).await?;
        let name = str::from_utf8(&name).map_err(|source| machine.malformed("mount unit name", Some(source.into())))?.trim_ascii();
        let path = path.replace('%', "%%");
        let automount = format!("[Unit]\nBefore=docker.service\n\n[Automount]\nWhere={path}\n\n[Install]\nWantedBy=local-fs.target docker.service\n");
        let mount = format!("[Mount]\nWhat=/dev/disk/by-uuid/{}\nWhere={path}\nType={}\nOptions=nofail\n\n[Install]\nWantedBy=local-fs.target\n", self.uuid, self.format);
        Ok([("automount", automount), ("mount", mount)].map(|(kind, config)| (Path::new("/etc/systemd/system").join(format!("{name}.{kind}")), config.into_bytes())))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn unit_command(machine: &Machine, command: &str, units: &[PathBuf]) -> Result<(), MachineError> {
    let arguments = ["systemctl", command].map(std::ffi::OsStr::new).into_iter().chain(units.iter().filter_map(|path| path.file_name()));
    machine.exec(arguments, &[], Privilege::Root).await.map(drop)
}
