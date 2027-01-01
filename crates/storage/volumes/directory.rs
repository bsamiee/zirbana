use core::iter;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use uuid::Uuid;
use zirbana_machine::commands::shell;
use zirbana_machine::facts::storage::{MountInfo, mount_table, mounts_of_all_namespaces};
use zirbana_machine::{Machine, MachineError, ShellSession};

use crate::errors::{VolumeError, VolumeRefusal};
use crate::folders::{Direction, Kind, Record, subpath};
use crate::mounts::Mount;
use crate::trees::Tree;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const CATALOG: &str = ".volumes";

const NAME: &str = r#"name() { tr -cs '0-9a-f-' '\n' <"$1.lock" | cut -c 1-36 | grep -m 1 .; }"#;

const READ: &str = r#"
    for volume do
        name= record= former=.
        { true <"$volume"; } 2>/dev/null
        while test "$name" != "$former"; do
            test -s "$volume.lock" || { name=; break; }
            former=$name name=$(name "$volume" || echo '?')
            record=$(cat -- "$volume.$name.json" 2>/dev/null) && break
        done
        test -n "$record" || test ! -e "$volume.$name.json" || cat -- "$volume.$name.json" >/dev/null || exit
        test -n "$name" || test ! -d "$volume" || name=$(find "$volume" -mindepth 3 -printf '?' -quit) || test ! -d "$volume" || exit
        printf '%s\n' "${volume##*/}" "$name" "$record"
        (cd -- "$volume" 2>/dev/null && printf '%s ' *-*-*-*-*)
        echo
        for lock in "$volume".*.transfer; do
            test ! -e "$lock" || (exec 8<"$lock" && flock -s -n 8) 2>/dev/null || test ! -e "$lock" || { lock=${lock%.transfer} && printf '%s ' "${lock##*.}"; }
        done
        echo
    done"#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Use {
    pub path: PathBuf,
    pub mount_point: PathBuf,
    pub program: String,
}

#[derive(Debug, Clone)]
pub(crate) struct Directory {
    pub(crate) machine: Machine,
    pub(crate) mount: Mount,
    pub(crate) id: Uuid,
    pub(crate) site: Tree,
}

impl Directory {
    pub(crate) fn path(&self) -> PathBuf { self.mount.directory(self.id) }
    pub(crate) fn files(&self, folder: Uuid) -> PathBuf { self.path().join(subpath(folder)) }
    pub(crate) fn tree(&self, folder: Uuid) -> Tree { Tree::new(self.site.machine.clone(), self.site.path.join(subpath(folder))) }
    pub(crate) fn refused(&self, refusal: VolumeRefusal) -> VolumeError { refusal.at(&self.machine, self.path()) }

    // --- [LOCKS]

    pub(crate) async fn while_locked<T, E: From<VolumeError>>(&self, access: Access, work: impl AsyncFnOnce(Ledger) -> Result<T, E>) -> Result<T, E> {
        const HOLD: &str = r#"
            volume=$1 access=$2 create=$3
            shift 3
            test -z "$create" || { mkdir -p -- "${volume%/*}" && : >>"$volume.lock"; } || exit
            test ! -e "$volume.lock" || { exec 9<>"$volume.lock" && flock "$access" 9; } || exit
            exec "$@""#;
        const HELD: &str = r#"test -h /dev/fd/9 || test ! -e "$1.lock" || exit 0"#;
        let wrapper = shell(HOLD).args([self.path()]).args(access.words());
        let working = async |session: ShellSession| {
            let reply = session.exec(shell(&[HELD, NAME, READ].join("\n")).args([self.path()])).await.map_err(VolumeError::from)?;
            let page = Page::read_all(&self.machine, &reply).map_err(VolumeError::from)?.pop().ok_or_else(|| self.refused(VolumeRefusal::Superseded))?;
            work(Ledger { page, directory: self.clone(), session }).await
        };
        self.machine.with_shell(&wrapper, working).await.map_err(VolumeError::from)?
    }

    // --- [USES]

    pub(crate) async fn uses(&self, path: &Path) -> Result<BTreeSet<Use>, VolumeError> {
        let table = mount_table(&self.machine).await?;
        let place = path.ancestors().find_map(|folder| {
            let (filesystem, root) = origin(table.get(folder)?);
            Some((filesystem, root.join(path.strip_prefix(folder).ok()?)))
        });
        let uses = mounts_of_all_namespaces(&self.machine).await?.into_iter().filter_map(|(program, mount)| {
            let ((filesystem, root), (own, place)) = (origin(&mount), place.as_ref()?);
            let path = root.strip_prefix(place).ok().filter(|_| filesystem == *own)?.to_owned();
            Some(Use { path, mount_point: mount.mount_point, program })
        });
        Ok(uses.collect())
    }

    pub(crate) async fn require_unused(&self, path: &Path) -> Result<(), VolumeError> {
        let mounts = self.uses(path).await?.into_iter().map(|mount| mount.mount_point).collect::<BTreeSet<_>>();
        mounts.is_empty().ok_or_else(|| VolumeRefusal::InUse(mounts).at(&self.machine, path.to_owned()))
    }

    pub(crate) async fn removable(&self, page: &Page) -> Result<Option<Record>, VolumeError> {
        match &page.record {
            Err(VolumeRefusal::Vacant) => Ok(None),
            Err(refusal) => Err(self.refused(refusal.clone())),
            Ok(_) if !page.transfers.is_empty() => Err(self.refused(VolumeRefusal::Busy)),
            Ok(record) => self.require_unused(&self.path()).await.map(|()| Some(record.clone())),
        }
    }

    // --- [REMOVAL]

    pub(crate) async fn delete(&self, folders: &BTreeSet<Uuid>) -> Result<(), VolumeError> {
        const DELETE: &str = r#"cd -- "$1" && shift && exec rm -rf --one-file-system -- "$@""#;
        if folders.is_empty() {
            return Ok(());
        }
        let words = iter::once(self.site.path.clone().into_os_string()).chain(folders.iter().map(|folder| folder.to_string().into()));
        Ok(self.site.machine.exec(shell(DELETE).args(words)).await.map(drop)?)
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Access {
    Read,
    Change,
    Create,
}

impl Access {
    const fn words(self) -> [&'static str; 2] {
        match self {
            Self::Read => ["-s", ""],
            Self::Change => ["-x", ""],
            Self::Create => ["-x", "create"],
        }
    }
}

#[derive(Debug)]
pub(crate) struct Page {
    pub(crate) id: Uuid,
    pub(crate) record: Result<Record, VolumeRefusal>,
    pub(crate) folders: Option<BTreeSet<Uuid>>,
    pub(crate) transfers: BTreeSet<Direction>,
    name: Option<Uuid>,
}

impl Page {
    pub(crate) async fn read_catalog(machine: &Machine, catalog: &Path) -> Result<Vec<Self>, MachineError> {
        const EACH: &str = r#"
            cd -- "$1" 2>/dev/null || exit 0
            set -- $(printf '%s\n' *-*-*-*-* | cut -c 1-36 | sort -u)"#;
        Self::read_all(machine, &machine.exec(shell(&[NAME, EACH, READ].join("\n")).args([catalog])).await?)
    }

    pub(crate) fn open(&self) -> Result<&Record, VolumeRefusal> {
        let record = self.record.as_ref().map_err(VolumeRefusal::clone)?;
        self.folders.as_ref().map(|_| record).ok_or(VolumeRefusal::Missing)
    }

    fn read_all(machine: &Machine, reply: &[u8]) -> Result<Vec<Self>, MachineError> {
        let lines = reply.split(|&byte| byte == b'\n').collect::<Vec<_>>();
        let volumes = lines.as_chunks::<5>().0.iter().filter_map(|&[id, name, record, folders, transfers]| Some((identity(id)?, name, record, folders, transfers)));
        let pages = volumes.map(|(id, name, record, folders, transfers)| {
            let record = match (name, record) {
                ([], _) => Err(VolumeRefusal::Vacant),
                (_, []) => Err(VolumeRefusal::Unreadable),
                (_, record) => Ok(machine.decode("record of a volume", record)?),
            };
            let folders = (!folders.is_empty()).then(|| folders.split(|&byte| byte == b' ').filter_map(identity).collect());
            let transfers = transfers.split(|&byte| byte == b' ').filter_map(|direction| str::from_utf8(direction).ok()?.parse().ok()).collect();
            Ok(Self { id, record, folders, transfers, name: identity(name) })
        });
        pages.collect()
    }
}

#[derive(Debug)]
pub(crate) struct Ledger {
    pub(crate) page: Page,
    directory: Directory,
    session: ShellSession,
}

impl Ledger {
    pub(crate) fn open<C: Kind>(&self) -> Result<Record<C>, VolumeError> {
        let record = self.page.open().cloned().and_then(|record| Ok(Record { contents: C::try_from(record.contents)?, ..record }));
        record.map_err(|refusal| self.directory.refused(refusal))
    }

    pub(crate) async fn save(self, record: &Record) -> Result<(), VolumeError> {
        const SAVE: &str = r#"
            umask 077
            volume=$1 next=$2 record=$3
            set -- "$volume".*.json
            printf %s "$record" >"$volume.$next.json" && sync -- "$volume.$next.json" "${volume%/*}" || exit
            failure=$(printf %s "$next" | dd conv=notrunc,fsync status=none 2>&1 >&9) || { printf '%s\n%s' "$(name "$volume")" "$failure"; exit 0; }
            rm -f -- "$@" 2>/dev/null || :"#;
        let Self { page: Page { name, .. }, directory, session } = self;
        let next = Uuid::new_v4();
        let words = [directory.path().into_os_string(), next.to_string().into(), OsString::from_vec(serde_json::to_vec(record)?)];
        let refused = session.exec(shell(&[NAME, SAVE].join("\n")).args(words)).await?;
        let refusal = refused.split_once(|&byte| byte == b'\n').map(|(present, reason)| match identity(present) {
            present if present != name && present != Some(next) => VolumeRefusal::Superseded,
            _ => VolumeRefusal::Unwritten(String::from_utf8_lossy(reason).into_owned()),
        });
        refusal.map_or(Ok(()), |refusal| Err(directory.refused(refusal)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn origin(mount: &MountInfo) -> (String, PathBuf) {
    match mount.mount_source.as_deref() {
        Some(source) if mount.fs_type.starts_with("nfs") => (String::new(), source.into()),
        Some(_) | None => (mount.majmin.clone(), mount.root.as_str().into()),
    }
}

fn identity(name: &[u8]) -> Option<Uuid> { Uuid::try_parse_ascii(name).ok() }
