use core::iter;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use tokio::io::AsyncRead;
use tokio::task::spawn_blocking;
use zirbana_filesystem::{Download, replacement};
use zirbana_terminal::process::{CommandOutput, ExitStatus};

use crate::commands::{Privilege, shell};
use crate::errors::MachineError;
use crate::machine::Machine;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    File(Vec<u8>),
    Link(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub path: PathBuf,
    pub content: Content,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Content {
    Absent,
    File { bytes: Vec<u8>, mode: u32 },
    Link(PathBuf),
    Copy(PathBuf),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [READING]

impl Machine {
    pub async fn read(&self, path: &Path, privilege: Privilege) -> Result<Option<Vec<u8>>, MachineError> { Ok(self.read_all([path], privilege).await?.remove(path)) }

    pub async fn read_all(&self, paths: impl IntoIterator<Item = &Path>, privilege: Privilege) -> Result<BTreeMap<PathBuf, Vec<u8>>, MachineError> {
        const FILES: &str = r#"for path do absent "$path" || emit "$path"; done"#;
        let entries = self.entries(FILES, paths.into_iter().map(OsString::from).collect(), privilege).await?.into_iter();
        Ok(entries.filter_map(|(path, entry)| if let Entry::File(bytes) = entry { Some((path, bytes)) } else { None }).collect())
    }

    pub async fn read_folders(&self, folders: impl IntoIterator<Item = &Path>, prefix: &str, privilege: Privilege) -> Result<BTreeMap<PathBuf, Entry>, MachineError> {
        const FOLDERS: &str = r#"
            prefix=$1
            shift
            for folder do
                absent "$folder" && continue
                test -r "$folder" && test -x "$folder" || exit 77
                for path in "$folder"/* "$folder"/.[!.]* "$folder"/..?*; do
                    case ${path##*/} in
                        "$prefix"*)
                            if test -L "$path"; then
                                target=$(readlink -- "$path" && printf .)
                                printf '%s\0link\0' "$path"
                                printf '%s' "${target%??}" | base64
                                printf '\0'
                            elif test -f "$path"; then
                                emit "$path"
                            fi;;
                    esac
                done
            done"#;
        self.entries(FOLDERS, iter::chain([prefix.into()], folders.into_iter().map(OsString::from)).collect(), privilege).await
    }

    async fn entries(&self, selection: &str, arguments: Vec<OsString>, privilege: Privilege) -> Result<BTreeMap<PathBuf, Entry>, MachineError> {
        const EMIT: &str = r#"
            emit() {
                test -r "$1" || exit 77
                printf '%s\0file\0' "$1"
                base64 < "$1"
                printf '\0'
            }"#;
        if arguments.is_empty() {
            return Ok(BTreeMap::new());
        }
        let reply = self.inspect(&format!("{EMIT}\n{selection}"), &arguments, "read files", privilege).await?;
        let entries = self.records("file listing", &reply)?.into_iter().map(|[path, kind, encoded]| {
            let path = PathBuf::from(OsStr::from_bytes(path));
            let contents = STANDARD.decode(encoded.iter().copied().filter(|byte| !byte.is_ascii_whitespace()).collect::<Vec<_>>());
            let contents = contents.map_err(|source| self.malformed(format!("contents of {}", path.display()), Some(source.into())))?;
            Ok((path, if kind == b"link" { Entry::Link(PathBuf::from(OsString::from_vec(contents))) } else { Entry::File(contents) }))
        });
        entries.collect()
    }

    pub async fn digests(&self, paths: impl IntoIterator<Item = &Path>, executable: bool, privilege: Privilege) -> Result<BTreeMap<PathBuf, [u8; 32]>, MachineError> {
        const DIGESTS: &str = r#"
            executable=$1
            shift
            for path do
                if absent "$path"; then echo; continue; fi
                if test "$executable" = true && ! { test -f "$path" && test ! -L "$path" && test -x "$path"; }; then echo; continue; fi
                test -r "$path" || exit 77
                sha256 < "$path"
            done"#;
        let paths = paths.into_iter().collect::<Vec<_>>();
        if paths.is_empty() {
            return Ok(BTreeMap::new());
        }
        let arguments = iter::chain([if executable { "true" } else { "false" }.into()], paths.iter().map(OsString::from)).collect::<Vec<_>>();
        let printed = self.inspect(&format!("{SHA256}\n{DIGESTS}"), &arguments, "digest files", privilege).await?;
        let read = |(path, line): (&Path, &[u8])| {
            let mut digest = [0; 32];
            let decoded = hex::decode_to_slice(line.get(..64).unwrap_or(line), &mut digest);
            decoded.map(|()| (path.to_owned(), digest)).map_err(|source| self.malformed(format!("SHA-256 digest of {}", path.display()), Some(source.into())))
        };
        iter::zip(paths, printed.split(|&byte| byte == b'\n')).filter(|(_, line)| !line.is_empty()).map(read).collect()
    }

    async fn inspect(&self, script: &str, arguments: &[OsString], operation: &str, privilege: Privilege) -> Result<Vec<u8>, MachineError> {
        const DENIED: ExitStatus = ExitStatus::Exited(77);
        const ABSENT: &str = r#"
            set -e
            absent() {
                test ! -e "$1" || return 1
                case $1 in /*) above=$1;; *) above=$PWD/$1;; esac
                while above=${above%/*}; ! test -d "${above:-/}"; do :; done
                test -x "${above:-/}" || exit 77
            }"#;
        let command = shell(&format!("{ABSENT}\n{script}"), arguments);
        let denied = || io::Error::new(io::ErrorKind::PermissionDenied, format!("`{}` refused to {operation}", self.host())).into();
        match (self.run(&command, &[], Privilege::User).await?, privilege) {
            (CommandOutput { status: DENIED, .. }, Privilege::Root) => self.exec(&command, &[], privilege).await,
            (CommandOutput { status: DENIED, .. }, Privilege::User) => Err(denied()),
            (output, _) => self.require_success(output, || operation.to_owned()),
        }
    }
}

// --- [WRITING]

const SHA256: &str = "sha256() { if command -v sha256sum >/dev/null 2>&1; then sha256sum; else shasum -a 256; fi; }";

impl Machine {
    pub async fn write(&self, path: &Path, bytes: &[u8], mode: u32, privilege: Privilege) -> Result<(), MachineError> {
        if self.is_own(privilege) {
            return self.place(vec![Placement { path: path.to_owned(), content: Content::File { bytes: bytes.to_vec(), mode } }], privilege).await;
        }
        self.put([["stream".into(), path.into(), octal(mode), bytes.len().to_string().into()]], bytes, privilege).await
    }

    pub async fn upload(&self, source: &Path, path: &Path, mode: u32, privilege: Privilege) -> Result<(), MachineError> {
        let file = fs_err::tokio::File::open(source).await?;
        if self.is_own(privilege) {
            let file = file.into_std().await;
            return self.placed(path.to_owned(), move |path| replacement::create(path, mode, file)).await;
        }
        let length = file.metadata().await?.len().to_string();
        self.put([["stream".into(), path.into(), octal(mode), length.into()]], file, privilege).await
    }

    pub async fn install(&self, download: &Download<'_>, path: &Path, privilege: Privilege) -> Result<(), MachineError> {
        let source = format!("{} {}", hex::encode(download.sha256), download.url);
        self.put([["fetch".into(), path.into(), octal(0o755), source.into()]], tokio::io::empty(), privilege).await
    }

    pub async fn link(&self, target: &Path, path: &Path, privilege: Privilege) -> Result<(), MachineError> {
        self.place(vec![Placement { path: path.to_owned(), content: Content::Link(target.to_owned()) }], privilege).await
    }

    pub async fn remove(&self, path: &Path, privilege: Privilege) -> Result<(), MachineError> { self.place(vec![Placement { path: path.to_owned(), content: Content::Absent }], privilege).await }

    pub async fn place(&self, placements: Vec<Placement>, privilege: Privilege) -> Result<(), MachineError> {
        if self.is_own(privilege) {
            for Placement { path, content } in placements {
                let placing = move |at: &Path| match content {
                    Content::Absent => replacement::remove(at),
                    Content::File { bytes, mode } => replacement::create(at, mode, bytes.as_slice()),
                    Content::Link(target) => replacement::link(&target, at),
                    Content::Copy(source) => replacement::copy(&source, at),
                };
                self.placed(path, placing).await?;
            }
            return Ok(());
        }
        let mut lines = String::new();
        let placed = placements.into_iter().map(|Placement { path, content }| match content {
            Content::Absent => ["absent".into(), path.into(), OsString::new(), OsString::new()],
            Content::File { bytes, mode } => {
                STANDARD.encode_string(bytes, &mut lines);
                lines.push('\n');
                ["line".into(), path.into(), octal(mode), OsString::new()]
            }
            Content::Link(target) => ["link".into(), path.into(), OsString::new(), target.into()],
            Content::Copy(source) => ["copy".into(), path.into(), OsString::new(), source.into()],
        });
        let placed = placed.collect::<Vec<_>>();
        self.put(placed, lines.as_bytes(), privilege).await
    }

    async fn placed(&self, path: PathBuf, placing: impl FnOnce(&Path) -> io::Result<()> + Send + 'static) -> Result<(), MachineError> {
        let operation = format!("place `{}`", path.display());
        let placing = spawn_blocking(move || placing(&path)).await.map_err(io::Error::from).flatten();
        placing.map_err(|source| self.failed(operation, Some(source.into())))
    }

    async fn put(&self, placed: impl IntoIterator<Item = [OsString; 4]>, input: impl AsyncRead, privilege: Privilege) -> Result<(), MachineError> {
        const PUT: &str = r#"
            system=$(uname -s)
            token=$(mktemp -u XXXXXXXXXX)
            persist() { case $system in Linux) sync "$1";; esac; }
            flush() { case $system in Linux) ;; *) sync;; esac; }
            each() {
                step=$1
                shift
                while test $# -gt 0; do
                    kind=$1 target=$2 mode=$3 detail=$4
                    shift 4
                    case $target in /*) ;; *) target=./$target;; esac
                    case ${target##*/} in ''|.|..) printf '%s: not a file path\n' "$target" >&2; exit 1;; esac
                    parent=${target%/*}
                    parent=${parent:-/}
                    staged=$parent/.${target##*/}.$token
                    "$step"
                done
            }
            stage() {
                case $kind in
                    absent) return;;
                    copy)
                        rm -rf -- "$target"
                        test -e "$detail" || test -L "$detail" || return 0
                        mkdir -p -- "$parent"
                        cp -al -- "$detail" "$target" 2>/dev/null || {
                            rm -rf -- "$target"
                            cp -a -- "$detail" "$target"
                            case $system in Linux) sync -f "$parent";; esac
                        }
                        persist "$parent"
                        return;;
                    fetch)
                        if test -x "$target" && test ! -L "$target"; then
                            case $(sha256 < "$target") in "${detail%% *}"*) return;; esac
                        fi;;
                esac
                mkdir -p -- "$parent"
                if test "$kind" = link; then ln -s -- "$detail" "$staged"; return; fi
                (umask 077; set -C; : > "$staged")
                case $kind in
                    line) IFS= read -r encoded; printf '%s' "$encoded" | base64 -d > "$staged";;
                    stream)
                        cat > "$staged"
                        received=$(wc -c < "$staged")
                        test "$received" -eq "$detail" || { printf 'received %s of %s bytes\n' "$received" "$detail" >&2; exit 1; };;
                    fetch)
                        curl --fail --silent --show-error --location --output "$staged" -- "${detail#* }"
                        found=$(sha256 < "$staged")
                        test "${found%% *}" = "${detail%% *}" || { printf '%s has SHA-256 %s, expected %s\n' "${detail#* }" "${found%% *}" "${detail%% *}" >&2; exit 1; };;
                esac
                chmod "$mode" "$staged"
                persist "$staged"
            }
            commit() {
                if test "$kind" = absent; then rm -rf -- "$target"
                elif test -e "$staged" || test -L "$staged"; then
                    case $system in Linux) mv -fT -- "$staged" "$target";; *) mv -fh -- "$staged" "$target";; esac
                else return 0; fi
                test ! -d "$parent" || persist "$parent"
            }
            discard() { rm -f -- "$staged"; }
            trap : HUP INT TERM
            (set -e; each stage "$@"; flush; each commit "$@"; flush)
            status=$?
            each discard "$@" 2>/dev/null
            exit "$status""#;
        let placed = placed.into_iter().flatten().collect::<Vec<_>>();
        if placed.is_empty() {
            return Ok(());
        }
        self.open(shell(&format!("{SHA256}\n{PUT}"), placed), privilege).await?.success(input).await.map(drop)
    }
}

fn octal(mode: u32) -> OsString { format!("{:o}", mode & 0o7777).into() }
