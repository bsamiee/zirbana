use core::{iter, time::Duration};
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::path::Path;

use futures::future::OptionFuture;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, Split, empty};
use tokio::sync::{mpsc, oneshot};
use tokio::time::sleep;
use zirbana_filesystem::locks::{Access, LockFile};
use zirbana_terminal::process::{CommandOutput, ExitStatus, line};

use crate::commands::{Shell, quoted, shell};
use crate::errors::MachineError;
use crate::machine::Machine;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct ShellSession {
    machine: Machine,
    requests: mpsc::Sender<Request>,
}

impl ShellSession {
    pub async fn exec(&self, command: Shell) -> Result<Vec<u8>, MachineError> {
        let (reply, answer) = oneshot::channel();
        let lost = || io::Error::new(ErrorKind::BrokenPipe, "the shell ended before it answered");
        let words = quoted(&command)?;
        self.requests.send(Request { words, reply }).await.map_err(|_| lost())?;
        self.machine.require_success(answer.await.map_err(|_| lost())?, line(&command))
    }
}

#[derive(Debug)]
struct Request {
    words: Vec<u8>,
    reply: oneshot::Sender<CommandOutput>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LOCKS]

impl Machine {
    pub fn while_locked<T, E>(&self, path: impl AsRef<Path>, work: impl Future<Output = Result<T, E>>) -> impl Future<Output = Result<Result<T, E>, MachineError>> {
        const LOCK: &str = r#"
            folder=$1 file=$2
            shift 2
            mkdir -p -- "$folder" || exit
            case $(uname -s) in Darwin) exec /usr/bin/lockf -k -- "$file" "$@";; esac
            until test "$file" -ef /dev/fd/9; do
                exec 9<>"$file"
                flock 9 || exit
            done
            exec "$@""#;
        Box::pin(async move {
            if self.is_this_process() {
                let _lock = LockFile::new(path.as_ref()).lock_async(Access::Exclusive).await?;
                return Ok(work.await);
            }
            let file = Path::new(".").join(path);
            let lock = shell(LOCK).args([file.parent().unwrap_or(&file), &file]);
            self.with_shell(&lock, async move |_| work.await).await
        })
    }
}

// --- [SESSIONS]

impl Machine {
    pub fn with_shell<T, E>(&self, wrapper: impl IntoIterator<Item: AsRef<OsStr>>, work: impl AsyncFnOnce(ShellSession) -> Result<T, E>) -> impl Future<Output = Result<Result<T, E>, MachineError>> {
        const SERVE: &str = r#"
            LC_ALL=C
            limit=
            test -z "$1" || ! command -v timeout >/dev/null || limit="timeout $1"
            answer() {
                { failure=$({ eval "set -- $1" && script=$3 && shift 4 && eval "$script"; } 2>&1 >&3 3>&- </dev/null); } 3>&1
                printf '\0%s\0%s\0' "$?" "$failure"
            }
            printf '\0'
            while sign=$($limit dd bs=1 count=1 2>/dev/null) || { echo "heard nothing for $1 seconds" >&2; exit 1; }; test -n "$sign"; do
                test "$sign" = . || { read -r size && words=$(dd bs="$size" count=1 iflag=fullblock status=none) && test "${#words}" -eq "$size" && answer "$words"; } || exit
            done"#;
        Box::pin(async move {
            let (interval, limit) = self.connection().keepalive().unzip();
            let limit = limit.map_or_default(|limit| limit.as_secs().max(1).to_string());
            let command = iter::chain(wrapper.into_iter().map(|word| word.as_ref().to_owned()), shell(SERVE).args([limit])).collect::<Vec<_>>();
            let mut process = self.hold(command).await?;
            let mut fields = BufReader::new(&mut process.stdout).split(0);
            let outcome = match fields.next_segment().await {
                Ok(Some(greeting)) if greeting.is_empty() => {
                    let (requests, received) = mpsc::channel(1);
                    tokio::select! {
                        biased;
                        _ = relay(&mut fields, &mut process.stdin, received, interval) => None,
                        outcome = Box::pin(work(ShellSession { machine: self.clone(), requests })) => Some(outcome),
                    }
                }
                _ => None,
            };
            let ended = process.success(empty()).await;
            match outcome.transpose() {
                Err(failure) => Ok(Err(failure)),
                Ok(value) => ended.and_then(|_| value.ok_or_else(|| self.failed("keep a shell until the work in it is done", None))).map(Ok),
            }
        })
    }
}

async fn relay(fields: &mut Split<BufReader<impl AsyncRead + Unpin>>, signs: &mut (impl AsyncWrite + Unpin), mut requests: mpsc::Receiver<Request>, interval: Option<Duration>) -> io::Result<!> {
    loop {
        let request = tokio::select! {
            biased;
            _ = fields.next_segment() => return Err(ErrorKind::BrokenPipe.into()),
            Some(request) = requests.recv() => Some(request),
            Some(()) = OptionFuture::from(interval.map(sleep)) => None,
        };
        let sign = request.as_ref().map_or_else(|| b".".to_vec(), |Request { words, .. }| [format!("x{}\n", words.len()).as_bytes(), words.as_slice()].concat());
        signs.write_all(&sign).await?;
        signs.flush().await?;
        if let Some(Request { reply, .. }) = request {
            let mut field = async || fields.next_segment().await?.ok_or_else(|| io::Error::from(ErrorKind::UnexpectedEof));
            let (stdout, status, stderr) = (field().await?, field().await?, field().await?);
            let status = str::from_utf8(&status).ok().and_then(|status| status.parse().ok()).ok_or(ErrorKind::InvalidData)?;
            drop(reply.send(CommandOutput { status: ExitStatus::Exited(status), stdout, stderr }));
        }
    }
}
