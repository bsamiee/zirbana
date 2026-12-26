use core::{error::Error, hash::BuildHasher, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::hash::RandomState;
use std::io::{self, ErrorKind};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use shlex::bytes::try_join;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::task::spawn_blocking;
use zirbana_filesystem::{Download, DownloadError, digest, downloads::Artifact, replacement};
use zirbana_terminal::process::ExitStatus;

use crate::commands::{Privilege, decode_base64, shell};
use crate::{errors::MachineError, machine::Machine};

// --- [VALUES] --------------------------------------------------------------------------

const FILE_PRIMITIVES: &str = r#"
    command -v sha256sum >/dev/null || sha256sum() { shasum -a 256 "$@"; }
    denied() { printf '%s: Permission denied\n' "$1" >&2; exit 77; }
    absent() {
        test ! -e "$1" || return 1
        case $1 in /*) above=$1;; *) above=$PWD/$1;; esac
        while above=${above%/*}; ! test -d "${above:-/}"; do :; done
        test -x "${above:-/}" || denied "$1"
    }"#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    File(Vec<u8>),
    Link(PathBuf),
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

fn checksum(printed: &[u8]) -> Result<[u8; 32], hex::FromHexError> {
    let mut hash = [0; 32];
    hex::decode_to_slice(printed.get(..2 * hash.len()).unwrap_or(printed), &mut hash)?;
    Ok(hash)
}

impl Machine {
    pub async fn read(&self, path: &Path, privilege: Privilege) -> Result<Option<Vec<u8>>, MachineError> { Ok(self.read_all([path], privilege).await?.remove(path)) }

    pub async fn read_all(&self, paths: impl IntoIterator<Item = &Path>, privilege: Privilege) -> Result<BTreeMap<PathBuf, Vec<u8>>, MachineError> {
        const FILES: &str = r#"for path do emit "$path" base64; done"#;
        self.read_entries(FILES, paths, |_, encoded| Ok(decode_base64(encoded)?), privilege).await
    }

    pub async fn read_folders<'path>(&self, folders: impl IntoIterator<Item = &'path Path>, prefix: &'path str, privilege: Privilege) -> Result<BTreeMap<PathBuf, Entry>, MachineError> {
        const FOLDERS: &str = r#"
            prefix=$1
            shift
            for folder do
                absent "$folder/." && continue
                test -r "$folder" || denied "$folder"
                for path in "$folder"/* "$folder"/.*; do
                    case ${path##*/} in
                        "$prefix"*)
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
        let decode = |kind: &[u8], encoded: &[u8]| {
            let bytes = decode_base64(encoded)?;
            Ok(if kind == b"link" { Entry::Link(OsStr::from_bytes(bytes.strip_suffix(b"\n").unwrap_or(&bytes)).into()) } else { Entry::File(bytes) })
        };
        self.read_entries(FOLDERS, iter::chain([Path::new(prefix)], folders), decode, privilege).await
    }

    pub async fn digests(&self, paths: impl IntoIterator<Item = &Path>, executable: bool, privilege: Privilege) -> Result<BTreeMap<PathBuf, [u8; 32]>, MachineError> {
        const FILES: &str = r#"for path do emit "$path" sha256sum; done"#;
        const PROGRAMS: &str = r#"for path do absent "$path" || case $(ls -ld -- "$path") in -rwxr-xr-x*) emit "$path" sha256sum;; esac; done"#;
        self.read_entries(if executable { PROGRAMS } else { FILES }, paths, |_, printed| Ok(checksum(printed)?), privilege).await
    }

    pub async fn file_fingerprints(&self, paths: impl IntoIterator<Item = &Path>, privilege: Privilege) -> Result<BTreeMap<PathBuf, (u32, [u8; 32])>, MachineError> {
        const FILES: &str = r#"
            case $(uname -s) in Darwin) mode='stat -f %Lp';; *) mode='stat -c %a';; esac
            for path do
                absent "$path" && continue
                test -f "$path" && ! test -L "$path" || continue
                permissions=$($mode -- "$path")
                test -r "$path" || denied "$path"
                printf '%s\0%s\0' "$path" "$permissions"
                sha256sum < "$path"
                printf '\0'
            done"#;
        self.read_entries(FILES, paths, |mode, printed| Ok((u32::from_str_radix(str::from_utf8(mode)?, 8)?, checksum(printed)?)), privilege).await
    }

    pub async fn existing(&self, paths: impl IntoIterator<Item = &Path>, privilege: Privilege) -> Result<BTreeSet<PathBuf>, MachineError> {
        const PRESENT: &str = r#"for path do absent "$path" || printf '%s\0present\0\0' "$path"; done"#;
        Ok(self.read_entries(PRESENT, paths, |_, _| Ok(()), privilege).await?.into_keys().collect())
    }

    async fn read_entries<T>(
        &self,
        script: &str,
        words: impl IntoIterator<Item = &Path>,
        decode: fn(&[u8], &[u8]) -> Result<T, Box<dyn Error + Send + Sync>>,
        privilege: Privilege,
    ) -> Result<BTreeMap<PathBuf, T>, MachineError> {
        const DENIED: ExitStatus = ExitStatus::Exited(77);
        const EMIT: &str = r#"
            words=$(cat) && eval "$words" || exit
            set -e
            emit() {
                test -r "$1" || { absent "$1" || denied "$1"; return 0; }
                printf '%s\0file\0' "$1"
                "$2" < "$1"
                printf '\0'
            }"#;
        let (command, input) = (shell(&format!("{FILE_PRIMITIVES}\n{EMIT}\n{script}"), [""; 0]), arguments(words.into_iter().map(Path::as_os_str))?);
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
        self.nul_records("file listing", &reply)?
            .into_iter()
            .map(|[path, kind, content]| {
                let path = Path::new(OsStr::from_bytes(path));
                let entry = decode(kind, content).map_err(|source| self.malformed(format!("contents of `{}`", path.display()), Some(source)))?;
                Ok((path.to_owned(), entry))
            })
            .collect()
    }
}

// --- [WRITING]

impl Machine {
    pub async fn reconcile_files(&self, files: &[(&Path, &[u8], u32)], privilege: Privilege) -> Result<(), MachineError> {
        let held = self.file_fingerprints(files.iter().map(|&(path, ..)| path), privilege).await?;
        let changed = files.iter().map(|&(path, bytes, mode)| {
            let same = matches!(held.get(path), Some((prior, hash)) if *prior == mode && *hash == digest(bytes)?);
            Ok::<_, io::Error>((!same).then(|| Placement { path: path.to_owned(), content: Content::File { bytes: bytes.to_vec(), mode } }))
        });
        self.place(changed.filter_map(Result::transpose).collect::<Result<_, _>>()?, privilege).await
    }

    pub async fn write(&self, path: &Path, bytes: &[u8], mode: u32, privilege: Privilege) -> Result<(), MachineError> {
        self.place(vec![Placement { path: path.to_owned(), content: Content::File { bytes: bytes.to_vec(), mode } }], privilege).await
    }

    pub async fn upload(&self, source: &Path, path: &Path, mode: u32, privilege: Privilege) -> Result<(), MachineError> {
        let (path, file) = (path.to_owned(), fs_err::tokio::File::open(source).await?);
        if self.has_local_privilege(privilege) {
            let file = file.into_std().await;
            blocking_io(move || replacement::create(&path, mode, file)).await
        } else {
            let length = file.metadata().await?.len().to_string();
            self.place_via_shell([(path, "stream", mode, length.into())], file, privilege).await
        }
    }

    pub async fn install(&self, download: &Download<'_>, path: &Path, privilege: Privilege) -> Result<(), MachineError> {
        if self.has_local_privilege(privilege) {
            return download.install(Artifact::Executable(path)).await.map_err(|failure| match failure {
                DownloadError::Io(source) => source.into(),
                failure => self.failed(format!("install `{}`", path.display()), Some(failure.into())),
            });
        }
        let source = format!("{} {}", hex::encode(download.sha256), download.url);
        self.place_via_shell([(path.to_owned(), "fetch", 0o755, source.into())], tokio::io::empty(), privilege).await
    }

    pub async fn link(&self, target: &Path, path: &Path, privilege: Privilege) -> Result<(), MachineError> {
        self.place(vec![Placement { path: path.to_owned(), content: Content::Link(target.to_owned()) }], privilege).await
    }

    pub async fn remove(&self, path: &Path, privilege: Privilege) -> Result<(), MachineError> { self.place(vec![Placement { path: path.to_owned(), content: Content::Absent }], privilege).await }

    pub async fn remove_empty(&self, folders: impl IntoIterator<Item = &Path>, privilege: Privilege) -> Result<(), MachineError> {
        const REMOVE: &str = r#"for folder do rmdir -- "$folder" 2>/dev/null || :; done"#;
        self.exec(shell(REMOVE, folders), &[], privilege).await.map(drop)
    }

    pub async fn place(&self, placements: Vec<Placement>, privilege: Privilege) -> Result<(), MachineError> {
        if placements.is_empty() {
            return Ok(());
        }
        if self.has_local_privilege(privilege) {
            blocking_io(move || replacement::place(placements)).await
        } else {
            let contents = placements.iter().filter_map(|placement| if let Content::File { bytes, .. } = &placement.content { Some([bytes, b"\n".as_slice()]) } else { None });
            let input = contents.flatten().collect::<Vec<_>>().concat();
            let placed = placements.into_iter().map(|Placement { path, content }| match content {
                Content::Absent => (path, "absent", 0, OsString::new()),
                Content::File { bytes, mode } => (path, "bytes", mode, bytes.len().to_string().into()),
                Content::Link(target) => (path, "link", 0, target.into()),
                Content::Copy(source) => (path, "copy", 0, with_dot_prefix(&source).into()),
            });
            self.place_via_shell(placed, input.as_slice(), privilege).await
        }
    }

    async fn place_via_shell(&self, placed: impl IntoIterator<Item = (PathBuf, &'static str, u32, OsString)>, input: impl AsyncRead, privilege: Privilege) -> Result<(), MachineError> {
        const PLACE: &str = r#"
            words=$(dd bs="$1" count=1 iflag=fullblock status=none) && eval "$words" || exit
            batch=$1
            shift
            system=$(uname -s)
            persist() { cat >/dev/null; sync; }
            if test "$system" = Linux; then persist() { sort -zu | xargs -0r sh -c 'exec find "$@" '"$1"' \( -type f -o -type d \) -exec sync {} +' sh; }; fi
            refuse() { printf '%s: %s\n' "$1" "$2" >&2; exit 1; }
            present() { test -e "$1" || test -L "$1"; }
            is_folder() { test -d "$1" && test ! -L "$1"; }
            create() { test -d "${1:-/}" || { create "${1%/*}"; mkdir -p -- "$1"; test "$system" != Linux || sync "${1%/*}/"; }; }
            reserve() { test -d "$1" || mkdir -m 700 -- "$1"; }
            each() {
                step=$1
                shift
                for placed do
                    eval "set -- $placed"
                    kind=$1 path=$2 outer=$3 mode=$4 detail=$5
                    parent=${outer:-$path}
                    parent=${parent%/*}
                    staged=$parent/$batch.new/${path#"$parent/"} former=$parent/$batch.old
                    $step
                done
            }
            stage() {
                if test "$kind" = copy && ! present "$detail"; then absent "$detail"; kind=absent; fi
                if test -n "$outer"; then
                    within=${staged%/*}
                    while test "${within##*/}" != "$batch.new"; do
                        if test -L "$within"; then test "$kind" != absent || return 0; refuse "$path" 'Not a directory'; fi
                        within=${within%/*}
                    done
                    ! present "$staged" || rm -rf -- "$staged"
                elif present "$path"; then
                    test -w "$parent/" || denied "$path"
                    case $kind in absent|copy) ;; *) ! is_folder "$path" || refuse "$path" 'Is a directory';; esac
                else
                    absent "$path"
                fi
                test "$kind" != absent || return 0
                create "$parent"
                reserve "$parent/$batch.new"
                create "${staged%/*}"
                case $kind in
                    link) ln -s -- "$detail" "$staged"; return;;
                    copy)
                        made=$staged
                        case $staged in "$detail"/*) reserve "${detail%/*}/$batch.old"; made=${detail%/*}/$batch.old/${path##*/};; esac
                        { test ! -L "$detail" && cp -al -- "$detail" "$made" 2>/dev/null; } || { rm -rf -- "$made"; cp -a -- "$detail" "$made"; }
                        test "$made" = "$staged" || mv -- "$made" "$staged"
                        ! is_folder "$staged" || find "$staged" -name "$batch.*" -prune -exec rm -rf -- {} +
                        return;;
                    fetch)
                        case $(ls -ld -- "$path" 2>/dev/null) in -rwxr-xr-x*) case $(sha256sum < "$path") in "${detail%% *}"*) exit 0;; esac;; esac
                        curl --fail --silent --show-error --location --connect-timeout 15 --speed-limit 1 --speed-time 30 --retry 3 --output "$staged" -- "${detail#* }"
                        found=$(sha256sum < "$staged")
                        test "${found%% *}" = "${detail%% *}" || refuse "${detail#* }" "SHA-256 ${found%% *} in place of ${detail%% *}";;
                    stream)
                        cat > "$staged"
                        received=$(wc -c < "$staged")
                        test "$received" -eq "$detail" || refuse "$path" "received $received of $detail bytes";;
                    bytes)
                        if test "$detail" -gt 0; then dd bs="$detail" count=1 iflag=fullblock status=none; fi > "$staged"
                        read -r _ || refuse "$path" "received less than $detail bytes";;
                esac
                chmod "$mode" "$staged"
            }
            retire() { reserve "$1"; mv -- "$path" "$1/"; }
            commit() {
                if test -n "$outer"; then return; fi
                if ! present "$staged"; then
                    ! present "$path" || retire "$parent/$batch.gone"
                elif test -L "$staged" || test -L "$path" || ! test "$staged" -ef "$path"; then
                    if is_folder "$path" || { present "$path" && is_folder "$staged"; }; then retire "$former"; fi
                    mv -f -- "$staged" "$parent/"
                fi
            }
            restore() { test -n "$outer" || present "$path" || ! present "$former/${path##*/}" || mv -- "$former/${path##*/}" "$parent/"; }
            above() { test ! -d "$parent/" || printf '%s\0' "$parent/"; }
            beside() {
                for folder in "$parent/$batch.new" "$former" "$parent/$batch.gone" "${detail%/*}/$batch.old"; do
                    test ! -d "$folder" || "$@" "$folder"
                done
            }
            trap : HUP INT TERM
            (
                set -e
                each stage "$@"
                each 'beside printf %s\0' "$@" | persist ''
                trap '' HUP INT TERM
                each commit "$@"
                each above "$@" | persist -prune
            )
            status=$?
            trap '' HUP INT TERM
            (set -e; each restore "$@"; each 'beside rm -rf --' "$@")
            test "$?" -eq 0 && exit "$status""#;
        let batch = format!(".{:016x}", RandomState::new().hash_one(()));
        let mut targets = BTreeSet::new();
        let words = placed.into_iter().map(|(path, kind, mode, detail)| {
            let path = with_dot_prefix(&path);
            path.file_name().ok_or_else(|| io::Error::new(ErrorKind::InvalidInput, format!("`{}` names no file or folder", path.display())))?;
            let outer = path.ancestors().filter(|held| targets.contains(*held)).last().unwrap_or(Path::new(""));
            let word = quoted([OsStr::new(kind), path.as_os_str(), outer.as_os_str(), OsStr::new(&format!("{:o}", mode & 0o7777)), detail.as_os_str()])?;
            targets.insert(path);
            Ok::<_, io::Error>(OsString::from_vec(word))
        });
        match words.collect::<io::Result<Vec<_>>>()?.as_slice() {
            [] => Ok(()),
            words => {
                let words = arguments(iter::chain([OsStr::new(&batch)], words.iter().map(OsString::as_os_str)))?;
                let output = self.open(shell(&format!("{FILE_PRIMITIVES}\n{PLACE}"), [words.len().to_string()]), privilege).await?.output(words.as_slice().chain(input)).await?;
                self.require_success(output, || "place files".to_owned()).map(drop)
            }
        }
    }
}

async fn blocking_io<T: Send + 'static>(work: impl FnOnce() -> io::Result<T> + Send + 'static) -> Result<T, MachineError> { Ok(spawn_blocking(work).await.map_err(io::Error::from)??) }

fn with_dot_prefix(path: &Path) -> PathBuf { Path::new(".").join(path).components().collect() }

// --- [SHELL_ARGUMENTS]

fn quoted<'word>(words: impl IntoIterator<Item = &'word OsStr>) -> io::Result<Vec<u8>> {
    try_join(words.into_iter().map(OsStr::as_bytes)).map_err(|refused| io::Error::new(ErrorKind::InvalidInput, refused))
}

fn arguments<'word>(words: impl IntoIterator<Item = &'word OsStr>) -> io::Result<Vec<u8>> { Ok([b"{ set -- ".as_slice(), &quoted(words)?, b"\n}"].concat()) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_filesystem::replacement::{Content, Placement};
