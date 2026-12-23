use core::iter;
use core::pin::Pin;
use core::task::{Poll, ready};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, IsTerminal};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::process::Stdio;

use bytes::Bytes;
use futures::future::{FusedFuture, OptionFuture};
use futures::stream::BoxStream;
use futures::{FutureExt, Stream, StreamExt, future, stream};
use itertools::Itertools;
use tokio::io::AsyncRead;
use tokio::process::Command;
use tokio_util::io::ReaderStream;

use crate::errors::MachineError;
use crate::machine::Machine;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Privilege {
    #[default]
    User,
    Root,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub status: u32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [EXECUTION]

impl Machine {
    pub async fn run(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, input: &[u8], privilege: Privilege) -> Result<CommandOutput, MachineError> { self.feed(command, input, privilege).await }

    pub(crate) async fn feed(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, mut input: impl AsyncRead + Unpin, privilege: Privilege) -> Result<CommandOutput, MachineError> {
        let words = owned(command);
        let invocation = self.elevated(&words, privilege);
        match self {
            Self::Local => {
                let failed = |source| self.unstarted(&words, source);
                let mut child = local(&invocation).map_err(failed)?.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(failed)?;
                let feeding = OptionFuture::from(child.stdin.take().map(async |mut pipe| tokio::io::copy(&mut input, &mut pipe).await));
                let (fed, output) = future::join(feeding, child.wait_with_output()).await;
                let output = output.map_err(failed)?;
                fed.transpose().map(drop).or_else(|source| (source.kind() == io::ErrorKind::BrokenPipe).ok_or(source)).map_err(failed)?;
                match output.status.code() {
                    Some(code) => Ok(CommandOutput { status: code.cast_unsigned(), stdout: output.stdout, stderr: output.stderr }),
                    None => Err(MachineError::Ended { host: self.host().into_owned(), command: describe(&words), status: output.status, stderr: String::from_utf8_lossy_owned(output.stderr) }),
                }
            }
            #[cfg(feature = "ssh")]
            Self::Ssh(client) => {
                let zirbana_ssh::commands::CommandOutput { stdout, stderr, status } = client.run(&invocation, input).await?;
                Ok(CommandOutput { status, stdout, stderr })
            }
        }
    }

    pub async fn exec(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, input: &[u8], privilege: Privilege) -> Result<Vec<u8>, MachineError> {
        let words = owned(command);
        let output = self.run(&words, input, privilege).await?;
        self.require_success(output, || describe(&words)).map(|answered| answered.stdout)
    }

    #[cfg_attr(not(feature = "ssh"), expect(clippy::unused_async, reason = "The `ssh` feature awaits a connection here"))]
    pub async fn stream(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, privilege: Privilege) -> Result<BoxStream<'static, Result<Bytes, MachineError>>, MachineError> {
        let words = owned(command);
        let invocation = self.elevated(&words, privilege);
        match self {
            Self::Local => {
                let failed = |source| self.unstarted(&words, source);
                let mut child = local(&invocation).map_err(failed)?.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(failed)?;
                let mut reading = ReaderStream::new(child.stdout.take().ok_or_else(|| failed(io::ErrorKind::BrokenPipe.into()))?);
                let (host, line) = (self.host().into_owned(), describe(&words));
                let ended = async move {
                    match child.wait_with_output().await {
                        Ok(output) if output.status.success() => Ok(()),
                        Ok(output) => Err(MachineError::Ended { host, command: line, status: output.status, stderr: String::from_utf8_lossy_owned(output.stderr) }),
                        Err(source) => Err(MachineError::Start { host, command: line, source }),
                    }
                };
                let mut ended = Box::pin(ended.fuse());
                let mut failure = None;
                Ok(stream::poll_fn(move |cx| {
                    if let Poll::Ready(result) = ended.as_mut().poll(cx) {
                        failure = result.err();
                    }
                    match ready!(Pin::new(&mut reading).poll_next(cx)) {
                        Some(bytes) => Poll::Ready(Some(bytes.map_err(MachineError::from))),
                        None if ended.is_terminated() => Poll::Ready(failure.take().map(Err)),
                        None => Poll::Pending,
                    }
                })
                .boxed())
            }
            #[cfg(feature = "ssh")]
            Self::Ssh(client) => {
                let process = client.process(&invocation).await?.without_input().fail_on_exit_status();
                Ok(ReaderStream::new(process).map(|bytes| bytes.map_err(MachineError::from)).boxed())
            }
        }
    }

    pub fn require_success(&self, output: CommandOutput, command: impl FnOnce() -> String) -> Result<CommandOutput, MachineError> {
        match output.status {
            0 => Ok(output),
            status => Err(MachineError::Exited { host: self.host().into_owned(), command: command(), status, stderr: String::from_utf8_lossy_owned(output.stderr) }),
        }
    }

    pub(super) fn elevated(&self, words: &[OsString], privilege: Privilege) -> Vec<OsString> {
        #[cfg(feature = "ssh")]
        const SUDO: [&str; 4] = ["sh", "-c", r#"test "$(id -u)" -eq 0 && exec "$@"; exec sudo -n "$@""#, "sh"];
        let prefix: &[&str] = match self {
            _ if privilege == Privilege::User => &[],
            Self::Local if rustix::process::geteuid().is_root() => &[],
            Self::Local if io::stdin().is_terminal() => &["sudo"],
            Self::Local => &["sudo", "-n"],
            #[cfg(feature = "ssh")]
            Self::Ssh(client) if client.user() == "root" => &[],
            #[cfg(feature = "ssh")]
            Self::Ssh(_) => &SUDO,
        };
        prefix.iter().map(OsString::from).chain(words.iter().cloned()).collect()
    }

    pub(super) fn unstarted(&self, words: &[OsString], source: io::Error) -> MachineError { MachineError::Start { host: self.host().into_owned(), command: describe(words), source } }
}

pub(super) fn local(invocation: &[OsString]) -> io::Result<Command> {
    let (program, arguments) = invocation.split_first().ok_or(io::ErrorKind::InvalidInput)?;
    let mut command = Command::new(program);
    command.args(arguments).kill_on_drop(true);
    Ok(command)
}

fn owned(command: impl IntoIterator<Item: AsRef<OsStr>>) -> Vec<OsString> { command.into_iter().map(|word| word.as_ref().to_owned()).collect() }

fn describe(words: &[OsString]) -> String { words.iter().map(|word| word.display()).join(" ") }

// --- [DISCOVERY]

impl Machine {
    pub async fn find_programs(&self, folders: &OsStr, programs: impl IntoIterator<Item: AsRef<str>>, privilege: Privilege) -> Result<BTreeMap<String, PathBuf>, MachineError> {
        const SEARCH: &str = r#"
            by=$1 folders=$2; shift 2
            runs() {
                case $by in
                    root) test -n "$(find "$1" -prune \( -perm -100 -o -perm -010 -o -perm -001 \) 2>/dev/null)";;
                    *) test -x "$1";;
                esac
            }
            for program do
                remaining=$folders
                while :; do
                    folder=${remaining%%:*}
                    candidate=${folder:-.}/$program
                    if test -f "$candidate" && runs "$candidate"; then
                        case $candidate in /*) ;; *) candidate=$PWD/$candidate;; esac
                        printf '%s\0%s\0' "$program" "$candidate"
                        break
                    fi
                    case $remaining in *:*) remaining=${remaining#*:};; *) break;; esac
                done
            done"#;
        let names = programs.into_iter().map(|name| OsString::from(name.as_ref())).collect::<Vec<_>>();
        if names.is_empty() {
            return Ok(BTreeMap::new());
        }
        let (by, privilege) = match (self, privilege) {
            (Self::Local, Privilege::Root) => ("root", Privilege::User),
            _ => ("login", privilege),
        };
        let command = ["sh", "-c", SEARCH, "sh", by].map(OsString::from).into_iter().chain([folders.to_owned()]).chain(names);
        let answer = self.exec(command, &[], privilege).await?;
        let invalid = || self.malformed("program search", None);
        let mut fields = answer.split_inclusive(|&byte| byte == 0).map(|field| field.strip_suffix(&[0]).ok_or_else(invalid));
        iter::from_fn(|| {
            fields.next().map(|name| {
                let name = str::from_utf8(name?).map_err(|source| self.malformed("program search", Some(Box::new(source))))?;
                Ok((name.to_owned(), PathBuf::from(OsStr::from_bytes(fields.next().ok_or_else(invalid)??))))
            })
        })
        .collect()
    }
}

// --- [BATCHES]

impl Machine {
    pub async fn batch<const N: usize>(&self, commands: [&str; N], arguments: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<[CommandOutput; N], MachineError> {
        const SCRIPT: &str = r#"
            export LC_ALL=C PATH="/usr/sbin:/sbin${PATH:+:$PATH}"
            exec 3>&1
            probe() {
                errors=$(
                    {
                        output=$(sh -c -- "$@" 3>&-; status=$?; printf .; exit "$status")
                        status=$?
                        printf '%s\0%s\0' "$status" "${output%.}" >&3
                    } 2>&1
                    printf .
                )
                printf '%s\0' "${errors%.}"
            }
        "#;
        let malformed = || self.malformed("command batch", None);
        if N == 0 {
            return core::array::try_from_fn(|_| Err(malformed()));
        }
        let invocations = (1..=N).map(|index| format!(r#"run "${{{index}}}" "$@""#)).join("\n");
        let script = format!(
            r#"{SCRIPT}
            run() {{
                command=$1
                shift {shift}
                probe "$command" sh "$@"
            }}
            {invocations}
        "#,
            shift = N + 1
        );
        let arguments = arguments.into_iter().map(|argument| argument.as_ref().to_owned());
        let command = ["sh", "-c", &script, "sh"].into_iter().chain(commands).map(OsString::from).chain(arguments);
        let reply = self.exec(command, &[], Privilege::User).await?;
        let mut fields = reply.strip_suffix(&[0]).ok_or_else(malformed)?.split(|&byte| byte == 0);
        let outputs = core::array::try_from_fn(|_| {
            let [status, stdout, stderr] = fields.next_chunk().map_err(|_| malformed())?;
            let status = str::from_utf8(status).ok().and_then(|text| text.parse().ok()).ok_or_else(malformed)?;
            Ok::<_, MachineError>(CommandOutput { status, stdout: stdout.to_vec(), stderr: stderr.to_vec() })
        })?;
        fields.next().is_none().then_some(outputs).ok_or_else(malformed)
    }

    pub fn decode<T: serde::de::DeserializeOwned>(&self, subject: &str, bytes: &[u8]) -> Result<T, MachineError> {
        let mut reader = serde_json::Deserializer::from_slice(bytes);
        let decoded = serde_path_to_error::deserialize(&mut reader).map_err(|source| self.malformed(subject, Some(Box::new(source))))?;
        reader.end().map_err(|source| self.malformed(subject, Some(Box::new(source))))?;
        Ok(decoded)
    }
}
