use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::io;

use serde::{Deserialize, Serialize};
use zirbana_document::definition::Document;
use zirbana_document::environment::Environment;
use zirbana_document::host::{SYSTEM, Scope};
use zirbana_document::local::CommandLine;
use zirbana_document::names::Name;
use zirbana_document::host::paths::{EngineHome, Location, Directory};
use zirbana_supervisor::endpoint::Endpoint;
use zirbana_supervisor::schedule::{Schedule, ScheduledJob};
use zirbana_supervisor::jobs::{JobKey, own};

use super::BackupError;
use crate::DeploymentError;
use crate::host::Host;

#[derive(Serialize, Deserialize)]
struct Invocation {
    engine: PathBuf,
    cwd: PathBuf,
    environment: Name,
    basis: String,
    home: PathBuf,
    path: String,
}

pub(crate) async fn schedule(document: &Document, named: &Environment, host: &Host) -> Result<(), DeploymentError> {
    let identity = format!("{}/{}", document.backend, named.id.name());
    let name = Name::try_new(format!("backup-{}", hex::encode(&hmac_sha256::Hash::hash(identity.as_bytes())[..12]))).map_err(io::Error::other)?;
    let home = &host.home;
    let path = kept_profile(home, &name);
    let on = Endpoint::Here(SYSTEM);
    let job = JobKey::new(own(name.as_ref()), Scope::User);
    match (&named.backup, &named.backup_policy) {
        (Some(_), Some(policy)) => {
            let invoke = Invocation {
                engine: host.engine.clone(),
                cwd: host.root.clone(),
                environment: named.id.name().clone(),
                basis: basis(document, named)?,
                home: home.clone(),
                path: text(Path::new(&host.path))?.to_owned(),
            };
            let command = CommandLine { program: text(&host.engine)?.parse().map_err(io::Error::other)?, arguments: ["backup", "scheduled", text(&path)?].map(str::to_owned).into() };
            let job = ScheduledJob { job, schedule: Schedule::Interval(policy.every), command: &command, env: &BTreeMap::new(), cwd: Some(&host.root) };
            let change = job.plan(on, home).await?;
            let profile = serde_json::to_vec(&invoke)?;
            match fs_err::read(&path) {
                Ok(current) if current == profile => (),
                Ok(_) => crate::artifact::write(&path, &profile)?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => crate::artifact::write(&path, &profile)?,
                Err(error) => return Err(error.into()),
            }
            change.apply(on, home).await?;
        }
        _ if fs_err::exists(&path)? => {
            ScheduledJob::removal(on, home, job).await?.apply(on, home).await?;
            fs_err::remove_file(path)?;
        }
        _ => (),
    }
    Ok(())
}

pub fn scheduled_invocation(path: &Path) -> Result<Command, DeploymentError> {
    let invoke: Invocation = zirbana_document::wire::read(&fs_err::read(path)?)?;
    let mut command = Command::new(&invoke.engine);
    command.current_dir(invoke.cwd)
        .args(["backup", "create", invoke.environment.as_ref(), "--home"])
        .arg(invoke.home)
        .args(["--path", &invoke.path, "--scheduled-basis", &invoke.basis])
        .env_remove(crate::host::STARTED);
    Ok(command)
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
