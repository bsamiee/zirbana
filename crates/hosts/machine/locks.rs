use core::{future::pending, iter, time::Duration};
use std::ffi::OsStr;
use std::io::{self, ErrorKind};
use std::path::Path;

use shlex::bytes::try_join;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, empty, split};
use tokio::sync::{mpsc, oneshot};
use tokio::time::sleep;
use zirbana_filesystem::locks::{Access, LockFile};
use zirbana_terminal::process::{CommandOutput, ExitStatus, line};

use crate::commands::{Shell, shell};
use crate::errors::MachineError;
use crate::machine::{Machine, Transport};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct Request {
    words: Vec<u8>,
    reply: oneshot::Sender<CommandOutput>,
}

#[derive(Debug)]
pub struct ShellSession {
    machine: Machine,
    requests: mpsc::Sender<Request>,
}

impl ShellSession {
    pub async fn exec(&self, command: Shell) -> Result<Vec<u8>, MachineError> {
        let (reply, answer) = oneshot::channel();
        let lost = || io::Error::new(ErrorKind::BrokenPipe, "the shell ended before it answered");
        let words = try_join((&command).into_iter().map(|word| word.as_encoded_bytes())).map_err(|refused| io::Error::new(ErrorKind::InvalidInput, refused))?;
        self.requests.send(Request { words, reply }).await.map_err(|_| lost())?;
        self.machine.require_success(answer.await.map_err(|_| lost())?, || line(&command))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LOCKS]

impl Machine {
    pub fn while_locked<T, E>(&self, path: &Path, work: impl Future<Output = Result<T, E>>, failed: impl FnOnce(MachineError) -> E) -> impl Future<Output = Result<T, E>> {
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
                return match LockFile::new(path).lock_async(Access::Exclusive).await {
                    Ok(_lock) => work.await,
                    Err(refused) => Err(failed(refused.into())),
                };
            }
            let file = Path::new(".").join(path);
            let lock = shell(LOCK).args([file.parent().unwrap_or(&file), &file]);
            self.with_shell(&lock, async move |_| work.await, failed).await
        })
    }
}

// --- [SESSIONS]

impl Machine {
    pub fn with_shell<T, E>(
        &self,
        wrapper: impl IntoIterator<Item: AsRef<OsStr>>,
        work: impl AsyncFnOnce(ShellSession) -> Result<T, E>,
        failed: impl FnOnce(MachineError) -> E,
    ) -> impl Future<Output = Result<T, E>> {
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
        let running = Box::pin(async move {
            let (interval, limit) = self.keepalive().unzip();
            let limit = limit.map_or_default(|limit| limit.as_secs().max(1).to_string());
            let command = iter::chain(wrapper.into_iter().map(|word| word.as_ref().to_owned()), shell(SERVE).args([limit])).collect::<Vec<_>>();
            let (replies, mut signs) = split(self.hold(command).await?);
            let mut replies = BufReader::new(replies);
            let outcome = match replies.read_u8().await {
                Ok(0) => {
                    let (requests, received) = mpsc::channel(1);
                    tokio::select! {
                        biased;
                        () = relay(&mut replies, &mut signs, received, interval) => None,
                        outcome = Box::pin(work(ShellSession { machine: self.clone(), requests })) => Some(outcome),
                    }
                }
                _ => None,
            };
            let ended = replies.into_inner().unsplit(signs).success(empty()).await;
            match outcome.transpose() {
                Err(failure) => Ok(Err(failure)),
                Ok(value) => ended.and_then(|_| value.ok_or_else(|| self.failed("keep a shell until the work in it is done", None))).map(Ok),
            }
        });
        async move { running.await.map_err(failed).flatten() }
    }

    fn keepalive(&self) -> Option<(Duration, Duration)> {
        match &self.transport {
            Transport::Local => None,
            #[cfg(feature = "ssh")]
            Transport::Ssh(client) => {
                let config = client.config();
                config.keepalive.map(|interval| (interval, interval.saturating_mul(config.unanswered.get().saturating_add(2))))
            }
        }
    }
}

async fn relay(replies: &mut (impl AsyncBufRead + Unpin), signs: &mut (impl AsyncWrite + Unpin), mut requests: mpsc::Receiver<Request>, interval: Option<Duration>) {
    loop {
        let sent = tokio::select! {
            biased;
            _ = replies.fill_buf() => break,
            Some(Request { words, reply }) = requests.recv() => exchange(replies, signs, &words).await.map(|output| drop(reply.send(output))),
            () = rest(interval) => send(signs, b".").await,
        };
        if sent.is_err() {
            break;
        }
    }
}

async fn exchange(replies: &mut (impl AsyncBufRead + Unpin), signs: &mut (impl AsyncWrite + Unpin), words: &[u8]) -> io::Result<CommandOutput> {
    send(signs, &[format!("x{}\n", words.len()).as_bytes(), words].concat()).await?;
    let mut field = async || {
        let mut text = Vec::new();
        replies.read_until(0, &mut text).await?;
        text.pop_if(|end| *end == 0).ok_or(ErrorKind::UnexpectedEof)?;
        Ok::<_, io::Error>(text)
    };
    let (stdout, status, stderr) = (field().await?, field().await?, field().await?);
    let status = str::from_utf8(&status).ok().and_then(|status| status.parse().ok()).ok_or(ErrorKind::InvalidData)?;
    Ok(CommandOutput { status: ExitStatus::Exited(status), stdout, stderr })
}

async fn send(signs: &mut (impl AsyncWrite + Unpin), bytes: &[u8]) -> io::Result<()> {
    signs.write_all(bytes).await?;
    signs.flush().await
}

async fn rest(interval: Option<Duration>) {
    match interval {
        Some(interval) => sleep(interval).await,
        None => pending().await,
    }
}
