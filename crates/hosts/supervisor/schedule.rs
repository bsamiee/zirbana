use core::fmt;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use jiff::civil::Time;
use nonempty_collections::NEVec;
use zirbana_document::host::{Os, Scope};
use zirbana_document::local::CommandLine;
use zirbana_document::measure::Duration;
use zirbana_document::process::Start;
use zirbana_plan::folder::{EngineHome, Own, kept};

use crate::endpoint::{contents, os};
use crate::jobs::{Act, Change, File, JobKey, Kind, State, decided, folder, job_path, status, text};
use crate::endpoint::Endpoint;
use crate::error::SupervisorError;
use crate::{launchd, systemd};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Schedule<'job> {
    Daily(&'job NEVec<Time>),
    Interval(Duration),
}

#[derive(Debug)]
pub struct ScheduledJob<'job> {
    pub job: JobKey,
    pub schedule: Schedule<'job>,
    pub command: &'job CommandLine,
    pub cwd: Option<&'job Path>,
}

impl ScheduledJob<'_> {
    pub fn files(&self, platform: Os, home: &Path) -> Result<BTreeMap<PathBuf, File>, SupervisorError> {
        let Self { job: JobKey { name, scope }, schedule, command, cwd } = self;
        let scoped = EngineHome::new(*scope, home);
        let cwd = cwd.map(|path| text(path.to_owned())).transpose()?;
        match platform {
            Os::Macos => {
                let job = job_path(platform, scoped, name, startup(*scope));
                let log = text(kept(scoped, Own::Log { name }))?;
                let bytes = launchd::scheduled(name, *scope, command, cwd.as_deref(), &log, *schedule)?;
                Ok(BTreeMap::from([(job, File { kind: Kind::List, bytes })]))
            }
            Os::Linux => {
                let timings = fmt::from_fn(|out| match schedule {
                    Schedule::Daily(times) => times.iter().copied().sorted_unstable().dedup().try_for_each(|time| writeln!(out, "OnCalendar=*-*-* {time}")),
                    Schedule::Interval(every) => {
                        let micros = std::time::Duration::from(*every).as_nanos().div_ceil(1_000);
                        writeln!(out, "OnActiveSec={micros}us\nOnUnitActiveSec={micros}us")
                    }
                });
                systemd::scheduled(&folder(platform, scoped), name, command, cwd.as_deref(), timings)
            }
        }
    }

    pub async fn plan(&self, on: Endpoint<'_>, home: &Path) -> Result<Change, SupervisorError> {
        let files = self.files(os(on), home)?;
        let (held, state) = evidence(on, &self.job, &files).await?;
        Ok(transition(self.job.clone(), files, &held, state))
    }

    pub async fn remove(on: Endpoint<'_>, home: &Path, job: JobKey) -> Result<(), SupervisorError> {
        let JobKey { name, scope } = &job;
        let platform = os(on);
        let scoped = EngineHome::new(*scope, home);
        let paths = match platform {
            Os::Macos => [job_path(platform, scoped, name, startup(*scope))].into(),
            Os::Linux => systemd::timer_paths(&folder(platform, scoped), name).collect(),
        };
        let change = Change { job, act: Act::Remove(paths), upload: None, ready: None };
        change.apply(on, home).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) const fn startup(scope: Scope) -> Start {
    match scope {
        Scope::User => Start::Login,
        Scope::System => Start::Boot,
    }
}

pub async fn timed(on: Endpoint<'_>, scope: Scope, name: &str) -> Result<Option<State>, SupervisorError> {
    match on {
        Endpoint::Here(Os::Macos) => Ok(Some(status(on, scope, name).await?.status.into())),
        Endpoint::Here(Os::Linux) | Endpoint::Machine(_) => systemd::timed(on, scope, name).await,
    }
}

pub(crate) async fn evidence(on: Endpoint<'_>, job: &JobKey, files: &BTreeMap<PathBuf, File>) -> Result<(BTreeMap<PathBuf, Vec<u8>>, Option<State>), SupervisorError> {
    futures::try_join!(contents(on, files.keys().map(PathBuf::as_path)), timed(on, job.scope, &job.name))
}

pub(crate) fn transition(job: JobKey, files: BTreeMap<PathBuf, File>, held: &BTreeMap<PathBuf, Vec<u8>>, state: Option<State>) -> Change {
    let act = decided(startup(job.scope), state, false, files, held);
    Change { job, act, upload: None, ready: None }
}
