use core::iter;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{ErrorKind, IsTerminal};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use bytes::Bytes;
use futures::StreamExt;
use futures::stream::BoxStream;
use itertools::Itertools;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio_util::io::ReaderStream;
use zirbana_terminal::process::{CommandOutput, ExitStatus, Process};

use crate::errors::MachineError;
use crate::machine::Machine;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Privilege {
    #[default]
    User,
    Root,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [EXECUTION]

impl Machine {
    #[cfg_attr(not(feature = "ssh"), expect(clippy::unused_async, reason = "The `ssh` feature awaits a connection here"))]
    pub async fn open(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, privilege: Privilege) -> Result<Process<MachineError>, MachineError> {
        let words = command.into_iter().map(|word| word.as_ref().to_owned()).collect::<Vec<_>>();
        let invocation = self.elevation(privilege).iter().map(OsStr::new).chain(words.iter().map(AsRef::as_ref)).collect::<Vec<_>>();
        match self {
            Self::Local => {
                let line = words.iter().map(|word| word.display()).join(" ");
                let failed = {
                    let (host, line) = (self.host().into_owned(), line.clone());
                    move |source| MachineError::Start { host: host.clone(), command: line.clone(), source }
                };
                let (program, arguments) = invocation.split_first().ok_or_else(|| failed(ErrorKind::InvalidInput.into()))?;
                let host = self.host().into_owned();
                Process::spawn(Command::new(program).args(arguments), line, failed, move |source| MachineError::Command { host: host.clone(), source })
            }
            #[cfg(feature = "ssh")]
            Self::Ssh(client) => Ok(client.process(invocation).await?.map_err(MachineError::from)),
        }
    }

    pub async fn run(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, input: &[u8], privilege: Privilege) -> Result<CommandOutput, MachineError> {
        self.open(command, privilege).await?.output(input).await
    }

    pub async fn exec(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, input: &[u8], privilege: Privilege) -> Result<Vec<u8>, MachineError> {
        self.open(command, privilege).await?.success(input).await
    }

    pub async fn stream(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, privilege: Privilege) -> Result<BoxStream<'static, Result<Bytes, MachineError>>, MachineError> {
        let mut process = self.open(command, privilege).await?.fail_on_exit_status();
        process.shutdown().await?;
        Ok(ReaderStream::new(process).map(|bytes| bytes.map_err(MachineError::from)).boxed())
    }

    pub fn require_success(&self, output: CommandOutput, command: impl FnOnce() -> String) -> Result<Vec<u8>, MachineError> {
        output.success(command).map_err(|source| MachineError::Command { host: self.host().into_owned(), source })
    }

    fn elevation(&self, privilege: Privilege) -> &'static [&'static str] {
        match self {
            _ if privilege == Privilege::User => &[],
            Self::Local if rustix::process::geteuid().is_root() => &[],
            Self::Local if std::io::stdin().is_terminal() => &["sudo"],
            Self::Local => &["sudo", "-n"],
            #[cfg(feature = "ssh")]
            Self::Ssh(client) if client.user() == "root" => &[],
            #[cfg(feature = "ssh")]
            Self::Ssh(_) => &["sh", "-c", r#"test "$(id -u)" -eq 0 && exec "$@"; exec sudo -n "$@""#, "sh"],
        }
    }
}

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
            Ok::<_, MachineError>(CommandOutput { status: ExitStatus::Exited(status), stdout: stdout.to_vec(), stderr: stderr.to_vec() })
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
