use core::fmt::Display;
use core::iter;
use core::net::{IpAddr, SocketAddr};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind, IsTerminal};
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

use base64::{Engine, engine::general_purpose::STANDARD};
use futures::{StreamExt, stream, stream::BoxStream};
use itertools::Itertools;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, empty};
use tokio::process::Command;
use zirbana_terminal::process::{CommandError, CommandOutput, ExitStatus, Process, line};

use crate::errors::MachineError;
use crate::machine::{Machine, Privilege};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, derive_more::IntoIterator)]
pub struct Shell(#[into_iterator(owned, ref)] Vec<OsString>);

impl Shell {
    pub fn args(self, arguments: impl IntoIterator<Item: AsRef<OsStr>>) -> Self { Self(iter::chain(self.0, arguments.into_iter().map(|argument| argument.as_ref().to_owned())).collect()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn shell(script: &str) -> Shell {
    let script = format!("export LC_ALL=C PATH=\"${{PATH:+$PATH:}}/usr/sbin:/sbin\"\n{script}");
    Shell(["sh", "-c", &script, "sh"].map(OsString::from).into())
}

pub(crate) fn quoted(words: impl IntoIterator<Item: AsRef<OsStr>>) -> io::Result<Vec<u8>> {
    let words = words.into_iter().collect::<Vec<_>>();
    shlex::bytes::try_join(words.iter().map(|word| word.as_ref().as_encoded_bytes())).map_err(|refused| io::Error::new(ErrorKind::InvalidInput, refused))
}

pub fn detached(script: &str) -> Shell {
    const DETACHED: &str = r#"
        folder=$(mktemp -d) && exec 3<&0 4>"$folder/out" 5>"$folder/err" 6<"$folder/out" 7<"$folder/err" && rm -r -- "$folder" || exit
        run() { "$@" <&3 >&4 2>&5 3<&- 4>&- 5>&- 6<&- 7<&- & }
        if command -v setsid >/dev/null; then run setsid sh -c "$@"; else set -m; run sh -c "$@"; fi
        wait "$!"
        status=$?
        cat <&6
        cat <&7 >&2
        exit "$status""#;
    shell(DETACHED).args([script, "sh"])
}

// --- [EXECUTION]

impl Machine {
    pub async fn open(&self, command: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<Process<MachineError>, MachineError> {
        let (name, invocation) = self.invocation(command);
        match &self.connection {
            Some(connection) => connection.open(name, invocation).await,
            None => self.spawn(name, invocation).await,
        }
    }

    pub async fn hold(&self, command: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<Process<MachineError>, MachineError> {
        let (name, invocation) = self.invocation(command);
        match &self.connection {
            Some(connection) => connection.hold(name, invocation).await,
            None => self.spawn(name, invocation).await,
        }
    }

    pub async fn run(&self, command: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<CommandOutput, MachineError> { self.open(command).await?.output(empty()).await }

    pub async fn exec(&self, command: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<Vec<u8>, MachineError> { self.open(command).await?.success(empty()).await }

    pub async fn text(&self, command: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<String, MachineError> { self.exec(command).await.map(String::from_utf8_lossy_owned) }

    pub async fn json<T: DeserializeOwned>(&self, subject: &str, command: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<T, MachineError> { self.decode(subject, &self.exec(command).await?) }

    pub async fn lines(&self, command: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<BoxStream<'static, Result<Vec<u8>, MachineError>>, MachineError> {
        let mut process = self.hold(command).await?;
        drop(process.shutdown().await);
        Ok(stream::try_unfold(BufReader::new(process).split(b'\n'), async |mut lines| Ok(lines.next_segment().await?.map(|line| (line, lines)))).boxed())
    }

    fn invocation(&self, command: impl IntoIterator<Item: AsRef<OsStr>>) -> (String, Vec<OsString>) {
        const ELEVATED: &str = r#"
            test "$(id -u)" -eq 0 && exec "$@"
            trap 'trap "" TERM; sudo -n sh -c "kill -TERM 0"' TERM
            exec 3<&0 </dev/null
            sudo -n "$@" <&3 3<&- &
            exec 3<&-
            wait "$!""#;
        let command = command.into_iter().map(|word| word.as_ref().to_owned()).collect::<Vec<_>>();
        let elevation: &[&str] = match self.privilege {
            Privilege::User => &[],
            Privilege::Root if self.is_local() => &["sudo", "-n"],
            Privilege::Root => &["sh", "-c", ELEVATED, "sh"],
        };
        (line(&command), elevation.iter().map(OsString::from).chain(command).collect())
    }

    async fn spawn(&self, name: String, invocation: Vec<OsString>) -> Result<Process<MachineError>, MachineError> {
        let machine = self.clone();
        let failed = move |source: io::Error| match source.downcast::<CommandError>() {
            Ok(source) => MachineError::Command { host: machine.host().into_owned(), source: CommandError { command: name.clone(), ..source } },
            Err(source) => machine.failed(format!("run `{name}`"), Some(source.into())),
        };
        if self.privilege == Privilege::Root && io::stdin().is_terminal() {
            let _authenticated = Command::new("sudo").arg("-v").status().await.map_err(&failed)?;
        }
        let [program, arguments @ ..] = invocation.as_slice() else { return Err(failed(ErrorKind::InvalidInput.into())) };
        let mut command = Command::new(program);
        command.args(arguments);
        Ok(Process::<io::Error>::spawn(command).map_err(&failed)?.map_err(failed))
    }

    pub fn require_success(&self, output: CommandOutput, command: impl Display) -> Result<Vec<u8>, MachineError> {
        output.success(command).map_err(|source| MachineError::Command { host: self.host().into_owned(), source })
    }
}

// --- [ENVIRONMENT]

impl Machine {
    pub async fn user(&self) -> Result<String, MachineError> { Ok(self.text(["id", "-un"]).await?.trim_ascii().to_owned()) }

    pub async fn home(&self) -> Result<PathBuf, MachineError> {
        let home = PathBuf::from(OsString::from_vec(self.exec(shell(r#"printf '%s' "$HOME""#)).await?));
        home.is_absolute().then_some(home).ok_or_else(|| self.malformed("absolute home folder", None))
    }

    pub async fn ssh_connection(&self) -> Result<Option<(SocketAddr, SocketAddr)>, MachineError> {
        let connection = self.with_privilege(Privilege::User).exec(shell(r#"printf '%s' "$SSH_CONNECTION""#)).await?;
        let read = || {
            let [source, source_port, target, target_port] = str::from_utf8(&connection).ok()?.split_ascii_whitespace().next_chunk().ok()?;
            let socket = |address: &str, port: &str| Some(SocketAddr::new(address.parse::<IpAddr>().ok()?.to_canonical(), port.parse().ok()?));
            Some((socket(source, source_port)?, socket(target, target_port)?))
        };
        match connection.as_slice() {
            [] if self.is_local() => Ok(None),
            _ => read().map(Some).ok_or_else(|| self.malformed("SSH connection addresses", None)),
        }
    }

    pub async fn find_programs(&self, folders: &OsStr, programs: impl IntoIterator<Item: AsRef<str>>) -> Result<BTreeMap<String, PathBuf>, MachineError> {
        const SEARCH: &str = r#"
            by=$1 folders=$2:
            shift 2
            runs() { test -x "$1" || { test "$by" = root && test -n "$(find -L "$1" -prune \( -perm -100 -o -perm -010 -o -perm -001 \) 2>/dev/null)"; }; }
            for program do
                remaining=$folders path=
                while test -n "$remaining" && test -z "$path"; do
                    folder=${remaining%%:*}
                    remaining=${remaining#*:}
                    case $folder in /*) ;; *) folder=$PWD/$folder;; esac
                    path=$folder/$program
                    test -f "$path" && runs "$path" || path=
                done
                printf '%s\0' "$path"
            done"#;
        let names = programs.into_iter().map(|name| name.as_ref().to_owned()).collect::<Vec<_>>();
        let by = match self.privilege {
            Privilege::User => "login",
            Privilege::Root => "root",
        };
        let searcher = if self.is_local() { &Self::LOCAL } else { self };
        let paths = searcher.records::<1>("program search", shell(SEARCH).args([OsStr::new(by), folders]).args(&names)).await?;
        Ok(iter::zip(names, paths).filter(|(_, [path])| !path.is_empty()).map(|(name, [path])| (name, OsString::from_vec(path).into())).collect())
    }
}

// --- [REPLIES]

impl Machine {
    pub async fn batch<const N: usize>(&self, commands: [&str; N]) -> Result<[CommandOutput; N], MachineError> {
        const BATCH: &str = r#"
            run() {
                failure=$(eval "$1" 2>&1 >&4 4>&-)
                printf '\0%s\0%s' "$failure" "$?"
            }
            each() {
                test "$#" -gt 0 || return 0
                run "$1" 4>&1 3<&- </dev/null | { base64; printf '\0'; } | {
                    shift
                    each "$@" | { cat <&3; exec cat; }
                } 3<&0
            }
            each "$@""#;
        let malformed = |source| self.malformed("command batch", source);
        let records: [[Vec<u8>; 1]; N] = self.records::<1>("command batch", shell(BATCH).args(commands)).await?.try_into().map_err(|_| malformed(None))?;
        records.try_map(|[encoded]| {
            let output = decode_base64(&encoded).map_err(|source| malformed(Some(source.into())))?;
            let [status, stderr, stdout] = output.rsplitn(3, |&byte| byte == 0).collect_array().ok_or_else(|| malformed(None))?;
            let status = str::from_utf8(status).ok().and_then(|status| status.parse().ok()).ok_or_else(|| malformed(None))?;
            Ok(CommandOutput { status: ExitStatus::Exited(status), stdout: stdout.to_vec(), stderr: stderr.to_vec() })
        })
    }

    pub fn decode<T: DeserializeOwned>(&self, subject: &str, bytes: &[u8]) -> Result<T, MachineError> {
        let mut reader = serde_json::Deserializer::from_slice(bytes);
        let decoded = serde_path_to_error::deserialize(&mut reader).map_err(|source| self.malformed(subject, Some(source.into())))?;
        reader.end().map_err(|source| self.malformed(subject, Some(source.into())))?;
        Ok(decoded)
    }

    pub async fn records<const N: usize>(&self, subject: &str, command: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<Vec<[Vec<u8>; N]>, MachineError> {
        let reply = self.exec(command).await?;
        Ok(self.split_records(subject, &reply)?.into_iter().map(|record| record.map(<[u8]>::to_vec)).collect())
    }

    pub async fn record<const N: usize>(&self, subject: &str, command: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<[Vec<u8>; N], MachineError> {
        let [record]: [[Vec<u8>; N]; 1] = self.records::<N>(subject, command).await?.try_into().map_err(|_| self.malformed(subject, None))?;
        Ok(record)
    }

    pub fn split_records<'reply, const N: usize>(&self, subject: &str, reply: &'reply [u8]) -> Result<Vec<[&'reply [u8]; N]>, MachineError> {
        let fields = match reply {
            [] => Vec::new(),
            [fields @ .., 0] => fields.split(|&byte| byte == 0).collect(),
            _ => return Err(self.malformed(subject, None)),
        };
        match fields.as_chunks() {
            (records, []) => Ok(records.to_vec()),
            _ => Err(self.malformed(subject, None)),
        }
    }
}

pub(crate) fn decode_base64(encoded: &[u8]) -> Result<Vec<u8>, base64::DecodeError> { STANDARD.decode(encoded.iter().copied().filter(|byte| !byte.is_ascii_whitespace()).collect::<Vec<_>>()) }
