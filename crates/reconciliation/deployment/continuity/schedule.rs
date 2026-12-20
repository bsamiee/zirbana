use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, io};

use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use zirbana_docker::download::staged;
use zirbana_document::definition::Document;
use zirbana_document::environment::Environment;
use zirbana_document::host::{SYSTEM, Scope};
use zirbana_document::local::CommandLine;
use zirbana_document::names::Name;
use zirbana_document::provider::{aws, doppler, incus};
use zirbana_document::secret::{Secret, credential_variable};
use zirbana_document::storage::Bucket;
use zirbana_plan::folder::{EngineHome, Own, Subfolder, kept};
use zirbana_plan::secrets::access_secrets;
use zirbana_supervisor::endpoint::Endpoint;
use zirbana_supervisor::schedule::{Schedule, ScheduledJob};
use zirbana_supervisor::jobs::{JobKey, own};

use super::BackupError;
use crate::error::DeploymentError;
use crate::host::Host;

#[derive(Serialize, Deserialize)]
struct Invocation {
    engine: PathBuf,
    cwd: PathBuf,
    environment: Name,
    basis: String,
    home: PathBuf,
    path: String,
    variables: BTreeMap<String, String>,
}

pub(crate) async fn schedule(document: &Document, named: &Environment, host: &Host) -> Result<(), DeploymentError> {
    let identity = format!("{}/{}", document.backend, named.id.name());
    let name = Name::try_new(format!("backup-{}", hex::encode(&hmac_sha256::Hash::hash(identity.as_bytes())[..12]))).map_err(io::Error::other)?;
    let home = &host.home;
    let path = kept_profile(home, &name);
    let on = Endpoint::Here(SYSTEM);
    let job = JobKey::new(own(name.as_ref()), Scope::User);
    match (&named.backup, &named.backup_policy) {
        (Some(bucket), Some(policy)) => {
            let invoke = Invocation {
                engine: host.engine.clone(),
                cwd: host.root.clone(),
                environment: named.id.name().clone(),
                basis: basis(document, named)?,
                home: home.clone(),
                path: text(Path::new(&host.path))?.to_owned(),
                variables: variables(document, named, bucket, host),
            };
            let command = CommandLine { program: text(&host.engine)?.parse().map_err(io::Error::other)?, arguments: ["backup", "scheduled", text(&path)?].map(str::to_owned).into() };
            let job = ScheduledJob { job, schedule: Schedule::Interval(policy.every), command: &command, cwd: Some(&host.root) };
            let change = job.plan(on, home).await?;
            let profile = serde_json::to_vec(&invoke)?;
            match fs_err::read(&path) {
                Ok(current) if current == profile => (),
                Ok(_) => staged(&path, 0o600, profile.as_slice())?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => staged(&path, 0o600, profile.as_slice())?,
                Err(error) => return Err(error.into()),
            }
            change.apply(on, home).await?;
        }
        _ if path.try_exists()? => {
            ScheduledJob::remove(on, home, job).await?;
            fs_err::remove_file(path)?;
        }
        _ => (),
    }
    Ok(())
}

pub fn invoke_scheduled(path: &Path) -> Result<(), DeploymentError> {
    let invoke: Invocation = serde_json::from_reader(fs_err::File::open(path)?)?;
    Err(Command::new(&invoke.engine)
        .current_dir(invoke.cwd)
        .args(["backup", "create", invoke.environment.as_ref(), "--home"])
        .arg(invoke.home)
        .args(["--path", &invoke.path, "--scheduled-basis", &invoke.basis])
        .envs(invoke.variables)
        .env_remove(crate::host::STARTED)
        .exec()
        .into())
}

pub fn scheduled_basis(document: &Document, environment: &Name, expected: &str) -> Result<(), DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    (basis(document, named)? == expected).then_some(()).ok_or_else(|| BackupError::ScheduleChanged(environment.clone()).into())
}

fn basis(document: &Document, named: &Environment) -> Result<String, DeploymentError> {
    let contract = serde_jcs::to_vec(&(&document.backend, &named.id, &document.state, &named.backup, named.backup_policy))?;
    Ok(hex::encode(hmac_sha256::Hash::hash(&contract)))
}

fn variables(document: &Document, named: &Environment, backup: &Bucket, host: &Host) -> BTreeMap<String, String> {
    let access = access_secrets(document, named);
    let scopes = access
        .iter()
        .filter_map(|(secret, _)| match secret {
            Secret::Credential { scope, .. } => Some(scope.as_ref()),
            Secret::Named(_) => None,
        })
        .collect::<BTreeSet<_>>();
    access
        .iter()
        .flat_map(|(secret, _)| secret.variables())
        .chain(scopes.into_iter().flat_map(|scope| [aws::SESSION_TOKEN, incus::SERVER_CA].map(|name| credential_variable(scope, name))))
        .chain(core::iter::once(backup).chain(document.state.iter()).flat_map(Bucket::variables))
        .filter_map(|name| env::var(name.as_ref()).ok().map(|value| (name.into_owned(), value)))
        .chain(host.doppler_token.iter().map(|token| (doppler::TOKEN.to_owned(), token.expose_secret().to_owned())))
        .collect()
}

fn text(path: &Path) -> Result<&str, io::Error> { path.to_str().ok_or_else(|| io::Error::other(format!("cannot encode path `{}` for the supervisor", path.display()))) }

fn kept_profile(home: &Path, name: &Name) -> PathBuf { kept(EngineHome::User(home), Own::In(Subfolder::Store)).join(format!("{}.json", own(name.as_ref()))) }
