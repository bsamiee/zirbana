use core::iter;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{ErrorKind, IsTerminal};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use futures::stream::BoxStream;
use futures::{StreamExt, stream};
use itertools::Itertools;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use zirbana_terminal::process::{CommandError, CommandOutput, ExitStatus, Process, line};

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

pub fn shell(script: &str, arguments: impl IntoIterator<Item: AsRef<OsStr>>) -> Vec<OsString> {
    let words = ["sh", "-c", &format!("export LC_ALL=C PATH=\"${{PATH:+$PATH:}}/usr/sbin:/sbin\"\n{script}"), "sh"].map(OsString::from);
    words.into_iter().chain(arguments.into_iter().map(|argument| argument.as_ref().to_owned())).collect()
}

// --- [EXECUTION]

impl Machine {
    pub async fn open(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, privilege: Privilege) -> Result<Process<MachineError>, MachineError> {
        let words = command.into_iter().map(|word| word.as_ref().to_owned()).collect::<Vec<_>>();
        let invocation = self.elevation(privilege).iter().map(OsStr::new).chain(words.iter().map(AsRef::as_ref)).collect::<Vec<_>>();
        let named = line(&words);
        match self {
            Self::Local => {
                let (machine, operation) = (self.clone(), format!("run `{named}`"));
                let failed = move |source: std::io::Error| match source.downcast::<CommandError>() {
                    Ok(source) => MachineError::Command { host: machine.host().into_owned(), source },
                    Err(source) => machine.failed(&*operation, Some(source.into())),
                };
                if !self.is_own(privilege) && std::io::stdin().is_terminal() {
                    let _authenticated = Command::new("sudo").arg("-v").status().await.map_err(&failed)?;
                }
                let (program, arguments) = invocation.split_first().ok_or_else(|| failed(ErrorKind::InvalidInput.into()))?;
                Ok(Process::spawn(Command::new(program).args(arguments)).map_err(&failed)?.map_err(failed))
            }
            #[cfg(feature = "ssh")]
            Self::Ssh(client) => Ok(client.process(invocation).await?.map_err(move |failure| match failure.into() {
                MachineError::Command { host, source } => MachineError::Command { host, source: CommandError { command: named.clone(), ..source } },
                failure => failure,
            })),
        }
    }

    pub async fn hold(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, privilege: Privilege) -> Result<Process<MachineError>, MachineError> {
        match self {
            Self::Local => self.open(command, privilege).await,
            #[cfg(feature = "ssh")]
            Self::Ssh(client) => {
                let command = self.elevation(privilege).iter().map(OsString::from).chain(command.into_iter().map(|word| word.as_ref().to_owned()));
                Ok(client.hold(command).await?.map_err(MachineError::from))
            }
        }
    }

    pub async fn run(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, input: &[u8], privilege: Privilege) -> Result<CommandOutput, MachineError> {
        self.open(command, privilege).await?.output(input).await
    }

    pub async fn exec(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, input: &[u8], privilege: Privilege) -> Result<Vec<u8>, MachineError> {
        self.open(command, privilege).await?.success(input).await
    }

    pub async fn lines(&self, command: impl IntoIterator<Item: AsRef<OsStr>>, privilege: Privilege) -> Result<BoxStream<'static, Result<Vec<u8>, MachineError>>, MachineError> {
        let mut process = self.hold(command, privilege).await?.fail_on_exit_status();
        drop(process.shutdown().await);
        Ok(stream::try_unfold(BufReader::new(process).split(b'\n'), async |mut lines| Ok(lines.next_segment().await?.map(|line| (line, lines)))).boxed())
    }

    pub fn require_success(&self, output: CommandOutput, command: impl FnOnce() -> String) -> Result<Vec<u8>, MachineError> {
        output.success(command).map_err(|source| MachineError::Command { host: self.host().into_owned(), source })
    }

    pub(crate) fn is_own(&self, privilege: Privilege) -> bool { matches!(self, Self::Local) && (privilege == Privilege::User || rustix::process::geteuid().is_root()) }

    fn elevation(&self, privilege: Privilege) -> &'static [&'static str] {
        #[cfg(feature = "ssh")]
        const ELEVATED: &str = r#"
            test "$(id -u)" -eq 0 && exec "$@"
            trap 'trap "" TERM; sudo -n sh -c "kill -TERM 0"' TERM
            exec 3<&0 </dev/null
            sudo -n "$@" <&3 3<&- &
            exec 3<&-
            wait "$!""#;
        match self {
            _ if privilege == Privilege::User || self.is_own(privilege) => &[],
            Self::Local => &["sudo", "-n"],
            #[cfg(feature = "ssh")]
            Self::Ssh(client) if client.user() == "root" => &[],
            #[cfg(feature = "ssh")]
            Self::Ssh(_) => &["sh", "-c", ELEVATED, "sh"],
        }
    }
}

// --- [DISCOVERY]

impl Machine {
    pub async fn find_programs(&self, folders: &OsStr, programs: impl IntoIterator<Item: AsRef<str>>, privilege: Privilege) -> Result<BTreeMap<String, PathBuf>, MachineError> {
        const SEARCH: &str = r#"
            by=$1 folders=$2:
            shift 2
            runs() { test -x "$1" || { test "$by" = root && test -n "$(find -L "$1" -prune \( -perm -100 -o -perm -010 -o -perm -001 \) 2>/dev/null)"; }; }
            for program do
                remaining=$folders found=
                while test -n "$remaining" && test -z "$found"; do
                    folder=${remaining%%:*}
                    remaining=${remaining#*:}
                    case $folder in /*) ;; *) folder=$PWD/$folder;; esac
                    found=$folder/$program
                    test -f "$found" && runs "$found" || found=
                done
                printf '%s\0' "$found"
            done"#;
        let names = programs.into_iter().map(|name| name.as_ref().to_owned()).collect::<Vec<_>>();
        let (by, privilege) = match (self, privilege) {
            (Self::Local, Privilege::Root) => ("root", Privilege::User),
            _ => ("login", privilege),
        };
        let words = iter::chain([OsStr::new(by), folders], names.iter().map(OsStr::new));
        let answer = self.exec(shell(SEARCH, words), &[], privilege).await?;
        let found = iter::zip(names, self.records::<1>("program search", &answer)?).filter(|(_, [path])| !path.is_empty());
        Ok(found.map(|(name, [path])| (name, PathBuf::from(OsStr::from_bytes(path)))).collect())
    }
}

// --- [REPLIES]

impl Machine {
    pub async fn batch<const N: usize>(&self, commands: [&str; N], arguments: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<[CommandOutput; N], MachineError> {
        const SIDE_BY_SIDE: &str = r#"
            run() {
                command=$2
                shift "$(($1 + 1))"
                failure=$(eval "$command" 2>&1 >&4 4>&-)
                printf '\0%s\0%s' "$failure" "$?"
            }
            each() {
                test "$1" -gt 0 || return 0
                run "$@" 4>&1 3<&- </dev/null | { base64; printf '\0'; } | {
                    left=$(($1 - 1))
                    shift 2
                    each "$left" "$@" | { cat <&3; exec cat; }
                } 3<&0
            }
            each "$@""#;
        let malformed = |source| self.malformed("command batch", source);
        let words = iter::chain(iter::once(N.to_string()).chain(commands.map(str::to_owned)).map(OsString::from), arguments.into_iter().map(|argument| argument.as_ref().to_owned()));
        let reply = self.exec(shell(SIDE_BY_SIDE, words), &[], Privilege::User).await?;
        let outputs = self.records::<1>("command batch", &reply)?.into_iter().map(|[encoded]| {
            let output = decoded(encoded).map_err(|source| malformed(Some(source.into())))?;
            let [status, stderr, stdout] = output.rsplitn(3, |&byte| byte == 0).collect_array().ok_or_else(|| malformed(None))?;
            let status = str::from_utf8(status).ok().and_then(|status| status.parse().ok()).ok_or_else(|| malformed(None))?;
            Ok(CommandOutput { status: ExitStatus::Exited(status), stdout: stdout.to_vec(), stderr: stderr.to_vec() })
        });
        outputs.collect::<Result<Vec<_>, MachineError>>()?.try_into().map_err(|_| malformed(None))
    }

    pub fn decode<T: serde::de::DeserializeOwned>(&self, subject: &str, bytes: &[u8]) -> Result<T, MachineError> {
        let mut reader = serde_json::Deserializer::from_slice(bytes);
        let decoded = serde_path_to_error::deserialize(&mut reader).map_err(|source| self.malformed(subject, Some(source.into())))?;
        reader.end().map_err(|source| self.malformed(subject, Some(source.into())))?;
        Ok(decoded)
    }

    pub(crate) fn records<'reply, const N: usize>(&self, subject: &str, reply: &'reply [u8]) -> Result<Vec<[&'reply [u8]; N]>, MachineError> {
        let fields = match reply {
            [] => Vec::new(),
            [held @ .., 0] => held.split(|&byte| byte == 0).collect(),
            _ => return Err(self.malformed(subject, None)),
        };
        match fields.as_chunks() {
            (records, []) => Ok(records.to_vec()),
            _ => Err(self.malformed(subject, None)),
        }
    }
}

pub(crate) fn decoded(encoded: &[u8]) -> Result<Vec<u8>, base64::DecodeError> { STANDARD.decode(encoded.iter().copied().filter(|byte| !byte.is_ascii_whitespace()).collect::<Vec<_>>()) }
