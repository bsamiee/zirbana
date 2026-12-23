use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;
use std::process::Stdio;

use backon::{BackoffBuilder, ExponentialBuilder};
use tokio::io::{AsyncRead, AsyncReadExt};
use zirbana_filesystem::locks::{Access, Lock};

use crate::commands::{Privilege, local};
use crate::{Machine, MachineError};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Machine {
    pub fn while_locked<T, E>(&self, path: &Path, privilege: Privilege, work: impl Future<Output = Result<T, E>>, failed: impl Fn(MachineError) -> E) -> impl Future<Output = Result<T, E>> {
        const HOLD: &str = r#"
            set -e
            mkdir -p -- "$1"
            case $(uname -s) in
                Darwin) exec /usr/bin/lockf -k -- "$2" sh -c 'printf "\000" && exec cat >/dev/null';;
                *) exec flock -- "$2" sh -c 'printf "\000" && exec cat >/dev/null';;
            esac
        "#;
        let work = Box::pin(work);
        async move {
            let failure = |source: io::Error| failed(source.into());
            let words = || {
                let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
                ["sh", "-c", HOLD, "sh"].map(OsStr::new).into_iter().chain([parent.as_os_str(), path.as_os_str()]).map(OsString::from).collect::<Vec<_>>()
            };
            let (outcome, release) = match self {
                Self::Local if privilege == Privilege::User || rustix::process::geteuid().is_root() => {
                    let mut backoff = ExponentialBuilder::default().without_max_times().build();
                    let _guard = loop {
                        match Lock::try_acquire(path, Access::Exclusive).map_err(failure)? {
                            Some(guard) => break guard,
                            None => tokio::time::sleep(backoff.next().unwrap_or_default()).await,
                        }
                    };
                    return work.await;
                }
                Self::Local => {
                    let words = words();
                    let invocation = self.elevated(&words, privilege);
                    let error = |source| failed(self.unstarted(&words, source));
                    let mut child = local(&invocation).map_err(error)?.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(error)?;
                    let mut stdout = child.stdout.take().ok_or_else(|| error(io::ErrorKind::BrokenPipe.into()))?;
                    let outcome = held(path, &mut stdout, work).await;
                    let release = child.wait_with_output().await.map_err(MachineError::from).and_then(|output| {
                        output.status.success().ok_or_else(|| MachineError::Ended {
                            host: self.host().into_owned(),
                            command: format!("lock {}", path.display()),
                            status: output.status,
                            stderr: String::from_utf8_lossy_owned(output.stderr),
                        })
                    });
                    (outcome, release)
                }
                #[cfg(feature = "ssh")]
                Self::Ssh(client) => {
                    let connected = client.reconnect().await.map_err(|source| failed(source.into()))?;
                    let mut process = connected.process(self.elevated(&words(), privilege)).await.map_err(|source| failed(source.into()))?.fail_on_exit_status();
                    let outcome = held(path, &mut process, work).await;
                    (outcome, process.wait_success().await.map_err(MachineError::from))
                }
            };
            match (outcome, release) {
                (Ok(Err(source)), _) => Err(source),
                (Ok(Ok(value)), Ok(())) => Ok(value),
                (_, Err(source)) => Err(failed(source)),
                (Err(source), Ok(())) => Err(failure(source)),
            }
        }
    }
}

async fn held<T>(path: &Path, output: &mut (impl AsyncRead + Unpin), work: impl Future<Output = T>) -> io::Result<T> {
    let ended = || io::Error::new(io::ErrorKind::BrokenPipe, format!("the lock at {} closed", path.display()));
    (output.read_u8().await? == 0).ok_or_else(ended)?;
    let mut unexpected = [0];
    tokio::select! {
        biased;
        lost = output.read(&mut unexpected) => Err(lost.err().unwrap_or_else(ended)),
        outcome = work => Ok(outcome),
    }
}
