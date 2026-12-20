use core::num::NonZero;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use zirbana_document::definition::Document;
use zirbana_document::environment::Environment;
use zirbana_document::host::paths::{Directory, EngineHome, Location};
use zirbana_document::host::{SYSTEM, Scope};
use zirbana_document::local::CommandLine;
use zirbana_document::names::Name;
use zirbana_supervisor::endpoint::Endpoint;
use zirbana_supervisor::jobs::{JobKey, own, recover};
use zirbana_supervisor::schedule::{Schedule, ScheduledJob};

use super::BackupError;
use crate::DeploymentError;
use crate::host::Host;

pub(crate) async fn schedule(document: &Document, named: &Environment, host: &Host) -> Result<(), DeploymentError> {
    let identity = format!("{}/{}", document.backend, named.id.name());
    let name = Name::try_new(format!("backup-{}", hex::encode(&hmac_sha256::Hash::hash(identity.as_bytes())[..12]))).map_err(io::Error::other)?;
    let (home, on) = (&host.home, Endpoint::Here(SYSTEM));
    let job = JobKey::new(own(name.as_ref()), Scope::User);
    recover(on, home, &job.name, NonZero::<usize>::MIN).await?;
    let change = match (&named.backup, &named.backup_policy) {
        (Some(_), Some(policy)) => {
            let basis = basis(document, named)?;
            let arguments = vec![
                "backup".to_owned(),
                "create".to_owned(),
                named.id.name().to_string(),
                format!("--directory={}", text(&host.root)?),
                format!("--home={}", text(home)?),
                format!("--path={}", text(Path::new(&host.path))?),
                format!("--scheduled-basis={basis}"),
            ];
            let command = CommandLine { program: text(&host.engine)?.parse().map_err(io::Error::other)?, arguments };
            ScheduledJob { job, schedule: Schedule::Interval(policy.every), command: &command, env: &BTreeMap::new(), cwd: Some(&host.root) }.plan(on, home).await?
        }
        _ => ScheduledJob::removal(on, home, job).await?,
    };
    change.apply(on, home).await?;
    match fs_err::tokio::remove_file(kept_profile(home, &name)).await {
        Err(absent) if absent.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed.map_err(DeploymentError::from),
    }
}

pub fn scheduled_basis(document: &Document, environment: &Name, expected: &str) -> Result<(), DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    (basis(document, named)? == expected).then_some(()).ok_or_else(|| BackupError::ScheduleChanged(environment.clone()).into())
}

fn basis(document: &Document, named: &Environment) -> Result<String, DeploymentError> {
    let contract = serde_jcs::to_vec(&(&document.backend, &named.id, &document.state, &named.backup, named.backup_policy))?;
    Ok(hex::encode(hmac_sha256::Hash::hash(&contract)))
}

fn text(path: &Path) -> Result<&str, io::Error> { path.to_str().ok_or_else(|| io::Error::other(format!("cannot encode path `{}` for the supervisor", path.display()))) }

fn kept_profile(home: &Path, name: &Name) -> PathBuf { EngineHome::User(home).path(Location::Directory(Directory::Store)).join(format!("{}.json", own(name.as_ref()))) }
