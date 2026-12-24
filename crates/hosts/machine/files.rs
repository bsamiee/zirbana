use core::iter;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use tokio::io::AsyncRead;
use tokio::task::spawn_blocking;

use crate::commands::Privilege;
use crate::errors::MachineError;
use crate::machine::Machine;

// --- [VALUES] --------------------------------------------------------------------------

const ABSENT: u32 = 3;
const DENIED: u32 = 77;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct WriteOptions {
    pub mode: u32,
    pub privilege: Privilege,
    pub create_new: bool,
}

impl Default for WriteOptions {
    fn default() -> Self { Self { mode: 0o644, privilege: Privilege::User, create_new: false } }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    File(Vec<u8>),
    Link(PathBuf),
}

#[derive(Clone, Copy)]
enum Selection<'paths> {
    Files(&'paths [&'paths Path]),
    Folder { folder: &'paths Path, prefix: &'paths str },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [READING]

impl Machine {
    pub async fn read(&self, path: &Path, privilege: Privilege) -> Result<Option<Vec<u8>>, MachineError> { Ok(self.read_all([path], privilege).await?.remove(path)) }

    pub async fn read_all(&self, paths: impl IntoIterator<Item = &Path>, privilege: Privilege) -> Result<BTreeMap<PathBuf, Vec<u8>>, MachineError> {
        let paths = paths.into_iter().collect::<Vec<_>>();
        let files = |entries: BTreeMap<_, _>| {
            entries
                .into_iter()
                .filter_map(|(path, entry)| match entry {
                    Entry::File(bytes) => Some((path, bytes)),
                    Entry::Link(_) => None,
                })
                .collect()
        };
        match self {
            _ if paths.is_empty() => Ok(BTreeMap::new()),
            Self::Local => {
                let read = stream::iter(paths.iter().copied())
                    .then(async |path| Ok(found(fs_err::tokio::read(path).await)?.map(|bytes| (path.to_owned(), bytes))))
                    .try_filter_map(async |entry| Ok(entry))
                    .try_collect()
                    .await;
                match read {
                    Err(failed) if is_denied(&failed, privilege) => self.select(Selection::Files(&paths), privilege).await.map(files),
                    settled => settled.map_err(MachineError::from),
                }
            }
            #[cfg(feature = "ssh")]
            Self::Ssh(_) => self.select(Selection::Files(&paths), privilege).await.map(files),
        }
    }

    pub async fn read_folder(&self, folder: &Path, prefix: &str, privilege: Privilege) -> Result<BTreeMap<PathBuf, Entry>, MachineError> {
        let selection = Selection::Folder { folder, prefix };
        match self {
            Self::Local => {
                let (folder, head) = (folder.to_owned(), prefix.as_bytes().to_vec());
                match spawn_blocking(move || entries(&folder, &head)).await.map_err(io::Error::from)? {
                    Err(failed) if is_denied(&failed, privilege) => self.select(selection, privilege).await,
                    settled => settled.map_err(MachineError::from),
                }
            }
            #[cfg(feature = "ssh")]
            Self::Ssh(_) => self.select(selection, privilege).await,
        }
    }

    async fn select(&self, selection: Selection<'_>, privilege: Privilege) -> Result<BTreeMap<PathBuf, Entry>, MachineError> {
        const READ: &str = r#"
            set -e
            emit() {
                test -r "$1" || { printf 'cannot read %s\n' "$1" >&2; exit 77; }
                printf '%s\0file\0' "$1"
                base64 < "$1"
                printf '\0'
            }
            case "$1" in
                files) shift; for path do absent "$path" || emit "$path"; done;;
                folder)
                    folder=$2 prefix=$3
                    absent "$folder" && exit 0
                    test -r "$folder" && test -x "$folder" || exit 77
                    for path in "$folder"/* "$folder"/.[!.]* "$folder"/..?*; do
                        case ${path##*/} in
                            "$prefix"*)
                                if test -L "$path"; then
                                    target=$(readlink -- "$path" && printf .)
                                    printf '%s\0link\0' "$path"
                                    printf '%s' "${target%.}" | base64
                                    printf '\0'
                                elif test -f "$path"; then
                                    emit "$path"
                                fi;;
                        esac
                    done;;
            esac"#;
        let arguments = match selection {
            Selection::Files(paths) => iter::chain([OsStr::new("files")], paths.iter().map(|path| path.as_os_str())).collect::<Vec<_>>(),
            Selection::Folder { folder, prefix } => vec![OsStr::new("folder"), folder.as_os_str(), OsStr::new(prefix)],
        };
        let output = self.escalate(READ, &arguments, privilege).await?;
        let reply = self.require_success(output, || "read files".to_owned())?.stdout;
        let invalid = || self.malformed("file listing", None);
        let mut fields = reply.split_inclusive(|&byte| byte == 0).map(|field| field.strip_suffix(&[0]).ok_or_else(invalid));
        iter::from_fn(|| {
            fields.next().map(|path| {
                let path = PathBuf::from(OsStr::from_bytes(path?));
                let (kind, encoded) = (fields.next().ok_or_else(invalid)??, fields.next().ok_or_else(invalid)??);
                let mut contents = STANDARD
                    .decode(encoded.iter().copied().filter(|byte| !byte.is_ascii_whitespace()).collect::<Vec<_>>())
                    .map_err(|source| self.malformed(format!("contents of {}", path.display()), Some(Box::new(source))))?;
                match kind {
                    b"file" => Ok((path, Entry::File(contents))),
                    b"link" => {
                        contents.pop_if(|last| *last == b'\n');
                        Ok((path, Entry::Link(PathBuf::from(OsStr::from_bytes(&contents)))))
                    }
                    _ => Err(invalid()),
                }
            })
        })
        .collect()
    }

    pub async fn digest(&self, path: &Path, privilege: Privilege) -> Result<Option<[u8; 32]>, MachineError> { self.file_digest(path, privilege, false).await }

    pub async fn executable_digest(&self, path: &Path, privilege: Privilege) -> Result<Option<[u8; 32]>, MachineError> { self.file_digest(path, privilege, true).await }

    async fn file_digest(&self, path: &Path, privilege: Privilege, executable: bool) -> Result<Option<[u8; 32]>, MachineError> {
        match self {
            Self::Local => {
                let file = path.to_owned();
                let read = if executable { zirbana_filesystem::downloads::executable_digest } else { zirbana_filesystem::downloads::digest };
                match spawn_blocking(move || read(&file)).await.map_err(io::Error::from)? {
                    Err(failed) if is_denied(&failed, privilege) => self.command_digest(path, privilege, executable).await,
                    settled => settled.map_err(MachineError::from),
                }
            }
            #[cfg(feature = "ssh")]
            Self::Ssh(_) => self.command_digest(path, privilege, executable).await,
        }
    }

    async fn command_digest(&self, path: &Path, privilege: Privilege, executable: bool) -> Result<Option<[u8; 32]>, MachineError> {
        const DIGEST: &str = r#"
            absent "$1" && exit 3
            test -z "$2" || { test -f "$1" && test ! -L "$1" && test -x "$1"; } || exit 3
            test -r "$1" || exit 77
            if command -v sha256sum >/dev/null 2>&1; then exec sha256sum < "$1"; else exec shasum -a 256 < "$1"; fi"#;
        let output = self.escalate(DIGEST, &[path.as_os_str(), OsStr::new(if executable { "x" } else { "" })], privilege).await?;
        match output.status {
            ABSENT => Ok(None),
            _ => {
                let printed = self.require_success(output, || format!("digest {}", path.display()))?.stdout;
                let mut digest = [0; 32];
                hex::decode_to_slice(printed.get(..64).unwrap_or(&printed), &mut digest).map_err(|source| self.malformed(format!("SHA-256 digest of {}", path.display()), Some(Box::new(source))))?;
                Ok(Some(digest))
            }
        }
    }

    async fn escalate(&self, script: &str, arguments: &[&OsStr], privilege: Privilege) -> Result<crate::commands::CommandOutput, MachineError> {
        const ABSENCE: &str = r#"
            absent() {
                test ! -e "$1" || return 1
                case $1 in /*) above=$1;; *) above=$PWD/$1;; esac
                while above=${above%/*}; ! test -d "${above:-/}"; do :; done
                test -x "${above:-/}" || exit 77
            }"#;
        let script = format!("{ABSENCE}{script}");
        let command = || ["sh", "-c", &script, "sh"].map(OsStr::new).into_iter().chain(arguments.iter().copied());
        let output = self.run(command(), &[], Privilege::User).await?;
        match (output.status, privilege) {
            (DENIED, Privilege::Root) => self.run(command(), &[], privilege).await,
            _ => Ok(output),
        }
    }
}

fn entries(folder: &Path, prefix: &[u8]) -> io::Result<BTreeMap<PathBuf, Entry>> {
    found(fs_err::read_dir(folder))?
        .into_iter()
        .flatten()
        .filter(|item| item.as_ref().map_or(true, |entry| entry.file_name().as_bytes().starts_with(prefix)))
        .map(|item| {
            let item = item?;
            let path = item.path();
            let entry = match found(item.file_type())? {
                Some(kind) if kind.is_file() => found(fs_err::read(&path))?.map(Entry::File),
                Some(kind) if kind.is_symlink() => found(fs_err::read_link(&path))?.map(Entry::Link),
                Some(_) | None => None,
            };
            Ok(entry.map(|entry| (path, entry)))
        })
        .filter_map(Result::transpose)
        .collect()
}

fn found<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(None),
        settled => settled.map(Some),
    }
}

fn is_denied(failed: &io::Error, privilege: Privilege) -> bool { privilege == Privilege::Root && failed.kind() == io::ErrorKind::PermissionDenied }

// --- [WRITING]

impl Machine {
    pub async fn write(&self, path: &Path, bytes: Vec<u8>, options: WriteOptions) -> Result<(), MachineError> {
        if self.replaces_directly(options) {
            let path = path.to_owned();
            return Ok(spawn_blocking(move || zirbana_filesystem::replace(&path, options.mode, bytes.as_slice())).await.map_err(io::Error::from)??);
        }
        self.stage(path, u64::try_from(bytes.len()).map_err(io::Error::other)?, bytes.as_slice(), options).await
    }

    pub async fn upload(&self, source: &Path, path: &Path, options: WriteOptions) -> Result<(), MachineError> {
        let opened = fs_err::tokio::File::open(source).await?;
        if self.replaces_directly(options) {
            let (path, file) = (path.to_owned(), opened.into_std().await);
            return Ok(spawn_blocking(move || zirbana_filesystem::replace(&path, options.mode, file)).await.map_err(io::Error::from)??);
        }
        self.stage(path, opened.metadata().await?.len(), opened, options).await
    }

    fn replaces_directly(&self, options: WriteOptions) -> bool { matches!(self, Self::Local) && !options.create_new && (options.privilege == Privilege::User || rustix::process::geteuid().is_root()) }

    async fn stage(&self, path: &Path, size: u64, input: impl AsyncRead + Unpin, WriteOptions { mode, privilege, create_new }: WriteOptions) -> Result<(), MachineError> {
        const STAGE: &str = r#"
            set -e
            target=$1
            case "$target" in /*) :;; *) target=./$target;; esac
            name=${target##*/}
            case "$name" in ''|.|..) printf '%s: not a file path\n' "$1" >&2; exit 1;; esac
            parent=${target%/*}
            parent=${parent:-/}
            mkdir -p -- "$parent"
            staged=$(mktemp "$parent/.$name.XXXXXX")
            trap 'rm -f -- "$staged"' EXIT
            trap 'exit 1' HUP INT TERM
            cat > "$staged"
            received=$(wc -c < "$staged")
            test "$received" -eq "$3" || { printf 'received %s of %s bytes\n' "$received" "$3" >&2; exit 1; }
            chmod "$2" "$staged"
            system=$(uname -s)
            persist() { case "$system" in Linux) sync "$1";; *) sync;; esac; }
            persist "$staged"
            case "$4:$system" in
                create:*)
                    if command -v link >/dev/null 2>&1; then set -- link "$staged" "$target"; else set -- ln -T -- "$staged" "$target"; fi
                    "$@" || { if test -e "$target" || test -L "$target"; then exit 3; fi; exit 1; }
                    rm -f -- "$staged";;
                replace:Linux) mv -fT -- "$staged" "$target";;
                replace:*) perl -e 'rename($ARGV[0], $ARGV[1]) or die "$ARGV[1]: $!\n"' "$staged" "$target";;
            esac
            persist "$parent""#;
        let mode = format!("{:o}", mode & 0o7777);
        let effect = if create_new { "create" } else { "replace" };
        let length = size.to_string();
        let command = ["sh", "-c", STAGE, "sh"].map(OsStr::new).into_iter().chain([path.as_os_str()]).chain([mode.as_str(), &length, effect].map(OsStr::new));
        let output = self.feed(command, tokio::io::AsyncReadExt::take(input, size.saturating_add(1)), privilege).await?;
        match output.status {
            ABSENT if create_new => Err(io::Error::new(io::ErrorKind::AlreadyExists, path.display().to_string()).into()),
            _ => self.require_success(output, || format!("write {}", path.display())).map(drop),
        }
    }

    pub async fn remove(&self, paths: impl IntoIterator<Item: AsRef<Path>>, privilege: Privilege) -> Result<(), MachineError> {
        let paths = paths.into_iter().map(|path| path.as_ref().as_os_str().to_owned()).collect::<Vec<_>>();
        let command = || ["rm", "-rf", "--"].map(OsStr::new).into_iter().chain(paths.iter().map(AsRef::as_ref));
        OptionFuture::from((!paths.is_empty()).then(|| self.exec(command(), &[], privilege))).await.transpose().map(drop)
    }
}
