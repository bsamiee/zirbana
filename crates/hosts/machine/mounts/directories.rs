use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use itertools::Itertools;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zirbana_terminal::process::ExitStatus;

use super::Mount;
use crate::commands::{Privilege, shell};
use crate::facts::storage::mount_table;
use crate::files::Entry;
use crate::{Machine, MachineError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct Record<T> {
    identity: String,
    owner: T,
}

#[derive(Debug)]
struct Child {
    is_directory: bool,
    identity: String,
}

#[derive(Debug)]
pub struct Directories<'mount, T> {
    machine: &'mount Machine,
    mount: &'mount Mount,
    catalog: &'mount Path,
    device: String,
    owners: BTreeMap<String, T>,
    identities: BTreeMap<String, String>,
    children: BTreeMap<OsString, Child>,
    mounts: BTreeSet<PathBuf>,
}

impl<'mount, T: Serialize + DeserializeOwned> Directories<'mount, T> {
    async fn read(machine: &'mount Machine, mount: &'mount Mount, catalog: &'mount Path) -> Result<Self, MachineError> {
        const CHILDREN: &str = r#"
            export TZ=UTC
            exec find "$1" -mindepth 1 -maxdepth 1 -exec stat --printf='%n\0%F\0%i %w\0' -- {} +"#;
        let refuse = |reason: &str| machine.failed(format!("open the directories of `{}`: {reason}", mount.path.display()), None);
        let folder = mount.path.join(catalog);
        let (device, mounts, children, records) = tokio::join!(
            mount.device(machine),
            mount_table(machine),
            machine.exec(shell(CHILDREN, [&mount.path]), &[], Privilege::Root),
            machine.read_folders([folder.as_path()], "", Privilege::Root)
        );
        let (device, mounts, children) = (device?, mounts?, children?);
        let is_attached = mounts.get(&mount.path).is_some_and(|mounted| mounted.root == "/" && mounted.majmin == device.number && mounted.fs_type == mount.format.to_string());
        is_attached.ok_or_else(|| refuse("another filesystem is mounted there"))?;
        let children = machine.nul_records("directories of a mount", &children)?.into_iter().map(|[path, kind, identity]| {
            let name = Path::new(OsStr::from_bytes(path)).file_name().unwrap_or_default().to_owned();
            (name, Child { is_directory: kind == b"directory", identity: String::from_utf8_lossy(identity).into_owned() })
        });
        let children = children.collect::<BTreeMap<_, _>>();
        children.get(catalog.as_os_str()).is_none_or(|child| child.is_directory).ok_or_else(|| refuse("its catalog is no directory"))?;
        let records = records?.into_iter().filter_map(|(path, entry)| match entry {
            Entry::File(record) => Some((path.file_name()?.to_owned(), record)),
            Entry::Link(_) => None,
        });
        let records = records.filter(|(name, _)| !name.as_bytes().starts_with(b".")).map(|(name, record)| {
            let name = name.into_string().map_err(|_| machine.malformed("directory name", None))?;
            let Record { owner, identity } = machine.decode::<Record<T>>(&name, &record)?;
            Ok::<_, MachineError>(((name.clone(), owner), (name, identity)))
        });
        let (owners, identities) = records.process_results(|records| records.unzip())?;
        let mounts = mounts.into_keys().filter(|path| *path != mount.path && path.starts_with(&mount.path)).collect();
        Ok(Self { machine, mount, catalog, device: device.number, owners, identities, children, mounts })
    }

    // --- [OWNERS]

    #[must_use]
    pub const fn owners(&self) -> &BTreeMap<String, T> { &self.owners }

    pub fn untracked(&self) -> impl Iterator<Item = &OsStr> {
        let visible = self.children.keys().map(OsString::as_os_str).filter(|name| !name.as_bytes().starts_with(b"."));
        visible.filter(|name| name.to_str().is_none_or(|name| !self.owners.contains_key(name)))
    }

    // --- [ACCESS]

    pub fn path(&self, name: &str) -> Result<PathBuf, MachineError> {
        match self.find(name)? {
            (Some(identity), Some(child)) if child.identity == *identity => Ok(self.mount.path.join(name)),
            (Some(_), Some(_)) => Err(self.refused(name, "it replaced the recorded directory")),
            (Some(_), None) => Err(self.refused(name, "it is missing")),
            (None, _) => Err(self.refused(name, "it has no owner")),
        }
    }

    pub async fn create(&self, name: &str, owner: &T) -> Result<PathBuf, MachineError> {
        const CREATE: &str = r#"
            test ! -e "$name" && test ! -L "$name" && test ! -e "$record" || refuse 'the name is taken'
            mkdir -p -- "$catalog"
            rm -rf -- "$new"
            mkdir -- "$new"
            identity=$(identify "$new")
            save
            mv -T -- "$new" "$name""#;
        match self.find(name)? {
            (None, None) => self.change(name, CREATE, "", Some(owner)).await,
            (Some(_), _) | (None, Some(_)) => Err(self.refused(name, "the name is taken")),
        }
    }

    pub async fn keep(&self, name: &str, owner: &T) -> Result<PathBuf, MachineError> {
        const KEEP: &str = r#"
            current=$name
            test -e "$name" || current=$new
            test -d "$current" || refuse 'it is missing'
            test "$(identify "$current")" = "$identity" || refuse 'it replaced the recorded directory'
            mkdir -p -- "$catalog"
            save
            test "$current" = "$name" || mv -T -- "$current" "$name""#;
        match self.find(name)? {
            (Some(identity), _) | (None, Some(Child { is_directory: true, identity })) => self.change(name, KEEP, identity, Some(owner)).await,
            (None, Some(Child { is_directory: false, .. }) | None) => Err(self.refused(name, "it is no directory")),
        }
    }

    // --- [REMOVAL]

    pub fn require_removable(&self, name: &str) -> Result<(), MachineError> {
        match self.find(name)? {
            (Some(identity), Some(child)) if child.identity != *identity => Err(self.refused(name, "it replaced the recorded directory")),
            (Some(_), _) | (None, None) => Ok(()),
            (None, Some(_)) => Err(self.refused(name, "it has no owner")),
        }
    }

    pub async fn remove(&self, name: &str) -> Result<(), MachineError> {
        const REMOVE: &str = r#"
            test ! -e "$name" || {
                test "$(identify "$name")" = "$identity" || refuse 'it replaced the recorded directory'
                mv -T -- "$name" "$old"
                sync -- .
            }
            rm -rf --one-file-system -- "$old" "$new"
            rm -f -- "$record""#;
        self.require_removable(name)?;
        match self.identities.get(name) {
            Some(identity) => self.change(name, REMOVE, identity, None).await.map(drop),
            None => Ok(()),
        }
    }

    // --- [CHANGES]

    fn find(&self, name: &str) -> Result<(Option<&String>, Option<&Child>), MachineError> {
        (!name.is_empty() && !name.starts_with('.') && !name.contains(['/', '\0', '\n'])).ok_or_else(|| self.machine.malformed("managed directory name", None))?;
        let path = self.mount.path.join(name);
        self.mounts.iter().all(|mounted| !mounted.starts_with(&path)).ok_or_else(|| self.refused(name, "another filesystem is mounted in it"))?;
        Ok((self.identities.get(name), self.children.get(OsStr::new(name))))
    }

    async fn change(&self, name: &str, change: &str, identity: &str, owner: Option<&T>) -> Result<PathBuf, MachineError> {
        const REFUSED: ExitStatus = ExitStatus::Exited(66);
        const NAMES: &str = r#"
            refuse() { printf '%s' "$1" >&2; exit 66; }
            identify() { TZ=UTC stat --printf='%i %w' -- "$1"; }
            save() {
                case $identity in *' -') refuse 'the filesystem reports no creation time';; esac
                (umask 077 && printf '{"identity":"%s","owner":%s}' "$identity" "$owner" >"$draft")
                sync -- "$draft"
                mv -fT -- "$draft" "$record"
                sync -- "$catalog"
            }
            set -e
            test "$(mountpoint -d -- "$1")" = "$2" || refuse 'another filesystem is mounted there'
            cd -- "$1"
            catalog=./$3 name=./$4 identity=$5 owner=$6
            record=$catalog/$4 draft=$catalog/.$4.record new=$catalog/.$4.new old=$catalog/.$4.old"#;
        let owner = serde_json::to_string(&owner).map_err(|source| self.machine.malformed(name, Some(source.into())))?;
        let words = [self.mount.path.as_os_str(), OsStr::new(&self.device), self.catalog.as_os_str(), OsStr::new(name), OsStr::new(identity), OsStr::new(&owner)];
        let output = self.machine.run(shell(&format!("{NAMES}\n{change}\nsync -- . \"$catalog\""), words), &[], Privilege::Root).await?;
        match output.status {
            REFUSED => Err(self.refused(name, &String::from_utf8_lossy(&output.stderr))),
            _ => self.machine.require_success(output, || format!("change the directory `{name}`")).map(|_| self.mount.path.join(name)),
        }
    }

    fn refused(&self, name: &str, reason: &str) -> MachineError { self.machine.failed(format!("use the directory `{name}` in `{}`: {reason}", self.mount.path.display()), None) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Mount {
    pub async fn directories<T, R, E>(&self, machine: &Machine, catalog: &Path, work: impl AsyncFnOnce(&Directories<'_, T>) -> Result<R, E>) -> Result<R, E>
    where
        T: Serialize + DeserializeOwned,
        E: From<MachineError>,
    {
        matches!(catalog.components().next(), Some(Component::Normal(part)) if part == catalog.as_os_str() && part.as_encoded_bytes().starts_with(b"."))
            .ok_or_else(|| machine.malformed("hidden directory catalog name", None))?;
        let lock = Path::new("/run/lock").join(format!("{}-{}.lock", env!("CARGO_PKG_NAME"), self.uuid));
        let locked = async { work(&Directories::read(machine, self, catalog).await?).await };
        machine.while_locked(&lock, Privilege::Root, locked, E::from).await
    }
}
