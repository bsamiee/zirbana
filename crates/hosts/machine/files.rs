use core::iter;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use tokio::io::AsyncRead;
use zirbana_filesystem::Download;
use zirbana_terminal::process::{CommandOutput, ExitStatus};

use crate::commands::Privilege;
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
    pub entry: Option<Entry>,
    pub mode: u32,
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
                                printf '%s' "${target%.}" | base64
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

    pub async fn digest(&self, path: &Path, privilege: Privilege) -> Result<Option<[u8; 32]>, MachineError> { Ok(self.digests([path], false, privilege).await?.remove(path)) }

    pub async fn executable_digest(&self, path: &Path, privilege: Privilege) -> Result<Option<[u8; 32]>, MachineError> { Ok(self.digests([path], true, privilege).await?.remove(path)) }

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
            decoded.map(|()| (path.to_owned(), digest)).map_err(|source| self.malformed(format!("SHA-256 digest of {}", path.display()), Some(Box::new(source))))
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
        let script = format!("{ABSENT}\n{script}");
        let command = || ["sh", "-c", &script, "sh"].map(OsStr::new).into_iter().chain(arguments.iter().map(AsRef::as_ref));
        let denied = || io::Error::new(io::ErrorKind::PermissionDenied, format!("`{}` refused to {operation}", self.host())).into();
        match (self.run(command(), &[], Privilege::User).await?, privilege) {
            (CommandOutput { status: DENIED, .. }, Privilege::Root) => self.exec(command(), &[], privilege).await,
            (CommandOutput { status: DENIED, .. }, Privilege::User) => Err(denied()),
            (output, _) => self.require_success(output, || operation.to_owned()),
        }
    }
}

// --- [WRITING]

const SHA256: &str = "sha256() { if command -v sha256sum >/dev/null 2>&1; then sha256sum; else shasum -a 256; fi; }";

impl Machine {
    pub async fn write(&self, path: &Path, bytes: &[u8], mode: u32, privilege: Privilege) -> Result<(), MachineError> { self.put([Self::streamed(path, bytes.len(), mode)], bytes, privilege).await }

    pub async fn upload(&self, source: &Path, path: &Path, mode: u32, privilege: Privilege) -> Result<(), MachineError> {
        match self {
            Self::Local => self.put([["copy".into(), path.into(), octal(mode), std::path::absolute(source)?.into()]], tokio::io::empty(), privilege).await,
            #[cfg(feature = "ssh")]
            Self::Ssh(_) => {
                let file = fs_err::tokio::File::open(source).await?;
                let length = usize::try_from(file.metadata().await?.len()).map_err(io::Error::other)?;
                self.put([Self::streamed(path, length, mode)], file, privilege).await
            }
        }
    }

    pub async fn install(&self, download: &Download<'_>, path: &Path, privilege: Privilege) -> Result<(), MachineError> {
        let source = format!("{} {}", hex::encode(download.sha256), download.url);
        self.put([["fetch".into(), path.into(), octal(0o755), source.into()]], tokio::io::empty(), privilege).await
    }

    pub async fn link(&self, target: &Path, path: &Path, privilege: Privilege) -> Result<(), MachineError> {
        self.put([["link".into(), path.into(), OsString::new(), target.into()]], tokio::io::empty(), privilege).await
    }

    pub async fn remove(&self, paths: impl IntoIterator<Item: AsRef<Path>>, privilege: Privilege) -> Result<(), MachineError> {
        self.put(paths.into_iter().map(|path| Self::removed(path.as_ref())), tokio::io::empty(), privilege).await
    }

    pub async fn place(&self, placements: impl IntoIterator<Item = &Placement>, privilege: Privilege) -> Result<(), MachineError> {
        let mut lines = String::new();
        let placed = placements.into_iter().map(|Placement { path, entry, mode }| match entry {
            None => Self::removed(path),
            Some(Entry::Link(target)) => ["link".into(), path.into(), OsString::new(), target.into()],
            Some(Entry::File(bytes)) => {
                STANDARD.encode_string(bytes, &mut lines);
                lines.push('\n');
                ["line".into(), path.into(), octal(*mode), OsString::new()]
            }
        });
        let placed = placed.collect::<Vec<_>>();
        self.put(placed, lines.as_bytes(), privilege).await
    }

    fn streamed(path: &Path, length: usize, mode: u32) -> [OsString; 4] { ["stream".into(), path.into(), octal(mode), length.to_string().into()] }

    fn removed(path: &Path) -> [OsString; 4] { ["absent".into(), path.into(), OsString::new(), OsString::new()] }

    async fn put(&self, placed: impl IntoIterator<Item = [OsString; 4]>, input: impl AsyncRead, privilege: Privilege) -> Result<(), MachineError> {
        const PUT: &str = r#"
            set -e
            system=$(uname -s)
            persist() { case $system in Linux) sync "$1";; *) sync;; esac; }
            staged=
            trap 'rm -f -- "$staged"' EXIT
            trap 'exit 1' HUP INT TERM
            while test $# -gt 0; do
                kind=$1 target=$2 mode=$3 detail=$4
                shift 4
                case $target in /*) ;; *) target=./$target;; esac
                case ${target##*/} in ''|.|..) printf '%s: not a file path\n' "$target" >&2; exit 1;; esac
                if test "$kind" = absent; then rm -rf -- "$target"; continue; fi
                if test "$kind" = fetch && test -x "$target" && test ! -L "$target"; then
                    case $(sha256 < "$target") in "${detail%% *}"*) continue;; esac
                fi
                parent=${target%/*}
                parent=${parent:-/}
                mkdir -p -- "$parent"
                staged=$(mktemp "$parent/.${target##*/}.XXXXXX")
                case $kind in
                    line) IFS= read -r encoded; printf '%s' "$encoded" | base64 -d > "$staged";;
                    stream)
                        cat > "$staged"
                        received=$(wc -c < "$staged")
                        test "$received" -eq "$detail" || { printf 'received %s of %s bytes\n' "$received" "$detail" >&2; exit 1; };;
                    copy) cp -- "$detail" "$staged";;
                    fetch)
                        curl --fail --silent --show-error --location --output "$staged" -- "${detail#* }"
                        found=$(sha256 < "$staged")
                        test "${found%% *}" = "${detail%% *}" || { printf '%s has SHA-256 %s, expected %s\n' "${detail#* }" "${found%% *}" "${detail%% *}" >&2; exit 1; };;
                    link) rm -f -- "$staged"; ln -s -- "$detail" "$staged";;
                esac
                test "$kind" = link || { chmod "$mode" "$staged"; persist "$staged"; }
                case $system in Linux) mv -fT -- "$staged" "$target";; *) mv -fh -- "$staged" "$target";; esac
                staged=
                persist "$parent"
            done"#;
        let placed = placed.into_iter().flatten().collect::<Vec<_>>();
        if placed.is_empty() {
            return Ok(());
        }
        let script = format!("{SHA256}\n{PUT}");
        let command = ["sh", "-c", &script, "sh"].map(OsString::from).into_iter().chain(placed);
        self.open(command, privilege).await?.success(input).await.map(drop)
    }
}

fn octal(mode: u32) -> OsString { format!("{:o}", mode & 0o7777).into() }
