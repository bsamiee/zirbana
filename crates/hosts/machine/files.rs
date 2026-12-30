use core::{error::Error, hash::BuildHasher, iter, num::ParseIntError};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs::Metadata;
use std::hash::RandomState;
use std::io::{self, ErrorKind};
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use std::path::{Path, PathBuf};

use futures::future::join_all;
use itertools::Itertools;
use nix::errno::Errno;
use nix::unistd::{Gid, Group, Uid, User};
use secrecy::ExposeSecret;
use sha2::{Digest, Sha256};
use shlex::bytes::try_join;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, copy, duplex};
use tokio::task::spawn_blocking;
use zirbana_filesystem::replacement::{self, Batch, Step};
use zirbana_filesystem::{Artifact, Download, DownloadError, digest, existing};
use zirbana_terminal::process::{CommandOutput, ignore_closed};

use crate::commands::{decode_base64, detached, shell};
use crate::errors::MachineError;
use crate::machine::{Machine, Privilege, Transport};

// --- [TYPES] ---------------------------------------------------------------------------

pub impl(crate) trait FileContent: Send + Sized + 'static {
    const READER: &'static str;

    fn read(path: &Path) -> io::Result<Self>;

    fn decode(printed: &[u8]) -> Result<Self, Box<dyn Error + Send + Sync>>;
}

impl FileContent for () {
    const READER: &'static str = ":";

    fn read(_: &Path) -> io::Result<Self> { Ok(()) }

    fn decode(_: &[u8]) -> Result<Self, Box<dyn Error + Send + Sync>> { Ok(()) }
}

impl FileContent for Vec<u8> {
    const READER: &'static str = "base64";

    fn read(path: &Path) -> io::Result<Self> { fs_err::read(path) }

    fn decode(printed: &[u8]) -> Result<Self, Box<dyn Error + Send + Sync>> { Ok(decode_base64(printed)?) }
}

impl FileContent for [u8; 32] {
    const READER: &'static str = "sha256sum";

    fn read(path: &Path) -> io::Result<Self> { digest(fs_err::File::open(path)?) }

    fn decode(printed: &[u8]) -> Result<Self, Box<dyn Error + Send + Sync>> {
        let mut digest = [0; 32];
        hex::decode_to_slice(printed.get(..2 * digest.len()).unwrap_or(printed), &mut digest)?;
        Ok(digest)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File<T> {
    pub owners: BTreeSet<Option<Owner>>,
    pub mode: u32,
    pub content: T,
}

impl<T> File<T> {
    fn new([mode, user, user_name, group, group_name, login_group, own]: [&str; 7], content: T) -> Result<Self, ParseIntError> {
        let groups = iter::chain([format!(":{group}"), format!(":{group_name}")], (group == login_group).then(String::new));
        let spellings = [user, user_name].into_iter().cartesian_product(groups).filter_map(|(user, group)| format!("{user}{group}").parse().ok());
        let owners = iter::chain((user == own).then_some(None), spellings.map(Some)).collect();
        Ok(Self { owners, mode: u32::from_str_radix(mode, 8)? & 0o7777, content })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node<T> {
    File(File<T>),
    Folder,
    Link { target: PathBuf, node: Option<Box<Self>> },
    Other,
}

impl<T> Node<T> {
    pub fn into_file(self) -> io::Result<Option<File<T>>> {
        match self {
            Self::File(file) => Ok(Some(file)),
            Self::Folder => Err(ErrorKind::IsADirectory.into()),
            Self::Link { node, .. } => node.map_or(Ok(None), |node| node.into_file()),
            Self::Other => Err(io::Error::new(ErrorKind::InvalidInput, "expected a regular file")),
        }
    }
}

impl<T: FileContent> Node<T> {
    fn read(path: &Path, own: Uid) -> io::Result<Option<Self>> {
        let Some(entry) = existing(fs_err::symlink_metadata(path))? else { return Ok(None) };
        let link = entry.is_symlink().then(|| fs_err::read_link(path)).transpose()?;
        let target = existing(fs_err::metadata(path)).or_else(|failure| (failure.kind() == ErrorKind::FilesystemLoop).then_some(None).ok_or(failure))?;
        let node = match target {
            None => None,
            Some(metadata) if metadata.is_file() || is_null_device(&metadata)? => {
                let (user, group) = (User::from_uid(Uid::from_raw(metadata.uid()))?, Group::from_gid(Gid::from_raw(metadata.gid()))?);
                let login_group = user.as_ref().map_or(0, |user| user.gid.as_raw());
                let [user, group] = [user.map(|user| user.name), group.map(|group| group.name)].map(Option::unwrap_or_default);
                let status = [format!("{:o}", metadata.mode()), metadata.uid().to_string(), user, metadata.gid().to_string(), group, login_group.to_string(), own.to_string()];
                Some(Self::File(File::new(status.each_ref().map(String::as_str), T::read(path)?).map_err(io::Error::other)?))
            }
            Some(metadata) if metadata.is_dir() => Some(Self::Folder),
            Some(_) => Some(Self::Other),
        };
        Ok(match link {
            Some(target) => Some(Self::Link { target, node: node.map(Box::new) }),
            None => node,
        })
    }

    fn decode(kind: &[u8], status: &[u8], content: &[u8]) -> Result<Option<Self>, Box<dyn Error + Send + Sync>> {
        match kind {
            b"file" => {
                let status = str::from_utf8(status)?.split(':').collect_array().ok_or("expected mode, user and group")?;
                Ok(Some(Self::File(File::new(status, T::decode(content)?)?)))
            }
            b"folder" => Ok(Some(Self::Folder)),
            b"other" => Ok(Some(Self::Other)),
            b"missing" => Ok(None),
            _ => Err("expected a file, folder or other kind of node".into()),
        }
    }
}

impl Node<Vec<u8>> {
    fn into_content(self) -> io::Result<Content> {
        match self {
            Self::Link { target, .. } => Ok(Content::Link(target)),
            node => {
                let content = |File { owners, mode, content }: File<Vec<u8>>| Content::File { source: Source::Bytes(content.into()), mode, owner: owners.into_iter().flatten().next() };
                Ok(node.into_file()?.map_or(Content::Absent, content))
            }
        }
    }
}

impl Node<[u8; 32]> {
    #[must_use]
    pub fn matches(&self, content: &Content) -> bool {
        match (self, content) {
            (Self::File(file), Content::File { source: Source::Bytes(bytes), mode, owner }) =>
                file.mode == *mode && file.owners.contains(owner) && file.content == Sha256::digest(bytes.expose_secret()).0,
            (Self::Link { target, .. }, Content::Link(desired)) => target == desired,
            (Self::File(_) | Self::Folder | Self::Link { .. } | Self::Other, Content::Absent | Content::File { .. } | Content::Link(_) | Content::Copy(_)) => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    File(Vec<u8>),
    Link(PathBuf),
}

#[derive(Debug, Clone)]
enum Selection {
    Paths(Vec<PathBuf>),
    Folders { prefix: String, folders: Vec<PathBuf> },
}

impl Selection {
    fn words(&self) -> Vec<&OsStr> {
        match self {
            Self::Paths(paths) => iter::chain([OsStr::new("paths")], paths.iter().map(|path| path.as_os_str())).collect(),
            Self::Folders { prefix, folders } => iter::chain([OsStr::new("folders"), OsStr::new(prefix)], folders.iter().map(|path| path.as_os_str())).collect(),
        }
    }

    fn read<T: FileContent>(&self, own: Uid) -> io::Result<BTreeMap<PathBuf, Node<T>>> {
        let paths = match self {
            Self::Paths(paths) => paths.clone(),
            Self::Folders { prefix, folders } => {
                let entries = folders.iter().map(|folder| existing(fs_err::read_dir(folder))).flatten_ok().flatten_ok().map(Result::flatten);
                let is_selected = |entry: &fs_err::DirEntry| entry.file_name().as_encoded_bytes().starts_with(prefix.as_bytes());
                entries.filter_ok(is_selected).map_ok(|entry| entry.path()).collect::<io::Result<Vec<_>>>()?
            }
        };
        paths.into_iter().map(|path| existing(Node::read(&path, own)).map(|node| node.flatten().map(|node| (path, node)))).filter_map(Result::transpose).collect()
    }
}

struct Order<'batch> {
    kind: &'static str,
    path: &'batch Path,
    outer: Option<&'batch Path> = None,
    mode: u32 = 0,
    owner: Option<&'batch Owner> = None,
    detail: OsString = OsString::new(),
    content: Option<(Box<dyn AsyncRead + Send + Unpin + 'batch>, u64)> = None,
}

impl<'batch> Order<'batch> {
    async fn new(Step { path, outer, content, .. }: &'batch Step) -> io::Result<Self> {
        let outer = outer.as_deref();
        Ok(match content {
            Content::Absent => Self { kind: "absent", path, outer, .. },
            Content::File { source, mode, owner } => {
                let length = source.length()?;
                let reader: Box<dyn AsyncRead + Send + Unpin + 'batch> = match source {
                    Source::Bytes(bytes) => Box::new(bytes.expose_secret()),
                    Source::File(file) => Box::new(fs_err::tokio::File::open(file).await?),
                };
                Self { kind: "file", path, outer, mode: *mode, owner: owner.as_ref(), detail: length.to_string().into(), content: Some((reader, length)) }
            }
            Content::Link(target) => Self { kind: "link", path, outer, detail: target.into(), .. },
            Content::Copy(source) => Self { kind: "copy", path, outer, detail: source.into(), .. },
        })
    }

    fn words(&self) -> io::Result<Vec<u8>> {
        let outer = self.outer.map_or(OsStr::new(""), Path::as_os_str);
        let mode = format!("{:o}", self.mode & 0o7777);
        let owner = self.owner.map_or_default(Owner::to_string);
        quoted([OsStr::new(self.kind), self.path.as_os_str(), outer, OsStr::new(&mode), OsStr::new(&owner), self.detail.as_os_str()])
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [READING]

pub fn assignments(bytes: &[u8]) -> io::Result<BTreeMap<String, String>> {
    let text = str::from_utf8(bytes).map_err(|error| io::Error::new(ErrorKind::InvalidData, error))?;
    let words = shlex::split(text).ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "unclosed quote or escape in assignments"))?;
    words
        .into_iter()
        .map(|word| {
            let (name, value) = word.split_once('=').ok_or_else(|| io::Error::new(ErrorKind::InvalidData, "expected a variable assignment"))?;
            Ok((name.to_owned(), value.to_owned()))
        })
        .collect()
}

impl Machine {
    pub async fn read(&self, path: &Path) -> Result<Option<Vec<u8>>, MachineError> { Ok(self.contents([path]).await?.remove(path)) }

    pub async fn contents<T: FileContent>(&self, paths: impl IntoIterator<Item = &Path>) -> Result<BTreeMap<PathBuf, T>, MachineError> {
        let files = self.observe(paths).await?.into_iter().map(|(path, node)| match node.into_file() {
            Ok(file) => Ok(file.map(|file| (path, file.content))),
            Err(source) => Err(self.failed(format!("read `{}`", path.display()), Some(source.into()))),
        });
        files.filter_map(Result::transpose).collect()
    }

    pub async fn read_folders(&self, folders: impl IntoIterator<Item = &Path>, prefix: &str) -> Result<BTreeMap<PathBuf, Entry>, MachineError> {
        let nodes = self.nodes(Selection::Folders { prefix: prefix.to_owned(), folders: folders.into_iter().map(Path::to_owned).collect() }).await?;
        let entries = nodes.into_iter().filter_map(|(path, node)| match node {
            Node::File(file) => Some((path, Entry::File(file.content))),
            Node::Link { target, .. } => Some((path, Entry::Link(target))),
            Node::Folder | Node::Other => None,
        });
        Ok(entries.collect())
    }

    pub async fn observe<T: FileContent>(&self, paths: impl IntoIterator<Item = &Path>) -> Result<BTreeMap<PathBuf, Node<T>>, MachineError> {
        match paths.into_iter().map(Path::to_owned).collect::<Vec<_>>() {
            paths if paths.is_empty() => Ok(BTreeMap::new()),
            paths => self.nodes(Selection::Paths(paths)).await,
        }
    }

    async fn nodes<T: FileContent>(&self, selection: Selection) -> Result<BTreeMap<PathBuf, Node<T>>, MachineError> {
        let own = (self.privilege == Privilege::Root).then(|| Uid::from_raw(0));
        let observed = match &self.transport {
            Transport::Local => {
                let selection = selection.clone();
                spawn_blocking(move || selection.read(own.unwrap_or_else(Uid::effective))).await.map_err(io::Error::from)?.map_err(MachineError::from)
            }
            #[cfg(feature = "ssh")]
            Transport::Ssh(_) => self.with_privilege(Privilege::User).nodes_via_shell(&selection, own).await,
        };
        match observed {
            Err(denied) if self.privilege == Privilege::Root && denied.kind() == ErrorKind::PermissionDenied => self.nodes_via_shell(&selection, own).await,
            observed => observed,
        }
    }

    async fn nodes_via_shell<T: FileContent>(&self, selection: &Selection, own: Option<Uid>) -> Result<BTreeMap<PathBuf, Node<T>>, MachineError> {
        let own = own.map_or_default(|own| own.to_string());
        let input = arguments(iter::chain([OsStr::new(T::READER), OsStr::new(&own)], selection.words()))?;
        let output = self.open(shell(concat!(include_str!("files/access.sh"), include_str!("files/observe.sh")))).await?.output(input.as_slice()).await?;
        let reply = self.answered("read files", output)?;
        let nodes = self.records("file listing", &reply)?.into_iter().map(|[path, target, kind, status, content]| {
            let path = Path::new(OsStr::from_bytes(path));
            let node = Node::decode(kind, status, content).map_err(|source| self.malformed(format!("contents of `{}`", path.display()), Some(source)))?;
            let node = match target.strip_suffix(b"\n") {
                Some(target) => Some(Node::Link { target: OsStr::from_bytes(target).into(), node: node.map(Box::new) }),
                None => node,
            };
            Ok(node.map(|node| (path.to_owned(), node)))
        });
        nodes.filter_map(Result::transpose).collect()
    }
}

fn is_null_device(metadata: &Metadata) -> io::Result<bool> {
    let null = fs_err::metadata("/dev/null")?;
    Ok((metadata.dev(), metadata.ino()) == (null.dev(), null.ino()))
}

// --- [WRITING]

impl Machine {
    pub async fn place(&self, placements: impl IntoIterator<Item: Into<Placement>>) -> Result<BTreeSet<PathBuf>, MachineError> {
        if self.is_this_process() {
            let placements = placements.into_iter().map(Into::into).collect::<Vec<Placement>>();
            return Ok(spawn_blocking(|| replacement::place(placements)).await.map_err(io::Error::from)??);
        }
        let batch = Batch::new(placements, |relative| Ok(Path::new(".").join(relative)))?;
        let orders = join_all(batch.steps.iter().map(Order::new)).await.into_iter().collect::<io::Result<Vec<_>>>()?;
        let changed = self.place_via_shell(orders).await?;
        Ok(batch.placements(&changed))
    }

    pub async fn configure<T>(&self, placements: impl IntoIterator<Item: Into<Placement>>, adoption: impl Future<Output = Result<T, MachineError>>) -> Result<(BTreeSet<PathBuf>, T), MachineError> {
        let placements = placements.into_iter().map(Into::into).collect::<Vec<Placement>>();
        let paths = placements.iter().map(|placement| placement.path.clone()).collect::<BTreeSet<_>>();
        let mut nodes = self.observe::<Vec<u8>>(paths.iter().map(PathBuf::as_path)).await?;
        let former = paths.into_iter().map(|path| match nodes.remove(&path).map_or(Ok(Content::Absent), Node::into_content) {
            Ok(content) => Ok((path, content)),
            Err(source) => Err(self.failed(format!("replace `{}`", path.display()), Some(source.into()))),
        });
        let former = former.collect::<Result<Vec<_>, _>>()?;
        let changed = self.place(placements).await?;
        match adoption.await {
            Ok(adopted) => Ok((changed, adopted)),
            Err(lost) if lost.is_connection_lost() => Err(lost),
            Err(refused) => Err(match self.place(former.into_iter().filter(|(path, _)| changed.contains(path))).await {
                Ok(_) => refused,
                Err(failure) => self.failed(format!("put back its former files, as {failure}"), Some(refused.into())),
            }),
        }
    }

    pub async fn install(&self, download: &Download<'_>, path: &Path) -> Result<(), MachineError> {
        if self.is_this_process() {
            return download.install(Artifact::Executable(path.into())).await.map_err(|failure| match failure {
                DownloadError::Io(source) => source.into(),
                failure => self.failed(format!("install `{}`", path.display()), Some(failure.into())),
            });
        }
        let path = Path::new(".").join(path).components().collect::<PathBuf>();
        let source = format!("{} {}", hex::encode(download.sha256), download.url).into();
        self.place_via_shell(vec![Order { kind: "fetch", path: &path, mode: 0o755, detail: source, .. }]).await.map(drop)
    }

    pub async fn remove_empty(&self, folders: impl IntoIterator<Item = &Path>) -> Result<(), MachineError> {
        const REMOVE: &str = r#"
            for folder do
                reason=$(rmdir -- "$folder" 2>&1) && continue
                case $reason in *': Directory not empty'|*': No such file or directory'|*': Not a directory') continue;; esac
                printf '%s\n' "$reason" >&2
                exit 1
            done"#;
        let output = self.run(shell(REMOVE).args(folders)).await?;
        self.answered("remove empty folders", output).map(drop)
    }

    async fn place_via_shell(&self, orders: Vec<Order<'_>>) -> Result<BTreeSet<PathBuf>, MachineError> {
        const PLACE: &str = concat!(include_str!("files/access.sh"), include_str!("files/place.sh"));
        if orders.is_empty() {
            return Ok(BTreeSet::new());
        }
        let script = match &self.transport {
            Transport::Local => detached(PLACE),
            #[cfg(feature = "ssh")]
            Transport::Ssh(_) => shell(PLACE),
        };
        let batch = format!(".{:016x}", RandomState::new().hash_one(()));
        let steps = orders.iter().map(Order::words).collect::<io::Result<Vec<_>>>()?;
        let words = arguments(iter::chain([OsStr::new(&batch)], steps.iter().map(|words| OsStr::from_bytes(words))))?;
        let process = self.open(script.args([words.len().to_string()])).await?;
        let (mut input, received) = duplex(1 << 16);
        let sending = async move {
            input.write_all(&words).await?;
            for (path, (mut content, length)) in orders.into_iter().filter_map(|order| Some((order.path, order.content?))) {
                let sent = copy(&mut (&mut content).take(length), &mut input).await?;
                let is_whole = sent == length && content.read(&mut [0]).await? == 0;
                is_whole.ok_or_else(|| io::Error::new(ErrorKind::InvalidData, format!("the source of `{}` changed while it was sent", path.display())))?;
                input.write_all(b"\n").await?;
            }
            Ok::<_, io::Error>(())
        };
        let (output, sent) = tokio::join!(process.output(received), sending);
        ignore_closed(sent)?;
        let reply = self.answered("place files", output?)?;
        Ok(self.records("placed files", &reply)?.into_iter().map(|[path]| PathBuf::from(OsStr::from_bytes(path))).collect())
    }
}

// --- [ANSWERS]

impl Machine {
    fn answered(&self, operation: &str, output: CommandOutput) -> Result<Vec<u8>, MachineError> {
        const FILE_ERRORS: [Errno; 8] = [Errno::EACCES, Errno::EBUSY, Errno::EISDIR, Errno::ENOENT, Errno::ENOSPC, Errno::ENOTDIR, Errno::EPERM, Errno::EROFS];
        output.success(|| operation.to_owned()).map_err(|source| {
            let host = self.host().into_owned();
            match source.diagnostic.lines().find_map(|line| FILE_ERRORS.into_iter().find(|errno| line.ends_with(errno.desc()))) {
                Some(errno) => io::Error::new(io::Error::from(errno).kind(), format!("`{host}` could not {operation}: {}", source.diagnostic)).into(),
                None => MachineError::Command { host, source },
            }
        })
    }
}

// --- [SHELL_ARGUMENTS]

fn quoted<'word>(words: impl IntoIterator<Item = &'word OsStr>) -> io::Result<Vec<u8>> {
    try_join(words.into_iter().map(OsStr::as_bytes)).map_err(|refused| io::Error::new(ErrorKind::InvalidInput, refused))
}

fn arguments<'word>(words: impl IntoIterator<Item = &'word OsStr>) -> io::Result<Vec<u8>> { Ok([b"{ set -- ".as_slice(), &quoted(words)?, b"\n}"].concat()) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_filesystem::Owner;
pub use zirbana_filesystem::replacement::{Content, Placement, Source};
