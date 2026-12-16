use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::env;
use std::path::{Path, PathBuf};

use futures::{StreamExt as _, TryStreamExt as _, stream};
use zirbana_document::{Daemon, Keep, Os, Restart, SYSTEM, Scope, Start};
use zirbana_plan::{EngineHome, Own, Subfolder, digest, kept};

use crate::control::{contents, digested, timed};
use crate::daemon::{Change, File, Kind, State, decided, filed, folder, own, text};
use crate::{Endpoint, SupervisorError, launchd, systemd};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub struct Install {
    pub version: String,
    pub differs: bool,
    pub timer: Change,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn housekeeping(home: EngineHome<'_>) -> String { own(&format!("tend.{}", digest(&kept(home, Own::Folder)))) }

pub fn timer(os: Os, home: EngineHome<'_>) -> Result<BTreeMap<PathBuf, File>, SupervisorError> {
    let name = housekeeping(home);
    let swept = match home {
        EngineHome::User(home) => vec!["--home".to_owned(), text(home.to_owned())?],
        EngineHome::System => vec!["--system".to_owned()],
    };
    let copy = text(kept(home, Own::Engine { version: env!("CARGO_PKG_VERSION") }))?;
    let tended = iter::chain([copy.as_str(), "tend"], swept.iter().map(String::as_str));
    Ok(match os {
        Os::Macos => {
            let job = filed(os, home, &name, Start::Login);
            let log = text(kept(home, Own::Log { name: &name }))?;
            let removed = [text(job.clone())?, log.clone(), text(kept(home, Own::In(Subfolder::Logs)))?, text(kept(home, Own::Folder))?];
            BTreeMap::from([(job, File { kind: Kind::List, bytes: launchd::timer(&name, home.scope(), &removed, tended, &log) })])
        }
        Os::Linux => systemd::timer(&folder(os, home), &name, home.scope(), tended)?,
    })
}

#[must_use]
pub fn installed(home: EngineHome<'_>, differs: bool, files: BTreeMap<PathBuf, File>, held: &BTreeMap<PathBuf, Vec<u8>>, state: Option<State>) -> Install {
    let start = match home {
        EngineHome::User(_) => Start::Login,
        EngineHome::System => Start::Boot,
    };
    let act = decided(start, state, false, files, held);
    let timer = Change { name: housekeeping(home), scope: home.scope(), act, upload: None, ready: None };
    Install { version: env!("CARGO_PKG_VERSION").to_owned(), differs, timer }
}

pub async fn install(home: &Path, daemons: &[Daemon<Keep<Start, Restart, NonZero<u16>>, Scope>]) -> Result<Vec<Install>, SupervisorError> {
    let (here, running) = (Endpoint::Here(SYSTEM), env::current_exe()?);
    let system = daemons.iter().any(|daemon| matches!(daemon.scope, Scope::System)).then_some(Scope::System);
    let planned = stream::iter(iter::chain([Scope::User], system)).then(async |scope| {
        let home = EngineHome::new(scope, home);
        let copy = kept(home, Own::Engine { version: env!("CARGO_PKG_VERSION") });
        let differs = digested(here, &running).await? != digested(here, &copy).await?;
        let files = timer(SYSTEM, home)?;
        let held = contents(here, files.keys().map(PathBuf::as_path)).await?;
        let state = timed(here, scope, &housekeeping(home)).await?;
        Ok::<_, SupervisorError>(installed(home, differs, files, &held, state))
    });
    planned.try_collect().await
}
