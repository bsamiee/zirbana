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
use strum::VariantArray;
use tokio::io::{AsyncRead, AsyncWriteExt};
use tokio::task::spawn_blocking;
use tokio::time::{Instant, timeout};
use walkdir::WalkDir;
use zirbana_machine::commands::shell;
use zirbana_machine::files::Owner;
use zirbana_machine::{Machine, MachineError, ShellSession};
use zirbana_terminal::process::{ExitStatus, ignore_closed, line};

use crate::errors::{VolumeError, VolumeRefusal};
use crate::folders::Permissions;
use crate::manifest::{Manifest, Node, PERMISSIONS};
use crate::mounts::Mount;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Pause<'mounts> {
    pub writers: &'mounts [(&'mounts Machine, &'mounts Mount)],
    pub limit: Duration = Duration::from_mins(1),
    pub within: Duration = Duration::from_mins(5),
}

impl Pause<'_> {
    pub(crate) async fn flush(self) -> Result<(), VolumeError> {
        let flushing = self.writers.iter().map(async |(machine, mount)| Tree::new(machine.root(), &mount.path).flush().await);
        join_all(flushing).await.into_iter().collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Basis {
    Linked(PathBuf),
    Copied(PathBuf),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, strum::Display, strum::VariantArray)]
enum Attribute {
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

#[derive(Debug)]
struct Copied {
    refused: BTreeSet<Attribute>,
    remarks: String,
    has_vanished: bool,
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
    pub(crate) fn refused(&self, refusal: VolumeRefusal) -> VolumeError { refusal.at(&self.machine, self.path.clone()) }

    pub(crate) async fn while_open<T, E: From<VolumeError>>(&self, read: impl AsyncFnOnce(Self) -> Result<T, E>) -> Result<T, E> {
        const OPEN: &str = r#"cd -- "$1" && shift && exec "$@""#;
        const HANDLE: &str = r#"printf '/proc/%s/cwd/.' "$$""#;
        let reading = async |session: ShellSession| {
            let handle = OsString::from_vec(session.exec(shell(HANDLE)).await.map_err(VolumeError::from)?);
            read(Self { handle: Some(handle.into()), ..self.clone() }).await
        };
        self.machine.with_shell(&shell(OPEN).args([&self.path]), reading).await.map_err(VolumeError::from)?
    }

    pub(crate) async fn flush(&self) -> Result<(), VolumeError> { Ok(self.machine.exec([Path::new("sync"), Path::new("--file-system"), Path::new("--"), self.path()]).await.map(drop)?) }

    pub(crate) async fn clones(&self) -> Result<bool, VolumeError> {
        const PROBE: &str = r#"
            probe=$(mktemp -- "$1/.probe.XXXXXX") && exec 3<>"$probe" && rm -- "$probe" || exit
            probe=$(mktemp -- "$1/.probe.XXXXXX") && exec 4<>"$probe" && rm -- "$probe" || exit
            printf x >&3
            cp --reflink=always -- /dev/fd/3 /dev/fd/4 2>/dev/null && printf cloned || :"#;
        Ok(!self.machine.exec(shell(PROBE).args([&self.path])).await?.is_empty())
    }

    pub(crate) async fn reflink(&self, stage: &Self, options: &[&str]) -> Result<(), VolumeError> {
        let words = ["cp", "-a", "--reflink=always", "-T"].into_iter().chain(options.iter().copied()).chain(["--"]).map(Path::new);
        Ok(stage.machine.exec(words.chain([self.files(), stage.path()])).await.map(drop)?)
    }

    pub(crate) async fn dress(&self, Permissions { owner, mode }: &Permissions, depth: Depth) -> Result<(), VolumeError> {
        const DRESS: &str = r#"
            user=${2%%:*} group=${2#"${2%%:*}"}
            test -z "$2" || chown "$4" -- "$user${group:-:$(id -g -- "$user" 2>/dev/null || echo 0)}" "$1" || exit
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

    // --- [TRANSFERS]

    pub(crate) async fn copy_at_standstill<E: From<VolumeError>>(
        &self,
        stage: &Self,
        basis: Option<Basis>,
        keeping: impl Future<Output = Result<(), VolumeError>>,
        pause @ Pause { limit, within, .. }: Pause<'_>,
        pausing: impl Future<Output = Result<(), E>>,
    ) -> Result<String, E> {
        let looking = async |basis: Option<Basis>, refused: &BTreeSet<Attribute>| {
            let started = Instant::now();
            let copied = self.copy(stage, basis, refused).await?;
            Ok::<_, VolumeError>((started.elapsed(), copied))
        };
        self.machine.ensure_program("rsync", "rsync", within).await.map_err(VolumeError::from)?;
        let (first, Copied { refused, remarks, .. }) = looking(basis, &BTreeSet::new()).await?;
        let look = if first > limit { looking(None, &refused).await?.0 } else { first };
        let slow = || self.refused(VolumeRefusal::Slow { limit, look: Some(look) });
        keeping.await?;
        (look <= limit).ok_or_else(slow)?;
        pausing.await?;
        let last = async {
            pause.flush().await?;
            self.copy(stage, None, &refused).await
        };
        let Copied { has_vanished, .. } = timeout(limit, last).await.map_err(|_| slow())??;
        (!has_vanished).ok_or_else(|| self.refused(VolumeRefusal::Changed))?;
        Ok(remarks)
    }

    async fn copy(&self, stage: &Self, basis: Option<Basis>, refused: &BTreeSet<Attribute>) -> Result<Copied, VolumeError> {
        const COPY: &str = r#"
            source=$1 target=$2 basis=$3
            shift 3
            for folder in "$source" ${basis:+"$basis"}; do
                case $(stat -f -c %T -- "$folder") in nfs*)
                    find "$folder" -type f -print0 | xargs -0r -n 256 -P 8 sh -c 'for file do true <"$file" || :; done' sh;;
                esac
            done
            rsync --archive --hard-links --sparse --numeric-ids --modify-window=-1 --delete "$@" -- "$source/" "$target/"
            status=$?
            case $status in 0|24) sync --file-system -- "$target" || exit;; esac
            exit "$status""#;
        let (read, compared) = match &basis {
            None => (Path::new(""), None),
            Some(Basis::Linked(folder)) => (Path::new(""), Some([Path::new("--link-dest"), folder])),
            Some(Basis::Copied(folder)) => (folder.as_path(), Some([Path::new("--copy-dest"), folder])),
        };
        let script = shell(COPY).args([self.files(), stage.path(), read]).args(compared.into_iter().flatten());
        let copying = async |refused: &BTreeSet<Attribute>| {
            let options = Attribute::VARIANTS.iter().filter(|attribute| !refused.contains(attribute)).flat_map(|attribute| attribute.options());
            self.machine.run(script.clone().args(options)).await
        };
        let first = copying(refused).await?;
        let complaints = String::from_utf8_lossy(first.stderr.trim_ascii_end()).into_owned();
        let found = Attribute::VARIANTS.iter().filter(|attribute| refused.contains(attribute) || complaints.contains(attribute.complaint())).copied().collect::<BTreeSet<_>>();
        let output = if found == *refused { first } else { copying(&found).await? };
        let has_vanished = match output.status {
            ExitStatus::Exited(24) => true,
            ExitStatus::Exited(23) if has_only_lost_files(&output.stderr) => true,
            _ => self.machine.require_success(output, "rsync").map(|_| false)?,
        };
        let lost = (!found.is_empty()).then(|| format!("the filesystem takes no {} of these files\n{complaints}", found.iter().format(" and ")).trim_end().to_owned());
        Ok(Copied { refused: found, remarks: lost.unwrap_or_default(), has_vanished })
    }

    pub(crate) async fn link(&self, shared: &Manifest, stage: &Self) -> Result<(), VolumeError> {
        const LINK: &str = r#"
            cd -- "$1" && exec xargs -0r sh -c '
                cp -al --parents --target-directory="$0" -- "$@" 2>/dev/null ||
                    exec cp -a --reflink=auto --remove-destination --parents --target-directory="$0" -- "$@"' "$2""#;
        let linking = stage.machine.open(shell(LINK).args([&self.path, &stage.path])).await?;
        Ok(linking.success(names(shared.0.keys()).as_slice()).await.map(drop)?)
    }

    pub(crate) async fn send(&self, contents: &Manifest, stage: &Self) -> Result<(), VolumeError> {
        const PACK: &str = r#"pack() { COPYFILE_DISABLE=1 tar --create --file=- --directory="$1" --no-xattrs --no-acls --no-recursion --null --files-from=-; }"#;
        const UNPACK: &str = r#"unpack() { tar --extract --file=- --directory="$1" --no-same-owner --same-permissions; }"#;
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
}

#[derive(Debug, Clone, Copy, strum::IntoStaticStr)]
pub(crate) enum Depth {
    #[strum(to_string = "-h")]
    Root,
    #[strum(to_string = "-hR")]
    Files,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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

fn has_only_lost_files(stderr: &[u8]) -> bool {
    let complaints = String::from_utf8_lossy(stderr);
    let mut complaints = complaints.lines().filter(|line| line.starts_with("rsync: ")).peekable();
    complaints.peek().is_some() && complaints.all(|line| line.ends_with("No such file or directory (2)"))
}
