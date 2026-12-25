use core::error::Error;
use core::hash::BuildHasher;
use core::iter;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::hash::RandomState;
use std::io::{self, ErrorKind};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use itertools::Itertools;
use tokio::io::AsyncRead;
use tokio::task::spawn_blocking;
use zirbana_filesystem::downloads::Artifact;
pub use zirbana_filesystem::replacement::{Content, Placement};
use zirbana_filesystem::{Download, DownloadError, digest, existing, replacement};
#[cfg(feature = "ssh")]
use zirbana_terminal::process::{CommandOutput, ExitStatus};

use crate::commands::{Privilege, shell};
use crate::errors::MachineError;
use crate::machine::Machine;

// --- [VALUES] --------------------------------------------------------------------------

const PATHS: &str = r#"
    denied() { printf '%s: Permission denied\n' "$1" >&2; exit 77; }
    absent() {
        test ! -e "$1" || return 1
        case $1 in /*) above=$1;; *) above=$PWD/$1;; esac
        while above=${above%/*}; ! test -d "${above:-/}"; do :; done
        test -x "${above:-/}" || denied "$1"
    }
    is_program() { test -n "$(find "$1" -prune -type f -perm 755)"; }"#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    File(Vec<u8>),
    Link(PathBuf),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn here<T: Send + 'static>(work: impl FnOnce() -> io::Result<T> + Send + 'static) -> Result<T, MachineError> { Ok(spawn_blocking(work).await.map_err(io::Error::from)??) }

// --- [READING]

impl Machine {
    pub async fn read(&self, path: &Path, privilege: Privilege) -> Result<Option<Vec<u8>>, MachineError> { Ok(self.read_all([path], privilege).await?.remove(path)) }

    pub async fn read_all(&self, paths: impl IntoIterator<Item = &Path>, privilege: Privilege) -> Result<BTreeMap<PathBuf, Vec<u8>>, MachineError> {
        const FILES: &str = r#"for path do emit "$path" base64; done"#;
        let read = |path: PathBuf| existing(fs_err::read(&path)).map(|held| held.map(|bytes| (path, bytes)));
        self.look(FILES, "", paths, read, |[_, encoded]| Ok(Some(decoded(encoded)?)), privilege).await
    }

    pub async fn read_folders(&self, folders: impl IntoIterator<Item = &Path>, prefix: &str, privilege: Privilege) -> Result<BTreeMap<PathBuf, Entry>, MachineError> {
        const FOLDERS: &str = r#"
            for folder do
                absent "$folder/." && continue
                test -r "$folder" || denied "$folder"
                for path in "$folder"/* "$folder"/.*; do
                    case ${path##*/} in
                        "$option"*)
                            if test -L "$path"; then
                                printf '%s\0link\0' "$path"
                                readlink -- "$path" | base64
                                printf '\0'
                            elif test -f "$path"; then
                                emit "$path" base64
                            fi;;
                    esac
                done
            done"#;
        let start = prefix.to_owned();
        let list = move |folder: PathBuf| {
            let entries = existing(fs_err::read_dir(folder.join(".")))?.into_iter().flatten().map(|entry| {
                let entry = entry?;
                let path = folder.join(entry.file_name());
                let held = match entry.file_type()? {
                    _ if !entry.file_name().as_bytes().starts_with(start.as_bytes()) => None,
                    kind if kind.is_symlink() => existing(fs_err::read_link(&path))?.map(Entry::Link),
                    kind if kind.is_file() => existing(fs_err::read(&path))?.map(Entry::File),
                    _ => None,
                };
                Ok(held.map(|held| (path, held)))
            });
            entries.filter_map(Result::transpose).collect::<io::Result<Vec<_>>>()
        };
        let decode = |[kind, encoded]: [&[u8]; 2]| {
            let bytes = decoded(encoded)?;
            Ok(if kind == b"link" { bytes.strip_suffix(b"\n").map(|target| Entry::Link(OsStr::from_bytes(target).into())) } else { Some(Entry::File(bytes)) })
        };
        self.look(FOLDERS, prefix, folders, list, decode, privilege).await
    }

    pub async fn digests(&self, paths: impl IntoIterator<Item = &Path>, executable: bool, privilege: Privilege) -> Result<BTreeMap<PathBuf, [u8; 32]>, MachineError> {
        const DIGESTS: &str = r#"
            for path do
                if absent "$path" || { "$option" && ! is_program "$path"; }; then continue; fi
                emit "$path" sha256sum
            done"#;
        let read = move |path: PathBuf| {
            let held = existing(fs_err::symlink_metadata(&path))?;
            let wanted = held.filter(|held| !executable || (held.is_file() && held.permissions().mode() & 0o7777 == 0o755));
            Ok(wanted.map(|_| digest(fs_err::File::open(&path)?)).transpose()?.map(|digest| (path, digest)))
        };
        let decode = |[_, printed]: [&[u8]; 2]| {
            let mut digest = [0; 32];
            hex::decode_to_slice(printed.get(..64).unwrap_or(printed), &mut digest)?;
            Ok(Some(digest))
        };
        self.look(DIGESTS, if executable { "true" } else { "false" }, paths, read, decode, privilege).await
    }

    async fn look<Held: Send + 'static, Found: IntoIterator<Item = (PathBuf, Held)>>(
        &self,
        script: &str,
        option: &str,
        paths: impl IntoIterator<Item = &Path>,
        read: impl Fn(PathBuf) -> io::Result<Found> + Send + 'static,
        decode: fn([&[u8]; 2]) -> Result<Option<Held>, Box<dyn Error + Send + Sync>>,
        privilege: Privilege,
    ) -> Result<BTreeMap<PathBuf, Held>, MachineError> {
        const EMIT: &str = r#"
            set -e
            option=$1
            shift
            emit() {
                test -r "$1" || { absent "$1" || denied "$1"; return 0; }
                printf '%s\0%s\0' "$1" "$2"
                "$2" < "$1"
                printf '\0'
            }"#;
        let paths = paths.into_iter().map(Path::to_owned).collect::<Vec<_>>();
        if paths.is_empty() {
            return Ok(BTreeMap::new());
        }
        let command = shell(&format!("{PATHS}\n{EMIT}\n{script}"), iter::chain([OsStr::new(option)], paths.iter().map(|path| path.as_os_str())));
        let listed = |reply: Vec<u8>| -> Result<BTreeMap<_, _>, MachineError> {
            let held = self.records("file listing", &reply)?.into_iter().map(|[path, kind, content]| {
                let path = Path::new(OsStr::from_bytes(path));
                let held = decode([kind, content]).map_err(|source| self.malformed(format!("contents of `{}`", path.display()), Some(source)))?;
                Ok(held.map(|held| (path.to_owned(), held)))
            });
            held.filter_map(Result::transpose).collect()
        };
        let looked = match self {
            Self::Local => here(move || paths.into_iter().map(read).flatten_ok().collect()).await,
            #[cfg(feature = "ssh")]
            Self::Ssh(_) => match self.run(&command, &[], Privilege::User).await? {
                CommandOutput { status: ExitStatus::Exited(77), stderr, .. } => {
                    let refused = format!("`{}` refused {}", self.host(), String::from_utf8_lossy(stderr.trim_ascii()));
                    Err(io::Error::new(ErrorKind::PermissionDenied, refused).into())
                }
                output => self.require_success(output, || "read files".to_owned()).and_then(listed),
            },
        };
        match looked {
            Err(MachineError::Io(denied)) if denied.kind() == ErrorKind::PermissionDenied && privilege == Privilege::Root && !self.is_own(privilege) =>
                self.exec(&command, &[], privilege).await.and_then(listed),
            looked => looked,
        }
    }
}

fn decoded(encoded: &[u8]) -> Result<Vec<u8>, base64::DecodeError> { STANDARD.decode(encoded.iter().copied().filter(|byte| !byte.is_ascii_whitespace()).collect::<Vec<_>>()) }

// --- [WRITING]

impl Machine {
    pub async fn write(&self, path: &Path, bytes: &[u8], mode: u32, privilege: Privilege) -> Result<(), MachineError> {
        self.place(vec![Placement { path: path.to_owned(), content: Content::File { bytes: bytes.to_vec(), mode } }], privilege).await
    }

    pub async fn upload(&self, source: &Path, path: &Path, mode: u32, privilege: Privilege) -> Result<(), MachineError> {
        let (path, file) = (path.to_owned(), fs_err::tokio::File::open(source).await?);
        if self.is_own(privilege) {
            let file = file.into_std().await;
            here(move || replacement::create(&path, mode, file)).await
        } else {
            let length = file.metadata().await?.len().to_string();
            self.put([(path, "stream", mode, length.into())], file, privilege).await
        }
    }

    pub async fn install(&self, download: &Download<'_>, path: &Path, privilege: Privilege) -> Result<(), MachineError> {
        if self.is_own(privilege) {
            download.install(Artifact::Executable(path)).await.map_err(|failure| match failure {
                DownloadError::Io(source) => source.into(),
                failure => self.failed(format!("install `{}`", path.display()), Some(failure.into())),
            })
        } else {
            let source = format!("{} {}", hex::encode(download.sha256), download.url);
            self.put([(path.to_owned(), "fetch", 0o755, source.into())], tokio::io::empty(), privilege).await
        }
    }

    pub async fn link(&self, target: &Path, path: &Path, privilege: Privilege) -> Result<(), MachineError> {
        self.place(vec![Placement { path: path.to_owned(), content: Content::Link(target.to_owned()) }], privilege).await
    }

    pub async fn remove(&self, path: &Path, privilege: Privilege) -> Result<(), MachineError> { self.place(vec![Placement { path: path.to_owned(), content: Content::Absent }], privilege).await }

    pub async fn place(&self, placements: Vec<Placement>, privilege: Privilege) -> Result<(), MachineError> {
        if self.is_own(privilege) {
            here(move || replacement::place(placements)).await
        } else {
            let contents = placements.iter().filter_map(|placement| if let Content::File { bytes, .. } = &placement.content { Some(bytes.as_slice()) } else { None });
            let input = contents.collect::<Vec<_>>().concat();
            let placed = placements.into_iter().map(|Placement { path, content }| match content {
                Content::Absent => (path, "absent", 0, OsString::new()),
                Content::File { bytes, mode } => (path, "bytes", mode, bytes.len().to_string().into()),
                Content::Link(target) => (path, "link", 0, target.into()),
                Content::Copy(source) => (path, "copy", 0, source.into()),
            });
            self.put(placed, input.as_slice(), privilege).await
        }
    }

    async fn put(&self, placed: impl IntoIterator<Item = (PathBuf, &'static str, u32, OsString)>, input: impl AsyncRead, privilege: Privilege) -> Result<(), MachineError> {
        const PUT: &str = r#"
            batch=$1
            shift
            case $(uname -s) in
                Linux) persist() { find "$@" \( -type f -o -type d \) -exec sync {} +; }; flush() { :; };;
                *) persist() { :; }; flush() { sync; };;
            esac
            present() { test -e "$1" || test -L "$1"; }
            is_folder() { test -d "$1" && test ! -L "$1"; }
            create() { test -d "${1:-/}" || { create "${1%/*}"; mkdir -p -- "$1"; persist "${1%/*}/" -prune; }; }
            download() { curl --fail --silent --show-error --location --connect-timeout 15 --speed-limit 1 --speed-time 30 --retry 3 --output "$staged" -- "${detail#* }"; }
            each() {
                step=$1
                shift
                while test $# -gt 0; do
                    kind=$1 target=$2 staged=$3 mode=$4 detail=$5
                    shift 5
                    parent=${target%/*} folder=${staged%/*}
                    former=$folder.former
                    "$step"
                done
            }
            stage() {
                if test "$kind" = copy && ! present "$detail"; then absent "$detail"; kind=absent; fi
                case ${target:+outer}$kind in
                    outerabsent) if present "$target"; then test -w "${parent:-/}" || denied "$target"; else absent "$target"; fi;;
                    outercopy) ;;
                    outer*) ! is_folder "$target" || { printf '%s: Is a directory\n' "$target" >&2; exit 1; };;
                    *) rm -rf -- "$staged";;
                esac
                test "$kind" != absent || return 0
                if test "$kind" = fetch && present "$target" && is_program "$target"; then
                    case $(sha256sum < "$target") in "${detail%% *}"*) return;; esac
                fi
                if test -n "$target"; then create "$parent"; (umask 077; mkdir -- "$folder"); else create "$folder"; fi
                case $kind in
                    link) ln -s -- "$detail" "$staged";;
                    copy)
                        cp -al -- "$detail" "$staged" 2>/dev/null || { rm -rf -- "$staged"; cp -a -- "$detail" "$staged"; }
                        find "$staged" -name "$batch.*" -prune -exec rm -rf -- {} +;;
                    fetch)
                        download || case $? in 18|35|52|55|56|92) download;; *) exit 1;; esac
                        found=$(sha256sum < "$staged")
                        test "${found%% *}" = "${detail%% *}" || { printf '%s has SHA-256 %s, expected %s\n' "${detail#* }" "${found%% *}" "${detail%% *}" >&2; exit 1; }
                        chmod "$mode" "$staged";;
                    *)
                        (umask 077; : > "$staged")
                        if test "$kind" = stream; then cat; elif test "$detail" -gt 0; then dd bs="$detail" count=1 iflag=fullblock status=none; fi > "$staged"
                        received=$(wc -c < "$staged")
                        test "$received" -eq "$detail" || { printf '%s: received %s of %s bytes\n' "${target:-$staged}" "$received" "$detail" >&2; exit 1; }
                        chmod "$mode" "$staged";;
                esac
                persist "$staged"
                test -n "$target" || persist "$folder" -prune
            }
            commit() {
                test -n "$target" || return 0
                if present "$staged"; then
                    if is_folder "$target" || { present "$target" && is_folder "$staged"; }; then mv -- "$target" "$former"; fi
                    mv -f -- "$staged" "$parent/"
                elif test "$kind" != fetch; then
                    rm -rf -- "$target"
                fi
                test ! -d "$parent/" || persist "$parent/" -prune
            }
            discard() {
                test -n "$target" || return 0
                present "$target" || ! present "$former" || mv -- "$former" "$target"
                rm -rf -- "$folder" "$former"
            }
            trap : HUP INT TERM
            (set -e; each stage "$@"; flush; trap '' HUP INT TERM; each commit "$@"; flush)
            status=$?
            each discard "$@" 2>/dev/null
            exit "$status""#;
        let batch = format!(".{:016x}", RandomState::new().hash_one(()));
        let mut outer = Vec::<[PathBuf; 2]>::new();
        let words = placed.into_iter().map(|(path, kind, mode, detail)| {
            let path = Path::new(".").join(path).components().collect::<PathBuf>();
            let name = path.file_name().ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, format!("`{}` names no file or folder", path.display())))?;
            let within = outer.iter().rev().find_map(|[target, staged]| path.strip_prefix(target).ok().map(|rest| staged.iter().chain(rest).collect()));
            let [target, staged] = within.map_or_else(
                || {
                    let staged = path.with_file_name(format!("{batch}.{}", outer.len())).join(name);
                    outer.push([path.clone(), staged.clone()]);
                    [path.clone(), staged]
                },
                |staged| [PathBuf::new(), staged],
            );
            Ok::<_, io::Error>([kind.into(), target.into(), staged.into(), format!("{:o}", mode & 0o7777).into(), detail])
        });
        match words.flatten_ok().collect::<Result<Vec<_>, _>>()?.as_slice() {
            [] => Ok(()),
            words => self.open(shell(&format!("{PATHS}\n{PUT}"), iter::chain([OsStr::new(&batch)], words.iter().map(AsRef::as_ref))), privilege).await?.success(input).await.map(drop),
        }
    }
}
