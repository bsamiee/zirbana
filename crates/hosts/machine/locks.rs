use std::ffi::OsStr;
use std::io;
use std::path::Path;

use tokio::io::{AsyncRead, AsyncReadExt};
use zirbana_filesystem::locks::{Access, Lock};

use crate::commands::Privilege;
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
            if matches!(self, Self::Local) && (privilege == Privilege::User || rustix::process::geteuid().is_root()) {
                let _guard = Lock::acquire_async(path, Access::Exclusive).await.map_err(|source| failed(source.into()))?;
                return work.await;
            }
            let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
            let command = ["sh", "-c", HOLD, "sh"].map(OsStr::new).into_iter().chain([parent.as_os_str(), path.as_os_str()]);
            let mut holder = self.reconnect().await.map_err(&failed)?.open(command, privilege).await.map_err(&failed)?;
            let outcome = held(path, &mut holder, work).await;
            match (outcome, holder.success(tokio::io::empty()).await) {
                (Ok(Err(source)), _) => Err(source),
                (Ok(Ok(value)), Ok(_)) => Ok(value),
                (_, Err(source)) => Err(failed(source)),
                (Err(source), Ok(_)) => Err(failed(source.into())),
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
