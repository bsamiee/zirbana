use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use futures::future::{join, join_all};
use hex::FromHex;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use strum::VariantArray;
use tokio::io::{AsyncRead, AsyncWriteExt};
use tokio::task::spawn_blocking;
use walkdir::WalkDir;
use zirbana_machine::commands::shell;
use zirbana_machine::files::Owner;
use zirbana_machine::{Machine, MachineError, ShellSession};
use zirbana_terminal::process::{ExitStatus, ignore_closed, line};

use crate::errors::{VolumeError, VolumeRefusal};
use crate::folders::Permissions;
use crate::manifest::{Manifest, Node, PERMISSIONS};
use crate::mounts::Mount;

// --- [VALUES] --------------------------------------------------------------------------

const PACK: &str = r#"pack() { COPYFILE_DISABLE=1 tar --create --file=- --directory="$1" --no-xattrs --no-acls --no-recursion --null --files-from=-; }"#;

const UNPACK: &str = r#"unpack() { tar --extract --file=- --directory="$1" --no-same-owner --same-permissions; }"#;

const CLONES: &str = r#"
    clones() (
        probe=$(mktemp -- "$1/.probe.XXXXXX") && exec 3<>"$probe" && rm -- "$probe" || exit 2
        probe=$(mktemp -- "$1/.probe.XXXXXX") && exec 4<>"$probe" && rm -- "$probe" || exit 2
        printf x >&3
        cp --reflink=always -- /dev/fd/3 /dev/fd/4 2>/dev/null || exit 1
    )"#;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [LISTINGS]

impl Node {
    fn parse(node: &[u8], target: &[u8], digest: impl FnOnce(&str) -> Option<[u8; 32]>) -> Option<Self> {
        let [kind, mode, bytes, stated] = str::from_utf8(node).ok()?.split(' ').collect_array()?;
        let mode = u32::from_str_radix(mode, 8).ok()? & PERMISSIONS;
        Some(match kind {
            "d" => Self::Folder { mode },
            "f" => Self::File { mode, bytes: bytes.parse().ok()?, digest: digest(stated)? },
            "l" => Self::Link { target: OsStr::from_bytes(target).to_owned() },
            _ => Self::Other,
        })
    }
}

impl Manifest {
    pub(crate) fn parse<'listing>(nodes: impl IntoIterator<Item = [&'listing [u8]; 3]>, digest: impl Fn(&OsStr, &str) -> Option<[u8; 32]>) -> Option<Self> {
        let nodes = nodes.into_iter().map(|[node, path, target]| {
            let path = OsStr::from_bytes(path);
            Node::parse(node, target, |stated| digest(path, stated)).map(|node| (path.to_owned(), node))
        });
        nodes.collect::<Option<_>>().map(Self)
    }

    pub(crate) fn digest(&self, path: &OsStr) -> Option<[u8; 32]> { if let Node::File { digest, .. } = self.0.get(path)? { Some(*digest) } else { None } }

    pub(crate) fn split(self, present: &Self) -> (Self, Self) {
        let is_shared = |(path, node): &(OsString, Node)| matches!(node, Node::File { .. }) && present.0.get(path) == Some(node);
        let (shared, missing) = self.0.into_iter().partition(is_shared);
        (Self(shared), Self(missing))
    }
}

// --- [COPIES]

#[derive(Debug, Clone, Copy)]
pub enum Writers<'mounts> {
    Running,
    Stopped(&'mounts [(&'mounts Machine, &'mounts Mount)]),
}

impl Writers<'_> {
    pub(crate) async fn flush(self) -> Result<(), VolumeError> {
        let mounts: &[(&Machine, &Mount)] = match self {
            Self::Running => &[],
            Self::Stopped(mounts) => mounts,
        };
        let flushing = mounts.iter().map(async |(machine, mount)| machine.root().exec([Path::new("sync"), Path::new("--file-system"), Path::new("--"), &mount.path]).await);
        Ok(join_all(flushing).await.into_iter().collect::<Result<Vec<_>, _>>().map(drop)?)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Basis {
    Linked(PathBuf),
    Copied(PathBuf),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, strum::Display, strum::VariantArray)]
#[serde(rename_all = "camelCase")]
pub enum Attribute {
    #[strum(to_string = "access control lists")]
    Acls,
    #[strum(to_string = "extended attributes")]
    Xattrs,
}

impl Attribute {
    const fn options(self) -> &'static [&'static str] {
        match self {
            Self::Acls => &["--acls"],
            Self::Xattrs => &["--xattrs", "--filter=-x security.selinux"],
        }
    }

    const fn complaint(self) -> &'static str {
        match self {
            Self::Acls => "set_acl:",
            Self::Xattrs => "xattr(",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Copied {
    pub files: u64,
    pub refused: BTreeSet<Attribute>,
    pub remarks: String,
}

// --- [TREES]

#[derive(Debug, Clone, Copy, strum::IntoStaticStr)]
pub(crate) enum Depth {
    #[strum(to_string = "-h")]
    Root,
    #[strum(to_string = "-hR")]
    Files,
}

#[derive(Debug, Clone)]
pub struct Tree {
    pub(crate) machine: Machine,
    pub(crate) path: PathBuf,
    pub(crate) manifest: Option<PathBuf> = None,
    pub(crate) handle: Option<PathBuf> = None,
}

impl Tree {
    pub fn new(machine: Machine, path: impl Into<PathBuf>) -> Self { Self { machine, path: path.into(), .. } }

    pub fn path(&self) -> &Path { &self.path }

    pub(crate) fn files(&self) -> &Path { self.handle.as_ref().unwrap_or(&self.path) }

    pub(crate) async fn while_open<T, E: From<VolumeError>>(&self, read: impl AsyncFnOnce(Self) -> Result<T, E>) -> Result<T, E> {
        const OPEN: &str = r#"cd -- "$1" && shift && exec "$@""#;
        const HANDLE: &str = r#"printf '/proc/%s/cwd/.' "$$""#;
        let reading = async |session: ShellSession| {
            let handle = OsString::from_vec(session.exec(shell(HANDLE)).await.map_err(VolumeError::from)?);
            read(Self { handle: Some(handle.into()), ..self.clone() }).await
        };
        self.machine.with_shell(&shell(OPEN).args([&self.path]), reading).await.map_err(VolumeError::from)?
    }

    pub(crate) fn refused(&self, refusal: VolumeRefusal) -> VolumeError { refusal.at(&self.machine, self.path.clone()) }

    pub(crate) async fn clones(&self) -> Result<bool, VolumeError> {
        const PROBE: &str = r#"clones "$1"; case $? in 0) printf cloned;; 1) ;; *) exit 1;; esac"#;
        Ok(!self.machine.exec(shell(&[CLONES, PROBE].join("\n")).args([&self.path])).await?.is_empty())
    }

    pub(crate) async fn dress(&self, Permissions { owner, mode }: &Permissions, depth: Depth) -> Result<(), VolumeError> {
        const DRESS: &str = r#"
            set -e
            case $2 in
                '') ;;
                *:*) chown "$4" -- "$2" "$1";;
                *) chown "$4" -- "$2:$(id -g -- "$2" 2>/dev/null || echo 0)" "$1";;
            esac
            test -z "$3" || chmod -- "$3" "$1""#;
        let (owner, mode) = (owner.as_ref().map_or_default(Owner::to_string), mode.map_or_default(|mode| format!("{mode:o}")));
        let command = shell(DRESS).args([&self.path]).args([owner.as_str(), &mode, depth.into()]);
        Ok(self.machine.exec(command).await.map(drop)?)
    }

    // --- [MANIFESTS]

    pub(crate) async fn manifest(&self) -> Result<Manifest, VolumeError> {
        let Some(stored) = &self.manifest else { return self.scan(Manifest::default()).await };
        let malformed = || self.machine.malformed("manifest of a version", None);
        let listing = self.machine.read(stored).await?.ok_or_else(malformed)?;
        let nodes = self.machine.split_records::<3>("files of a version", &listing)?;
        Ok(Manifest::parse(nodes, |_, digest| <[u8; 32]>::from_hex(digest).ok()).ok_or_else(malformed)?)
    }

    pub(crate) async fn scan(&self, known: Manifest) -> Result<Manifest, VolumeError> {
        let manifest = if self.machine.is_this_process() {
            let path = self.path.clone();
            spawn_blocking(move || walk(&path, &known)).await.map_err(io::Error::from).flatten().map_err(MachineError::from)?
        } else {
            self.listed(&known).await?
        };
        match manifest.0.iter().find(|(_, node)| **node == Node::Other) {
            Some((path, _)) => Err(VolumeRefusal::Special.at(&self.machine, self.path.join(path))),
            None => Ok(manifest),
        }
    }

    async fn listed(&self, known: &Manifest) -> Result<Manifest, VolumeError> {
        const NODES: &str = r#"cd -- "$1" && exec find . -mindepth 1 -printf '%y %m %s \0%P\0%l\0'"#;
        const DIGESTS: &str = r#"cd -- "$1" && exec xargs -0r sha256sum --zero --"#;
        let listing = self.machine.exec(shell(NODES).args([&self.path])).await?;
        let nodes = self.machine.split_records::<3>("files of a volume", &listing)?;
        let unread = nodes.iter().filter(|[node, path, _]| node.starts_with(b"f") && !known.0.contains_key(OsStr::from_bytes(path))).map(|[_, path, _]| OsStr::from_bytes(path));
        let answer = self.machine.open(shell(DIGESTS).args([&self.path])).await?.success(names(unread).as_slice()).await?;
        let digests = self.machine.split_records::<1>("digests of a volume", &answer)?.into_iter().map(|[line]| {
            let (digest, path) = line.split_at_checked(2 * size_of::<[u8; 32]>())?;
            Some((OsStr::from_bytes(path.strip_prefix(b"  ./")?), <[u8; 32]>::from_hex(digest).ok()?))
        });
        let digests = digests.collect::<Option<BTreeMap<_, _>>>().ok_or_else(|| self.machine.malformed("digest of a file", None))?;
        Manifest::parse(nodes, |path, _| known.digest(path).or_else(|| digests.get(path).copied())).ok_or_else(|| self.refused(VolumeRefusal::Changed))
    }

    // --- [ARCHIVES]

    pub async fn archive(&self) -> Result<impl AsyncRead + Send + Unpin + use<>, VolumeError> {
        const ARCHIVE: &str = r#"exec tar --create --file=- --directory="$1" --numeric-owner --acls --xattrs --sparse ."#;
        let mut archive = self.machine.hold(shell(ARCHIVE).args([&self.path])).await?;
        drop(archive.shutdown().await);
        Ok(archive)
    }

    pub(crate) async fn unpack(&self, archive: impl AsyncRead) -> Result<String, VolumeError> {
        const EXTRACT: &str =
            r#"chmod g-s -- "$1" && exec tar --extract --file=- --directory="$1" --numeric-owner --same-owner --same-permissions --acls --xattrs --xattrs-include='*' --warning=no-timestamp"#;
        let command = shell(EXTRACT).args([&self.path]);
        let output = self.machine.open(&command).await?.output(archive).await?;
        let remarks = String::from_utf8_lossy(output.stderr.trim_ascii_end()).into_owned();
        Ok(self.machine.require_success(output, line(&command)).map(|_| remarks)?)
    }

    // --- [TRANSFER]

    pub(crate) async fn link(&self, shared: &Manifest, stage: &Self) -> Result<(), VolumeError> {
        const LINK: &str = r#"
            cd -- "$1" && exec xargs -0r sh -c '
                cp -al --parents --target-directory="$0" -- "$@" 2>/dev/null ||
                    exec cp -a --reflink=auto --remove-destination --parents --target-directory="$0" -- "$@"' "$2""#;
        let linking = stage.machine.open(shell(LINK).args([&self.path, &stage.path])).await?;
        Ok(linking.success(names(shared.0.keys()).as_slice()).await.map(drop)?)
    }

    pub(crate) async fn send(&self, contents: &Manifest, stage: &Self) -> Result<(), VolumeError> {
        const RELAY: &str = r#"failed=$({ { pack "$1" || printf 1 >&3; } | unpack "$2" >&2; } 3>&1) && test -z "$failed""#;
        let names = names(contents.0.keys());
        if self.machine.is_beside(&stage.machine) {
            let relay = stage.machine.open(shell(&[PACK, UNPACK, RELAY].join("\n")).args([&self.path, &stage.path])).await?;
            return Ok(relay.success(names.as_slice()).await.map(drop)?);
        }
        let (archive, mut selection) = tokio::io::split(self.machine.hold(shell(&[PACK, r#"pack "$1""#].join("\n")).args([&self.path])).await?);
        let selecting = async {
            selection.write_all(&names).await?;
            selection.shutdown().await
        };
        let unpacking = stage.machine.open(shell(&[UNPACK, r#"unpack "$1""#].join("\n")).args([&stage.path])).await?.success(archive);
        let (selected, unpacked) = join(selecting, unpacking).await;
        unpacked?;
        Ok(ignore_closed(selected).map_err(MachineError::from)?)
    }

    pub async fn copy(&self, target: &Path, basis: Option<Basis>, refused: &BTreeSet<Attribute>, writers: Writers<'_>, within: Duration) -> Result<Copied, VolumeError> {
        const COPY: &str = r#"
            look() {
                case $(stat -f -c %T -- "$1") in nfs*)
                    find "$1" -type f -print0 | xargs -0r -n 256 -P 8 sh -c 'for file do true <"$file" || :; done' sh;;
                esac
            }
            source=$1 target=$2 kind=$3 basis=$4
            shift 4
            case $kind in
                linked) set -- "--link-dest=$basis" "$@";;
                copied)
                    if test -z "$(ls -A -- "$target")" && clones "$target"; then
                        cp -a --no-preserve=links --reflink=always -T -- "$basis" "$target" || exit
                    else
                        look "$basis"
                        set -- "--copy-dest=$basis" "$@"
                    fi;;
            esac
            look "$source"
            rsync --archive --hard-links --sparse --numeric-ids --modify-window=-1 --delete --stats --no-human-readable "$@" -- "$source/" "$target/"
            status=$?
            case $status in 0|24) sync --file-system -- "$target" || exit;; esac
            exit "$status""#;
        self.machine.ensure_program("rsync", "rsync", within).await?;
        writers.flush().await?;
        let (kind, basis) = match basis {
            None => ("", PathBuf::new()),
            Some(Basis::Linked(basis)) => ("linked", basis),
            Some(Basis::Copied(basis)) => ("copied", basis),
        };
        let script = shell(&[CLONES, COPY].join("\n")).args([self.files(), target, Path::new(kind), &basis]);
        let copying = async |refused: &BTreeSet<Attribute>| {
            let options = Attribute::VARIANTS.iter().filter(|attribute| !refused.contains(attribute)).flat_map(|attribute| attribute.options());
            self.machine.run(script.clone().args(options)).await
        };
        let first = copying(refused).await?;
        let complaints = String::from_utf8_lossy(first.stderr.trim_ascii_end()).into_owned();
        let found = Attribute::VARIANTS.iter().filter(|attribute| refused.contains(attribute) || complaints.contains(attribute.complaint())).copied().collect::<BTreeSet<_>>();
        let output = if found == *refused { first } else { copying(&found).await? };
        let stats = match (output.status, writers) {
            (ExitStatus::Exited(24), Writers::Running) => output.stdout,
            (ExitStatus::Exited(24), Writers::Stopped(_)) => return Err(self.refused(VolumeRefusal::Changed)),
            _ => self.machine.require_success(output, "rsync")?,
        };
        let regular = |line: &str| line.strip_prefix("Number of files: ")?.split_once("reg: ")?.1.split([',', ')']).next()?.parse().ok();
        let files = String::from_utf8_lossy(&stats).lines().find_map(regular).unwrap_or(0);
        let lost = (!found.is_empty()).then(|| format!("the filesystem takes no {} of these files\n{complaints}", found.iter().format(" and ")).trim_end().to_owned());
        Ok(Copied { files, refused: found, remarks: lost.unwrap_or_default() })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn walk(root: &Path, known: &Manifest) -> io::Result<Manifest> {
    let nodes = WalkDir::new(root).min_depth(1).into_iter().map(|entry| {
        let entry = entry?;
        let (path, name) = (entry.path(), entry.relative_path().as_os_str());
        let metadata = fs_err::symlink_metadata(path)?;
        let mode = metadata.mode() & PERMISSIONS;
        let node = match metadata.file_type() {
            kind if kind.is_dir() => Node::Folder { mode },
            kind if kind.is_symlink() => Node::Link { target: fs_err::read_link(path)?.into_os_string() },
            kind if kind.is_file() => match known.digest(name) {
                Some(digest) => Node::File { mode, bytes: metadata.len(), digest },
                None => Node::file(mode, |output| io::copy(&mut fs_err::File::open(path)?, output))?,
            },
            _ => Node::Other,
        };
        Ok::<_, io::Error>((name.to_owned(), node))
    });
    nodes.collect::<io::Result<_>>().map(Manifest)
}

fn names(files: impl IntoIterator<Item: AsRef<OsStr>>) -> Vec<u8> { files.into_iter().flat_map(|file| [b"./", file.as_ref().as_bytes(), b"\0"].concat()).collect() }
