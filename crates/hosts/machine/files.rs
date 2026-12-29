use core::{error::Error, hash::BuildHasher, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::hash::RandomState;
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use futures::future::join_all;
use itertools::Itertools;
use secrecy::ExposeSecret;
use sha2::{Digest, Sha256};
use shlex::bytes::try_join;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, copy, duplex};
use tokio::task::spawn_blocking;
use zirbana_filesystem::replacement::{self, Batch, Step};
use zirbana_filesystem::{Artifact, Download, DownloadError};
use zirbana_terminal::process::{ExitStatus, is_closed};

use crate::commands::{Privilege, decode_base64, shell};
use crate::{errors::MachineError, machine::Machine};

// --- [TYPES] ---------------------------------------------------------------------------

pub trait FileContent: Sized {
    const READER: &'static str;

    fn decode(printed: &[u8]) -> Result<Self, Box<dyn Error + Send + Sync>>;
}

impl FileContent for () {
    const READER: &'static str = ":";

    fn decode(_: &[u8]) -> Result<Self, Box<dyn Error + Send + Sync>> { Ok(()) }
}

impl FileContent for Vec<u8> {
    const READER: &'static str = "base64";

    fn decode(printed: &[u8]) -> Result<Self, Box<dyn Error + Send + Sync>> { Ok(decode_base64(printed)?) }
}

impl FileContent for [u8; 32] {
    const READER: &'static str = "sha256sum";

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

impl<T: FileContent> File<T> {
    fn decode(status: &[u8], content: &[u8]) -> Result<Self, Box<dyn Error + Send + Sync>> {
        let [mode, user, user_name, group, group_name, login_group, own] = str::from_utf8(status)?.split(':').collect_array().ok_or("expected mode, user and group")?;
        let groups = iter::chain([format!(":{group}"), format!(":{group_name}")], (group == login_group).then(String::new));
        let stated = [user, user_name].into_iter().cartesian_product(groups).filter_map(|(user, group)| format!("{user}{group}").parse().ok());
        let owners = iter::chain((user == own).then_some(None), stated.map(Some)).collect();
        Ok(Self { owners, mode: u32::from_str_radix(mode, 8)? & 0o7777, content: T::decode(content)? })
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
    fn decode(kind: &[u8], status: &[u8], content: &[u8]) -> Result<Option<Self>, Box<dyn Error + Send + Sync>> {
        match kind {
            b"file" => File::decode(status, content).map(|file| Some(Self::File(file))),
            b"folder" => Ok(Some(Self::Folder)),
            b"other" => Ok(Some(Self::Other)),
            b"missing" => Ok(None),
            _ => Err("expected a file, folder or other kind of node".into()),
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
    pub async fn read(&self, path: &Path, privilege: Privilege) -> Result<Option<Vec<u8>>, MachineError> { Ok(self.read_all([path], privilege).await?.remove(path)) }

    pub async fn read_all(&self, paths: impl IntoIterator<Item = &Path>, privilege: Privilege) -> Result<BTreeMap<PathBuf, Vec<u8>>, MachineError> { self.contents(paths, privilege).await }

    pub async fn digests(&self, paths: impl IntoIterator<Item = &Path>, privilege: Privilege) -> Result<BTreeMap<PathBuf, [u8; 32]>, MachineError> { self.contents(paths, privilege).await }

    async fn contents<T: FileContent>(&self, paths: impl IntoIterator<Item = &Path>, privilege: Privilege) -> Result<BTreeMap<PathBuf, T>, MachineError> {
        let files = self.observe(paths, privilege).await?.into_iter().map(|(path, node)| match node.into_file() {
            Ok(file) => Ok(file.map(|file| (path, file.content))),
            Err(source) => Err(self.failed(format!("read `{}`", path.display()), Some(source.into()))),
        });
        files.filter_map(Result::transpose).collect()
    }

    pub async fn read_folders<'path>(&self, folders: impl IntoIterator<Item = &'path Path>, prefix: &'path str, privilege: Privilege) -> Result<BTreeMap<PathBuf, Entry>, MachineError> {
        let nodes = self.nodes("folders", iter::chain([Path::new(prefix)], folders), privilege).await?;
        let entries = nodes.into_iter().filter_map(|(path, node)| match node {
            Node::File(file) => Some((path, Entry::File(file.content))),
            Node::Link { target, .. } => Some((path, Entry::Link(target))),
            Node::Folder | Node::Other => None,
        });
        Ok(entries.collect())
    }

    pub async fn observe<T: FileContent>(&self, paths: impl IntoIterator<Item = &Path>, privilege: Privilege) -> Result<BTreeMap<PathBuf, Node<T>>, MachineError> {
        self.nodes("paths", paths, privilege).await
    }

    async fn nodes<'words, T: FileContent>(&self, selection: &'words str, words: impl IntoIterator<Item = &'words Path>, privilege: Privilege) -> Result<BTreeMap<PathBuf, Node<T>>, MachineError> {
        const DENIED: ExitStatus = ExitStatus::Exited(77);
        let mut words = words.into_iter().map(Path::as_os_str).peekable();
        if words.peek().is_none() {
            return Ok(BTreeMap::new());
        }
        let own = match privilege {
            Privilege::User => "",
            Privilege::Root => "0",
        };
        let input = arguments(iter::chain([T::READER, own, selection].map(OsStr::new), words))?;
        let command = shell(concat!(include_str!("files/access.sh"), include_str!("files/observe.sh")), [""; 0]);
        let output = self.run(&command, &input, Privilege::User).await?;
        let output = match (output.status, privilege) {
            (DENIED, Privilege::Root) => self.run(&command, &input, privilege).await?,
            _ => output,
        };
        if output.status == DENIED {
            let refused = format!("`{}` refused {}", self.host(), String::from_utf8_lossy(output.stderr.trim_ascii()));
            return Err(io::Error::new(ErrorKind::PermissionDenied, refused).into());
        }
        let reply = self.require_success(output, || "read files".to_owned())?;
        let nodes = self.nul_records("file listing", &reply)?.into_iter().map(|[path, target, kind, status, content]| {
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

// --- [WRITING]

impl Machine {
    pub async fn place(&self, placements: impl IntoIterator<Item: Into<Placement>>, privilege: Privilege) -> Result<BTreeSet<PathBuf>, MachineError> {
        if self.has_local_privilege(privilege) {
            let placements = placements.into_iter().map(Into::into).collect::<Vec<Placement>>();
            return Ok(spawn_blocking(|| replacement::place(placements)).await.map_err(io::Error::from)??);
        }
        let batch = Batch::new(placements, |relative| Ok(Path::new(".").join(relative)))?;
        let orders = join_all(batch.steps.iter().map(Order::new)).await.into_iter().collect::<io::Result<Vec<_>>>()?;
        let changed = self.place_via_shell(orders, privilege).await?;
        Ok(batch.placements(&changed))
    }

    pub async fn install(&self, download: &Download<'_>, path: &Path, privilege: Privilege) -> Result<(), MachineError> {
        if self.has_local_privilege(privilege) {
            return download.install(Artifact::Executable(path.into())).await.map_err(|failure| match failure {
                DownloadError::Io(source) => source.into(),
                failure => self.failed(format!("install `{}`", path.display()), Some(failure.into())),
            });
        }
        let path = Path::new(".").join(path).components().collect::<PathBuf>();
        let source = format!("{} {}", hex::encode(download.sha256), download.url).into();
        self.place_via_shell(vec![Order { kind: "fetch", path: &path, mode: 0o755, detail: source, .. }], privilege).await.map(drop)
    }

    pub async fn remove_empty(&self, folders: impl IntoIterator<Item = &Path>, privilege: Privilege) -> Result<(), MachineError> {
        const REMOVE: &str = r#"for folder do rmdir -- "$folder" 2>/dev/null || :; done"#;
        self.exec(shell(REMOVE, folders), &[], privilege).await.map(drop)
    }

    async fn place_via_shell(&self, orders: Vec<Order<'_>>, privilege: Privilege) -> Result<BTreeSet<PathBuf>, MachineError> {
        if orders.is_empty() {
            return Ok(BTreeSet::new());
        }
        let batch = format!(".{:016x}", RandomState::new().hash_one(()));
        let steps = orders.iter().map(Order::words).collect::<io::Result<Vec<_>>>()?;
        let words = arguments(iter::chain([OsStr::new(&batch)], steps.iter().map(|words| OsStr::from_bytes(words))))?;
        let process = self.open(shell(concat!(include_str!("files/access.sh"), include_str!("files/place.sh")), [words.len().to_string()]), privilege).await?;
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
        sent.or_else(|source| is_closed(&source).ok_or(source))?;
        let reply = self.require_success(output?, || "place files".to_owned())?;
        Ok(self.nul_records("placed files", &reply)?.into_iter().map(|[path]| PathBuf::from(OsStr::from_bytes(path))).collect())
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
