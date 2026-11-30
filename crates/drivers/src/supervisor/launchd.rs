use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use futures::{StreamExt as _, future, stream};
use nonempty_collections::NEVec;
use tokio::time::{self, Instant};
use validated::Validated;
use zirbana_document::{Os, Scope};
use zirbana_plan::{EngineHome, Own, kept};
use zirbana_planner::supervisor::{self, Act, Change, Kind, Shown, disabled, folder, labels};

use super::{On, command, laid, ran, removed, succeeded};
use crate::{Call, DriverError};

// --- [CONSTANTS] -----------------------------------------------------------------------

const HERE: On<'static> = On::Here(Os::Macos);

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn observed(prefix: &str, bound: NonZero<usize>) -> Result<BTreeMap<(String, Scope), Shown>, NEVec<DriverError>> {
    let listed = async |scope: Scope| -> Result<Vec<(String, Scope)>, DriverError> {
        let printed = succeeded(HERE, ran(HERE, command(HERE, Scope::User, "launchctl").arg("print").arg(domain(scope).await?), &[]).await?)?;
        Ok(labels(&String::from_utf8_lossy(&printed.stdout), prefix).into_iter().map(|label| (label, scope)).collect())
    };
    let (user, system) = future::join(listed(Scope::User), listed(Scope::System)).await;
    let jobs = Validated::from(user).map2(Validated::from(system), iter::chain).ok()?;
    let read = stream::iter(jobs).map(async |(label, scope)| shown(scope, &label).await.map(|answer| ((label, scope), answer)));
    read.buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().collect::<Validated<BTreeMap<_, _>, _>>().ok()
}

pub(super) async fn shown(scope: Scope, name: &str) -> Result<Shown, DriverError> {
    let (_, answer) = ran(HERE, command(HERE, scope, "launchctl").args(["list", name]), &[]).await?;
    Ok(supervisor::shown(Os::Macos, name, answer.status, &String::from_utf8_lossy(&answer.stdout))?)
}

pub(super) async fn changed(home: &Path, change: &Change) -> Result<(), DriverError> {
    async fn booted_out(scope: Scope, target: &str, within: Duration) -> Result<(), DriverError> {
        let until = Instant::now() + within;
        loop {
            let (command, answer) = ran(HERE, command(HERE, scope, "launchctl").args(["bootout", target]), &[]).await?;
            match (answer.status, Instant::now() < until) {
                (3 | 113, _) => return Ok(()),
                (0 | 36, true) => time::sleep(Duration::from_millis(100)).await,
                (0 | 36, false) => return Err(DriverError::Stalled { call: Call::Stop { job: target.to_owned() }, within }),
                (_, _) => return succeeded(HERE, (command, answer)).map(drop),
            }
        }
    }
    let Change { name, scope, act, upload: _, ready: _ } = change;
    let (written, removal, stopping) = match act {
        Act::Load(files) | Act::Write(files) => (Some(files), None, None),
        Act::Reload { files, within } => (Some(files), None, Some(*within)),
        Act::Remove { paths, within } => (None, Some(paths), Some(*within)),
        Act::Unchanged => return Ok(()),
    };
    let domain = domain(*scope).await?;
    let target = format!("{domain}/{name}");
    let listed = written.into_iter().flatten().filter(|(_, file)| matches!(file.kind, Kind::List)).map(|(path, _)| path);
    let job = iter::chain(listed, removal.into_iter().flatten().filter(|path| matches!(Kind::of(path), Some(Kind::List)))).next();
    if let Some(paths) = removal {
        removed(HERE, *scope, iter::chain(paths.iter().cloned(), [kept(EngineHome::new(*scope, home), Own::Uploads { name })])).await?;
    }
    if let Some(within) = stopping {
        booted_out(*scope, &target, within).await?;
    }
    if let Some(files) = written {
        laid(HERE, home, change, files).await?;
    }
    if let (Some(job), Act::Load(_) | Act::Reload { files: _, within: _ }) = (job, act) {
        let enabling = job.starts_with(folder(Os::Macos, EngineHome::new(*scope, home)))
            && disabled(&String::from_utf8_lossy(&succeeded(HERE, ran(HERE, command(HERE, Scope::User, "launchctl").args(["print-disabled", &domain]), &[]).await?)?.stdout), name);
        if enabling {
            succeeded(HERE, ran(HERE, command(HERE, *scope, "launchctl").args(["enable", &target]), &[]).await?)?;
        }
        let bootstrap = [OsStr::new("bootstrap"), OsStr::new(&domain), job.as_os_str()];
        succeeded(HERE, ran(HERE, command(HERE, *scope, "launchctl").args(bootstrap), &[]).await?)?;
    }
    Ok(())
}

async fn domain(scope: Scope) -> Result<String, DriverError> {
    match scope {
        Scope::System => Ok("system".to_owned()),
        Scope::User => {
            let uid = rustix::process::getuid().as_raw();
            let console = fs_err::tokio::metadata("/dev/console").await?.uid();
            Ok(format!("{}/{uid}", if console == uid { "gui" } else { "user" }))
        }
    }
}
