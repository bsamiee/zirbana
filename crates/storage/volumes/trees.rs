use core::iter;
use core::time::Duration;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use futures::future::{join, join_all};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::task::spawn_blocking;
use zirbana_machine::commands::shell;
use zirbana_machine::files::Content;
use zirbana_machine::{Machine, MachineError};
use zirbana_terminal::process::{ignore_closed, line};

use crate::errors::VolumeError;
use crate::manifest::{Manifest, Node, PERMISSIONS};
use crate::mounts::Mount;

// --- [VALUES] --------------------------------------------------------------------------

const DIGESTS: &str = "digests";

const NODES: &str = "nodes";

const CLONES: &str = r#"
    clones() (
        probe=$(mktemp -- "$1/.probe.XXXXXX") && exec 3<>"$probe" && rm -- "$probe" || exit 2
        probe=$(mktemp -- "$1/.probe.XXXXXX") && exec 4<>"$probe" && rm -- "$probe" || exit 2
        printf x >&3
        cp --reflink=always -- /dev/fd/3 /dev/fd/4 2>/dev/null || exit 1
    )"#;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [MANIFESTS]

impl Node {
    fn read(kind: &[u8], target: &[u8]) -> Option<Self> {
        let [kind, mode, bytes] = str::from_utf8(kind).ok()?.split(' ').collect_array()?;
        let mode = u32::from_str_radix(mode, 8).ok()? & PERMISSIONS;
        match kind {
            "d" => Some(Self::Folder { mode }),
            "f" => Some(Self::File { mode, bytes: bytes.parse().ok()? }),
            "l" => Some(Self::Link { target: OsStr::from_bytes(target).to_owned() }),
            _ => None,
        }
    }
}

impl Manifest {
    pub(crate) fn placements(&self, folder: &Path) -> [(PathBuf, Content); 2] {
        let [nodes, digests] = self.encode();
        [(folder.join(NODES), Content::file(nodes, 0o600)), (folder.join(DIGESTS), Content::file(digests, 0o600))]
    }

    async fn read(machine: &Machine, folder: &Path) -> Result<Self, VolumeError> {
        let [nodes, digests] = [NODES, DIGESTS].map(|file| folder.join(file));
        let files = machine.contents::<Vec<u8>>([nodes.as_path(), digests.as_path()]).await?;
        let [node_list, digest_list] = [&nodes, &digests].map(|file| files.get(file).ok_or_else(|| machine.malformed("manifest of a version", None)));
        Ok(Self { nodes: read_nodes(machine, folder, node_list?)?, digests: read_digests(machine, digest_list?)? })
    }

    // --- [SELECTION]

    pub(crate) fn files(&self) -> impl ExactSizeIterator<Item = &OsString> { self.digests.keys() }

    pub(crate) fn shared(&self, former: &Self) -> Self {
        let is_same = |path: &OsString| self.nodes.get(path) == former.nodes.get(path) && self.digests.get(path) == former.digests.get(path);
        let digests = self.digests.iter().filter(|(path, _)| is_same(path)).map(|(path, digest)| (path.clone(), *digest)).collect::<BTreeMap<_, _>>();
        Self { nodes: self.nodes.iter().filter(|(path, _)| digests.contains_key(*path)).map(|(path, node)| (path.clone(), node.clone())).collect(), digests }
    }

    pub(crate) fn without(&self, present: &Self) -> Self {
        Self {
            nodes: self.nodes.iter().filter(|(path, _)| !present.nodes.contains_key(*path)).map(|(path, node)| (path.clone(), node.clone())).collect(),
            digests: self.digests.iter().filter(|(path, _)| !present.digests.contains_key(*path)).map(|(path, digest)| (path.clone(), *digest)).collect(),
        }
    }

    fn names(&self) -> Vec<u8> { self.nodes.keys().flat_map(|path| [b"./", path.as_bytes(), b"\0"]).collect::<Vec<_>>().concat() }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Attributes {
    pub acls: bool,
    pub xattrs: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Copied {
    pub files: u64,
    pub attributes: Attributes,
    pub remarks: String,
}

impl Attributes {
    pub const ALL: Self = Self { acls: true, xattrs: true };

    fn remarks(self, errors: &str) -> String {
        let lost = match (self.acls, self.xattrs) {
            (true, true) => return String::new(),
            (false, true) => "access control lists",
            (true, false) => "extended attributes",
            (false, false) => "access control lists and extended attributes",
        };
        format!("the filesystem takes no {lost} of these files\n{errors}").trim_end().to_owned()
    }
}

// --- [TREES]

#[derive(Debug, Clone)]
pub struct Tree {
    machine: Machine,
    path: PathBuf,
    manifest: Option<PathBuf>,
}

impl Tree {
    #[must_use]
    pub fn new(machine: Machine, path: impl Into<PathBuf>) -> Self { Self { machine, path: path.into(), manifest: None } }

    pub(crate) fn with_manifest(self, folder: PathBuf) -> Self { Self { manifest: Some(folder), ..self } }

    #[must_use]
    pub fn path(&self) -> &Path { &self.path }

    // --- [READING]

    pub(crate) async fn manifest(&self) -> Result<Manifest, VolumeError> {
        match &self.manifest {
            Some(folder) => Manifest::read(&self.machine, folder).await,
            None => {
                let nodes = self.nodes().await?;
                let files = nodes.iter().filter(|(_, node)| matches!(node, Node::File { .. })).map(|(path, _)| path);
                let digests = self.digests(files).await?;
                self.whole(Manifest { nodes, digests })
            }
        }
    }

    pub(crate) async fn received(&self, linked: &Manifest, received: &Manifest) -> Result<Manifest, VolumeError> {
        let digests = self.digests(received.files()).await?;
        self.whole(Manifest { nodes: self.nodes().await?, digests: iter::chain(linked.digests.clone(), digests).collect() })
    }

    fn whole(&self, manifest: Manifest) -> Result<Manifest, VolumeError> {
        let files = manifest.nodes.iter().filter(|(_, node)| matches!(node, Node::File { .. })).map(|(path, _)| path);
        files.eq(manifest.digests.keys()).then_some(manifest).ok_or_else(|| self.changed())
    }

    pub(crate) fn changed(&self) -> VolumeError { VolumeError::Changed { host: self.machine.host().into_owned(), path: self.path.clone() } }

    async fn nodes(&self) -> Result<BTreeMap<OsString, Node>, VolumeError> {
        const NODES: &str = r#"cd -- "$1" && exec find . -mindepth 1 -printf '%y %m %s\0%P\0%l\0'"#;
        let own = match self.machine.client() {
            None => {
                let (machine, path) = (self.machine.clone(), self.path.clone());
                spawn_blocking(move || walk(&machine, &path, Path::new(""))).await.map_err(io::Error::from).map_err(MachineError::from)?.map(Some)
            }
            Some(_) => Ok(None),
        };
        match own {
            Ok(Some(nodes)) => Ok(nodes.into_iter().collect()),
            Err(VolumeError::Machine(MachineError::Io(denied))) if denied.kind() != io::ErrorKind::PermissionDenied => Err(MachineError::Io(denied).into()),
            Err(failure @ VolumeError::SpecialFile { .. }) => Err(failure),
            Ok(None) | Err(_) => read_nodes(&self.machine, &self.path, &self.machine.exec(shell(NODES).args([&self.path])).await?),
        }
    }

    async fn digests(&self, files: impl IntoIterator<Item = &OsString>) -> Result<BTreeMap<OsString, [u8; 32]>, VolumeError> {
        const DIGESTS: &str = r#"cd -- "$1" && exec xargs -0r sha256sum --zero --"#;
        match self.machine.client() {
            None => {
                let files = files.into_iter().map(|file| (self.path.join(file), file)).collect::<BTreeMap<_, _>>();
                let digests = self.machine.contents::<[u8; 32]>(files.keys().map(PathBuf::as_path)).await?;
                Ok(digests.into_iter().filter_map(|(path, digest)| Some(((*files.get(&path)?).clone(), digest))).collect())
            }
            Some(_) => {
                let names = files.into_iter().flat_map(|file| [b"./", file.as_bytes(), b"\0"]).collect::<Vec<_>>().concat();
                let digests = self.machine.open(shell(DIGESTS).args([&self.path])).await?.success(names.as_slice()).await?;
                read_digests(&self.machine, &digests)
            }
        }
    }

    // --- [TRANSFER]

    pub(crate) async fn link(&self, shared: &Manifest, stage: &Self) -> Result<(), VolumeError> {
        const LINK: &str = r#"
            cd -- "$1" && exec xargs -0r sh -c '
                cp -al --parents --target-directory="$0" -- "$@" 2>/dev/null ||
                    exec cp -a --reflink=auto --remove-destination --parents --target-directory="$0" -- "$@"' "$2""#;
        let linking = stage.machine.open(shell(LINK).args([&self.path, &stage.path])).await?;
        Ok(linking.success(shared.names().as_slice()).await.map(drop)?)
    }

    pub(crate) async fn send(&self, contents: &Manifest, stage: &Self) -> Result<(), VolumeError> {
        const RELAY: &str = r#"
            failed=$({
                { tar --create --file=- --directory="$1" --no-xattrs --no-acls --no-recursion --null --files-from=- || printf 1 >&3; } |
                    tar --extract --file=- --directory="$2" --no-same-owner --same-permissions >&2
            } 3>&1) && test -z "$failed""#;
        const PACK: &str = r#"
            export COPYFILE_DISABLE=1
            exec tar --create --file=- --directory="$1" --no-xattrs --no-acls --no-recursion --null --files-from=-"#;
        const UNPACK: &str = r#"exec tar --extract --file=- --directory="$1" --no-same-owner --same-permissions"#;
        let names = contents.names();
        if self.is_beside(stage) {
            let relay = stage.machine.open(shell(RELAY).args([&self.path, &stage.path])).await?;
            return Ok(relay.success(names.as_slice()).await.map(drop)?);
        }
        let (archive, mut selection) = tokio::io::split(self.machine.hold(shell(PACK).args([&self.path])).await?.fail_on_exit_status());
        let selecting = async {
            selection.write_all(&names).await?;
            selection.shutdown().await
        };
        let unpacking = stage.machine.open(shell(UNPACK).args([&stage.path])).await?.success(archive);
        let (selected, unpacked) = join(selecting, unpacking).await;
        unpacked?;
        Ok(ignore_closed(selected).map_err(MachineError::from)?)
    }

    pub async fn copy(&self, target: &Path, basis: Option<Basis>, attributes: Attributes, writers: Writers<'_>, within: Duration) -> Result<Copied, VolumeError> {
        const COPY: &str = r#"
            look() {
                case $(stat -f -c %T -- "$1") in nfs*)
                    find "$1" -type f -print0 | xargs -0r -n 256 -P 8 sh -c 'for file do true <"$file" || :; done' sh;;
                esac
            }
            source=$1 target=$2 kind=$3 basis=$4 acls=$5 xattrs=$6
            shift 6
            case $kind in
                linked) set -- "--link-dest=$basis";;
                copied)
                    if test -z "$(ls -A -- "$target")" && clones "$target"; then
                        cp -a --no-preserve=links --reflink=always -T -- "$basis" "$target" || exit
                    else
                        look "$basis"
                        set -- "--copy-dest=$basis"
                    fi;;
            esac
            look "$source"
            errors=$(mktemp) && trap 'rm -f -- "$errors"' EXIT || exit
            transfer() {
                rsync --archive --hard-links --sparse --numeric-ids --modify-window=-1 --delete --stats --no-human-readable \
                    ${acls:+"$acls"} ${xattrs:+"$xattrs" '--filter=-x security.selinux'} "$@" -- "$source/" "$target/" 2>>"$errors"
            }
            printed=$(transfer "$@")
            status=$? asked=$acls$xattrs
            test "$status" -ne 23 || {
                ! grep -qF 'set_acl:' "$errors" || acls=
                ! grep -qF 'xattr(' "$errors" || xattrs=
                test "$acls$xattrs" = "$asked" || { printed=$(transfer "$@"); status=$?; }
            }
            cat -- "$errors" >&2
            case $status in 0|24) ;; *) exit "$status";; esac
            files=$(printf '%s\n' "$printed" | sed -n 's/^Number of files:.*reg: \([0-9]*\).*/\1/p')
            sync --file-system -- "$target" && printf '%s %s %s %s' "$acls" "$xattrs" "$status" "${files:-0}""#;
        self.machine.ensure_program("rsync", "rsync", within).await?;
        writers.flush().await?;
        let (kind, basis) = match basis {
            None => ("", PathBuf::new()),
            Some(Basis::Linked(basis)) => ("linked", basis),
            Some(Basis::Copied(basis)) => ("copied", basis),
        };
        let Attributes { acls, xattrs } = attributes;
        let [acls, xattrs] = [(acls, "--acls"), (xattrs, "--xattrs")].map(|(is_kept, option)| OsStr::new(if is_kept { option } else { "" }));
        let command = shell(&[CLONES, COPY].join("\n")).args([self.path.as_os_str(), target.as_os_str(), OsStr::new(kind), basis.as_os_str(), acls, xattrs]);
        let output = self.machine.run(&command).await?;
        let errors = String::from_utf8_lossy(output.stderr.trim_ascii_end()).into_owned();
        let reply = String::from_utf8_lossy_owned(self.machine.require_success(output, || line(&command))?);
        let read = || {
            let [acls, xattrs, status, files] = reply.split(' ').collect_array()?;
            Some((status, files.parse::<u64>().ok()?, Attributes { acls: !acls.is_empty(), xattrs: !xattrs.is_empty() }))
        };
        let (status, files, attributes) = read().ok_or_else(|| self.machine.malformed("report of a copy", None))?;
        match (status, writers) {
            ("24", Writers::Stopped(_)) => Err(self.changed()),
            _ => Ok(Copied { files, attributes, remarks: attributes.remarks(&errors) }),
        }
    }

    fn is_beside(&self, other: &Self) -> bool {
        match (self.machine.client(), other.machine.client()) {
            (None, None) => true,
            (Some(client), Some(other)) => client.host_key() == other.host_key(),
            (None, Some(_)) | (Some(_), None) => false,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn clones(machine: &Machine, folder: &Path) -> Result<bool, VolumeError> {
    const PROBE: &str = r#"clones "$1"; case $? in 0) printf cloned;; 1) ;; *) exit 1;; esac"#;
    Ok(!machine.exec(shell(&[CLONES, PROBE].join("\n")).args([folder])).await?.is_empty())
}

fn special(machine: &Machine, path: PathBuf) -> VolumeError { VolumeError::SpecialFile { host: machine.host().into_owned(), path } }

fn walk(machine: &Machine, root: &Path, folder: &Path) -> Result<Vec<(OsString, Node)>, VolumeError> {
    let entries = fs_err::read_dir(root.join(folder)).map_err(MachineError::from)?.map(|entry| {
        let entry = entry.map_err(MachineError::from)?;
        let (path, metadata) = (folder.join(entry.file_name()), entry.metadata().map_err(MachineError::from)?);
        let mode = metadata.mode() & PERMISSIONS;
        let (node, inner) = match metadata.file_type() {
            kind if kind.is_dir() => (Node::Folder { mode }, walk(machine, root, &path)?),
            kind if kind.is_file() => (Node::File { mode, bytes: metadata.len() }, Vec::new()),
            kind if kind.is_symlink() => (Node::Link { target: fs_err::read_link(entry.path()).map_err(MachineError::from)?.into_os_string() }, Vec::new()),
            _ => return Err(special(machine, entry.path())),
        };
        Ok(iter::once((path.into_os_string(), node)).chain(inner))
    });
    entries.flatten_ok().collect()
}

fn read_nodes(machine: &Machine, root: &Path, listing: &[u8]) -> Result<BTreeMap<OsString, Node>, VolumeError> {
    let nodes = machine.records::<3>("files of a volume", listing)?.into_iter().map(|[kind, path, target]| {
        let path = OsStr::from_bytes(path);
        Node::read(kind, target).map(|node| (path.to_owned(), node)).ok_or_else(|| special(machine, root.join(path)))
    });
    nodes.collect()
}

fn read_digests(machine: &Machine, listing: &[u8]) -> Result<BTreeMap<OsString, [u8; 32]>, VolumeError> {
    let digests = machine.records::<1>("digests of a volume", listing)?.into_iter().map(|[line]| {
        let (digest, path) = line.split_at_checked(2 * size_of::<[u8; 32]>()).ok_or_else(|| machine.malformed("digest of a file", None))?;
        let digest =
            <[u8; 32]>::try_from(hex::decode(digest).map_err(|source| machine.malformed("digest of a file", Some(source.into())))?).map_err(|_| machine.malformed("digest of a file", None))?;
        let path = path.get(2..).map(|path| path.strip_prefix(b"./").unwrap_or(path)).ok_or_else(|| machine.malformed("digest of a file", None))?;
        Ok((OsStr::from_bytes(path).to_owned(), digest))
    });
    digests.collect()
}
