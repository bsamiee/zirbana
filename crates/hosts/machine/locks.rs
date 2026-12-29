use std::path::Path;

use tokio::io::AsyncReadExt;
use zirbana_filesystem::locks::{Access, Lock};

use crate::commands::{Privilege, shell};
use crate::{Machine, MachineError};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Machine {
    pub fn while_locked<T, E>(&self, path: &Path, privilege: Privilege, work: impl Future<Output = Result<T, E>>, failed: impl FnOnce(MachineError) -> E) -> impl Future<Output = Result<T, E>> {
        const HOLD: &str = r#"
            mkdir -p -- "$1" || exit
            case $(uname -s) in Darwin) lock='/usr/bin/lockf -k';; *) lock=flock;; esac
            exec $lock -- "$2" sh -c 'printf "\000" && exec cat >/dev/null'"#;
        let locked = Box::pin(async move {
            let work = Box::pin(work);
            if self.has_local_privilege(privilege) {
                let _guard = Lock::acquire_async(path, Access::Exclusive).await?;
                Ok(work.await)
            } else {
                let file = Path::new(".").join(path);
                let mut holder = self.reconnect().await?.open(shell(HOLD, [file.parent().unwrap_or(&file), &file]), privilege).await?;
                let outcome = match holder.read_u8().await {
                    Ok(0) => tokio::select! {
                        biased;
                        _ = holder.read_u8() => None,
                        outcome = work => Some(outcome),
                    },
                    _ => None,
                };
                let released = holder.success(tokio::io::empty()).await;
                match outcome.transpose() {
                    Err(error) => Ok(Err(error)),
                    Ok(value) => released.and_then(|_| value.ok_or_else(|| self.failed(format!("keep the lock at `{}`", path.display()), None))).map(Ok),
                }
            }
        });
        async move { locked.await.map_err(failed).flatten() }
    }
}
