use core::iter;
use std::collections::BTreeMap;
use std::path::PathBuf;

use zirbana_document::{Os, Start};
use zirbana_plan::{EngineHome, Own, Subfolder, digest, kept};

use crate::daemon::{Change, File, Kind, State, decided, filed, folder, own, text};
use crate::{SupervisorError, launchd, systemd};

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
