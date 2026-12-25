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
        let work = Box::pin(work);
        async move {
            let locked = async {
                if self.is_own(privilege) {
                    let _guard = Lock::acquire_async(path, Access::Exclusive).await?;
                    Ok(work.await)
                } else {
                    let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
                    let mut holder = self.reconnect().await?.open(shell(HOLD, [parent, path]), privilege).await?;
                    let outcome = match holder.read_u8().await {
                        Ok(0) => tokio::select! {
                            biased;
                            outcome = work => Some(outcome),
                            _ = holder.read_u8() => None,
                        },
                        _ => None,
                    };
                    let released = holder.success(tokio::io::empty()).await;
                    outcome.ok_or_else(|| released.err().unwrap_or_else(|| self.failed(format!("keep the lock at `{}`", path.display()), None)))
                }
            };
            locked.await.map_err(failed).flatten()
        }
    }
}
