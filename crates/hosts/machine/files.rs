use core::{error::Error, hash::BuildHasher, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs::Metadata;
use std::hash::RandomState;
use std::io::{self, ErrorKind};
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use std::path::{Path, PathBuf};

use itertools::Itertools;
use nix::errno::Errno;
use rustix::process::geteuid;
use secrecy::ExposeSecret;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, copy, duplex};
use tokio::task::spawn_blocking;
use zirbana_filesystem::replacement::{self, Batch, Step};
use zirbana_filesystem::{Artifact, Download, DownloadError, digest, existing};
use zirbana_terminal::process::{CommandOutput, ignore_closed};

use crate::commands::{decode_base64, detached, quoted, shell};
use crate::errors::MachineError;
use crate::machine::{Machine, Privilege};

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
    pub owner: Ownership,
    pub mode: u32,
    pub content: T,
}

impl File<[u8; 32]> {
    pub fn is(&self, content: [u8; 32], mode: u32, owner: Option<&Owner>) -> bool { self.content == content && self.mode == mode && self.owner.is(owner) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node<T> {
    File(File<T>),
    Folder,
    Link { target: PathBuf, node: Option<Box<Self>> },
    Other,
}

impl<T> Node<T> {
    pub(crate) fn into_file(self) -> io::Result<Option<File<T>>> {
        match self {
            Self::File(file) => Ok(Some(file)),
            Self::Folder => Err(ErrorKind::IsADirectory.into()),
            Self::Link { node, .. } => node.map_or(Ok(None), |node| node.into_file()),
            Self::Other => Err(io::Error::new(ErrorKind::InvalidInput, "expected a regular file")),
        }
    }
}

impl<T: FileContent> Node<T> {
    fn read(path: &Path, own: u32) -> io::Result<Option<Self>> {
        let Some(entry) = existing(fs_err::symlink_metadata(path))? else { return Ok(None) };
        let link = entry.is_symlink().then(|| fs_err::read_link(path)).transpose()?;
        let target = existing(fs_err::metadata(path)).or_else(|failure| (failure.kind() == ErrorKind::FilesystemLoop).then_some(None).ok_or(failure))?;
        let node = match target {
            None => None,
            Some(metadata) if metadata.is_file() || is_null_device(&metadata)? =>
                Some(Self::File(File { owner: Ownership::read(&metadata, own)?, mode: metadata.mode() & 0o7777, content: T::read(path)? })),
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
                let [mode, user, user_name, group, group_name, login_group, own] = str::from_utf8(status)?.split(':').collect_array().ok_or("expected mode, user and group")?;
                let (user_name, group_name) = (user_name.to_owned(), group_name.to_owned());
                let owner = Ownership { user: user.parse()?, user_name, group: group.parse()?, group_name, login_group: login_group.parse()?, is_own: user == own };
                Ok(Some(Self::File(File { owner, mode: u32::from_str_radix(mode, 8)? & 0o7777, content: T::decode(content)? })))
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
            Self::File(File { owner, mode, content }) => Ok(Content::File { source: Source::Bytes(content.into()), mode, owner: Some(owner.into()) }),
            Self::Link { target, .. } => Ok(Content::Link(target)),
            unplaceable @ (Self::Folder | Self::Other) => unplaceable.into_file().map(|_| Content::Absent),
        }
    }
}

impl Node<[u8; 32]> {
    pub fn matches(&self, content: &Content) -> bool {
        match (self, content) {
            (Self::File(file), Content::File { source: Source::Bytes(bytes), mode, owner }) => file.is(Sha256::digest(bytes.expose_secret()).0, *mode, owner.as_ref()),
            (Self::Link { target, .. }, Content::Link(desired)) => target == desired,
            (Self::File(_) | Self::Folder | Self::Link { .. } | Self::Other, Content::Absent | Content::File { .. } | Content::Link(_) | Content::Copy(_)) => false,
        }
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
    pub async fn read(&self, path: impl AsRef<Path>) -> Result<Option<Vec<u8>>, MachineError> { Ok(self.contents([path]).await?.into_values().next()) }

    pub async fn contents<T: FileContent>(&self, paths: impl IntoIterator<Item: AsRef<Path>>) -> Result<BTreeMap<PathBuf, T>, MachineError> {
        let files = self.observe(paths).await?.into_iter().map(|(path, node)| Ok(self.content(&path, node)?.map(|content| (path, content))));
        files.filter_map(Result::transpose).collect()
    }

    pub(crate) fn content<T>(&self, path: &Path, node: Node<T>) -> Result<Option<T>, MachineError> {
        let file = node.into_file().map_err(|source| self.failed(format!("read `{}`", path.display()), Some(source.into())))?;
        Ok(file.map(|file| file.content))
    }

    pub async fn read_folders(&self, folders: impl IntoIterator<Item: AsRef<Path>>, prefix: &str) -> Result<BTreeMap<PathBuf, Content>, MachineError> {
        Ok(self.nodes(folders, Some(prefix)).await?.into_iter().filter_map(|(path, node)| Some((path, node.into_content().ok()?))).collect())
    }

    pub async fn observe<T: FileContent>(&self, paths: impl IntoIterator<Item: AsRef<Path>>) -> Result<BTreeMap<PathBuf, Node<T>>, MachineError> { self.nodes(paths, None).await }

    pub async fn are_placed(&self, files: impl IntoIterator<Item = &(PathBuf, Content)>) -> Result<bool, MachineError> {
        let files = files.into_iter().collect::<Vec<_>>();
        let nodes = self.observe::<[u8; 32]>(files.iter().map(|(path, _)| path)).await?;
        Ok(files.iter().all(|(path, content)| nodes.get(path).map_or(matches!(content, Content::Absent), |node| node.matches(content))))
    }

    pub(crate) async fn nodes<T: FileContent>(&self, paths: impl IntoIterator<Item: AsRef<Path>>, prefix: Option<&str>) -> Result<BTreeMap<PathBuf, Node<T>>, MachineError> {
        let (paths, own) = (paths.into_iter().map(|path| path.as_ref().to_owned()).collect::<Vec<_>>(), (self.privilege == Privilege::Root).then_some(0));
        if paths.is_empty() {
            return Ok(BTreeMap::new());
        }
        let observed = if self.is_local() {
            let (paths, prefix) = (paths.clone(), prefix.map(str::to_owned));
            spawn_blocking(move || read_nodes(paths, prefix.as_deref(), own.unwrap_or_else(|| geteuid().as_raw()))).await.map_err(io::Error::from)?.map_err(MachineError::from)
        } else {
            self.with_privilege(Privilege::User).nodes_via_shell(&paths, prefix, own).await
        };
        match observed {
            Err(denied) if self.privilege == Privilege::Root && denied.kind() == ErrorKind::PermissionDenied => self.nodes_via_shell(&paths, prefix, own).await,
            observed => observed,
        }
    }

    async fn nodes_via_shell<T: FileContent>(&self, paths: &[PathBuf], prefix: Option<&str>, own: Option<u32>) -> Result<BTreeMap<PathBuf, Node<T>>, MachineError> {
        let own = own.map_or_default(|own| own.to_string());
        let (list, prefix) = prefix.map_or(("paths", ""), |prefix| ("folders", prefix));
        let input = arguments(iter::chain([T::READER, &own, list, prefix].map(OsStr::new), paths.iter().map(|path| path.as_os_str())))?;
        let output = self.open(shell(concat!(include_str!("files/access.sh"), include_str!("files/observe.sh")))).await?.output(input.as_slice()).await?;
        let reply = self.answered("read files", output)?;
        let nodes = self.split_records("file listing", &reply)?.into_iter().map(|[path, target, kind, status, content]| {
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

fn read_nodes<T: FileContent>(paths: Vec<PathBuf>, prefix: Option<&str>, own: u32) -> io::Result<BTreeMap<PathBuf, Node<T>>> {
    let paths = match prefix {
        None => paths,
        Some(prefix) => {
            let entries = paths.iter().map(|folder| existing(fs_err::read_dir(folder))).flatten_ok().flatten_ok().map(Result::flatten);
            let is_selected = |entry: &fs_err::DirEntry| entry.file_name().as_encoded_bytes().starts_with(prefix.as_bytes());
            entries.filter_ok(is_selected).map_ok(|entry| entry.path()).collect::<io::Result<Vec<_>>>()?
        }
    };
    paths.into_iter().map(|path| existing(Node::read(&path, own)).map(|node| node.flatten().map(|node| (path, node)))).filter_map(Result::transpose).collect()
}

fn is_null_device(metadata: &Metadata) -> io::Result<bool> {
    let null = fs_err::metadata("/dev/null")?;
    Ok((metadata.dev(), metadata.ino()) == (null.dev(), null.ino()))
}

// --- [WRITING]

impl Machine {
    pub async fn place(&self, files: impl IntoIterator<Item = (impl Into<PathBuf>, Content)>) -> Result<BTreeSet<PathBuf>, MachineError> {
        if self.is_this_process() {
            let files = files.into_iter().map(|(path, content)| (path.into(), content)).collect::<Vec<(PathBuf, Content)>>();
            return Ok(spawn_blocking(|| replacement::place(files)).await.map_err(io::Error::from)??);
        }
        let batch = Batch::new(files)?;
        let orders = batch.steps.iter().map(|Step { path, outer, content, .. }| {
            let (kind, details, upload) = match content {
                Content::Absent => ("absent", Vec::new(), None),
                Content::Link(target) => ("link", vec![target.clone().into()], None),
                Content::Copy(source) => ("copy", vec![source.clone().into()], None),
                Content::File { source, mode, owner } => {
                    let length = source.length()?;
                    let details = [length.to_string(), format!("{:o}", mode & 0o7777), owner.as_ref().map_or_default(Owner::to_string)];
                    ("file", details.map(OsString::from).into(), Some((path.as_path(), source, length)))
                }
            };
            Ok::<_, io::Error>((order(kind, path, outer.as_deref(), &details)?, upload))
        });
        let (orders, uploads): (Vec<_>, Vec<_>) = orders.collect::<io::Result<Vec<_>>>()?.into_iter().unzip();
        let changed = self.place_via_shell(&orders, uploads.into_iter().flatten()).await?;
        Ok(batch.placements(&changed))
    }

    pub async fn configure<T>(
        &self,
        files: impl IntoIterator<Item = (impl Into<PathBuf>, Content)>,
        adoption: impl Future<Output = Result<T, MachineError>>,
    ) -> Result<(BTreeSet<PathBuf>, T), MachineError> {
        let files = files.into_iter().map(|(path, content)| (path.into(), content)).collect::<Vec<(PathBuf, Content)>>();
        let paths = files.iter().map(|(path, _)| path.clone()).collect::<BTreeSet<_>>();
        let mut nodes = self.observe::<Vec<u8>>(paths.iter()).await?;
        let former = paths.into_iter().map(|path| match nodes.remove(&path).map_or(Ok(Content::Absent), Node::into_content) {
            Ok(content) => Ok((path, content)),
            Err(source) => Err(self.failed(format!("replace `{}`", path.display()), Some(source.into()))),
        });
        let former = former.collect::<Result<Vec<_>, _>>()?;
        let changed = self.place(files).await?;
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
        let current = self.observe::<[u8; 32]>([path]).await?.remove(path);
        if current.is_some_and(|node| matches!(node, Node::File(File { mode: 0o755, content, .. }) if content == download.sha256)) {
            return Ok(());
        }
        let source = format!("{} {}", hex::encode(download.sha256), download.url);
        let fetching = order("fetch", &Path::new(".").join(path).components().collect::<PathBuf>(), None, &[source.into(), "755".into()])?;
        self.place_via_shell(&[fetching], []).await.map(drop)
    }

    pub async fn remove_empty(&self, folders: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<(), MachineError> {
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

    async fn place_via_shell<'source>(&self, orders: &[Vec<u8>], uploads: impl IntoIterator<Item = (&'source Path, &'source Source, u64)>) -> Result<BTreeSet<PathBuf>, MachineError> {
        const PLACE: &str = concat!(include_str!("files/access.sh"), include_str!("files/place.sh"));
        if orders.is_empty() {
            return Ok(BTreeSet::new());
        }
        let script = if self.is_local() { detached(PLACE) } else { shell(PLACE) };
        let batch = format!(".{:016x}", RandomState::new().hash_one(()));
        let words = arguments(iter::chain([OsStr::new(&batch)], orders.iter().map(|order| OsStr::from_bytes(order))))?;
        let process = self.open(script.args([words.len().to_string()])).await?;
        let (mut input, received) = duplex(1 << 16);
        let sending = async move {
            input.write_all(&words).await?;
            for (path, source, length) in uploads {
                let mut content: Box<dyn AsyncRead + Send + Unpin + '_> = match source {
                    Source::Bytes(bytes) => Box::new(bytes.expose_secret()),
                    Source::File(file) => Box::new(fs_err::tokio::File::open(file).await?),
                };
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
        Ok(self.split_records("placed files", &reply)?.into_iter().map(|[path]| PathBuf::from(OsStr::from_bytes(path))).collect())
    }
}

// --- [ANSWERS]

impl Machine {
    fn answered(&self, operation: &str, output: CommandOutput) -> Result<Vec<u8>, MachineError> {
        use Errno::{EACCES, EBUSY, EEXIST, EFBIG, EISDIR, EMLINK, ENAMETOOLONG, ENOENT, ENOSPC, ENOTDIR, ENOTEMPTY, EPERM, EROFS, ETXTBSY};
        const OF_FILES: [Errno; 14] = [EACCES, EBUSY, EEXIST, EFBIG, EISDIR, EMLINK, ENAMETOOLONG, ENOENT, ENOSPC, ENOTDIR, ENOTEMPTY, EPERM, EROFS, ETXTBSY];
        output.success(operation).map_err(|source| {
            let host = self.host().into_owned();
            match source.diagnostic.lines().find_map(|line| OF_FILES.into_iter().find(|errno| line.ends_with(errno.desc()))) {
                Some(errno) => io::Error::new(io::Error::from(errno).kind(), format!("`{host}` could not {operation}: {}", source.diagnostic)).into(),
                None => MachineError::Command { host, source },
            }
        })
    }
}

// --- [SHELL_ARGUMENTS]

fn arguments<'word>(words: impl IntoIterator<Item = &'word OsStr>) -> io::Result<Vec<u8>> { Ok([b"{ set -- ".as_slice(), &quoted(words)?, b"\n}"].concat()) }

fn order(kind: &str, path: &Path, outer: Option<&Path>, details: &[OsString]) -> io::Result<Vec<u8>> {
    let outer = outer.map_or(OsStr::new(""), Path::as_os_str);
    quoted(iter::chain([OsStr::new(kind), path.as_os_str(), outer], details.iter().map(OsString::as_os_str)))
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_filesystem::replacement::{Content, Source};
pub use zirbana_filesystem::{Owner, Ownership};
