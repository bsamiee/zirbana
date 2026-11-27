use core::iter;
use core::time::Duration;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use tokio::time::{self, Instant};
use zirbana_planner::folder::{Own, kept};
use zirbana_planner::supervisor::{self, Act, Change, Status, disabled, exit_timeout, folder, labels};
use zirbana_types::{Os, Scope, Stop};

use super::{Observed, On, command, contents, laid, ran, removed, succeeded};
use crate::{Call, DriverError};

// --- [CONSTANTS] -----------------------------------------------------------------------

const HERE: On<'static> = On::Here(Os::Macos);

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn observed(prefix: &str, held: BTreeMap<PathBuf, Vec<u8>>) -> Result<Observed, DriverError> {
    let mut loaded = BTreeMap::new();
    for scope in [Scope::User, Scope::System] {
        let printed = succeeded(ran(HERE, command(HERE, Scope::User, "launchctl").arg("print").arg(domain(scope).await?), &[]).await?)?;
        for label in labels(&String::from_utf8_lossy(&printed.stdout), prefix) {
            let read = status(scope, &label).await?;
            loaded.insert((label, scope), read);
        }
    }
    Ok(Observed { held, loaded, nofile: None })
}

pub(super) async fn status(scope: Scope, name: &str) -> Result<Status, DriverError> {
    let (_, output) = ran(HERE, command(HERE, scope, "launchctl").args(["list", name]), &[]).await?;
    Ok(supervisor::status(Os::Macos, name, output.status.code().unwrap_or(-1), &String::from_utf8_lossy(&output.stdout))?)
}

pub(super) async fn changed(home: &Path, change: &Change) -> Result<(), DriverError> {
    async fn booted_out(scope: Scope, target: &str, within: Duration) -> Result<(), DriverError> {
        let until = Instant::now() + within;
        loop {
            let (command, output) = ran(HERE, command(HERE, scope, "launchctl").args(["bootout", target]), &[]).await?;
            match (output.status.code(), Instant::now() < until) {
                (Some(3 | 113), _) => return Ok(()),
                (Some(0 | 36), true) => time::sleep(Duration::from_millis(100)).await,
                (Some(0 | 36), false) => return Err(DriverError::Stalled { call: Call::Stop { job: target.to_owned() }, within }),
                (Some(_) | None, _) => return Err(DriverError::Failed { command, output }),
            }
        }
    }
    let Change { name, scope, act, upload: _, ready: _ } = change;
    let (written, removal) = match act {
        Act::Load(files) | Act::Reload(files) | Act::Write(files) => (Some(files), None),
        Act::Remove(paths) => (None, Some(paths)),
        Act::Unchanged => return Ok(()),
    };
    let (domain, plist) = (domain(*scope).await?, OsStr::new("plist"));
    let target = format!("{domain}/{name}");
    let job = iter::chain(written.into_iter().flat_map(BTreeMap::keys), removal.into_iter().flatten()).find(|path| path.extension() == Some(plist));
    let stopping = match act {
        Act::Reload(_) | Act::Remove(_) => {
            let held = contents(HERE, job.map(PathBuf::as_path)).await?;
            Some(held.values().find_map(|bytes| exit_timeout(bytes)).unwrap_or_else(|| Duration::from(Stop::within())) + Duration::from_secs(1))
        }
        Act::Load(_) | Act::Write(_) | Act::Unchanged => None,
    };
    if let Some(paths) = removal {
        removed(HERE, *scope, iter::chain(paths.iter().cloned(), [kept(*scope, home, Own::Uploads { name })])).await?;
    }
    if let Some(within) = stopping {
        booted_out(*scope, &target, within).await?;
    }
    if let Some(files) = written {
        laid(HERE, home, change, files).await?;
    }
    if let (Some(job), Act::Load(_) | Act::Reload(_)) = (job, act) {
        let enabling = job.starts_with(folder(Os::Macos, *scope, home))
            && disabled(&String::from_utf8_lossy(&succeeded(ran(HERE, command(HERE, Scope::User, "launchctl").args(["print-disabled", &domain]), &[]).await?)?.stdout), name);
        if enabling {
            succeeded(ran(HERE, command(HERE, *scope, "launchctl").args(["enable", &target]), &[]).await?)?;
        }
        succeeded(ran(HERE, command(HERE, *scope, "launchctl").args([OsStr::new("bootstrap"), OsStr::new(&domain), job.as_os_str()]), &[]).await?)?;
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
