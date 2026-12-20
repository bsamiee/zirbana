use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;

use backon::{BackoffBuilder, ExponentialBuilder};
use bollard::models::ExecConfig;
use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use secrecy::SecretString;
use zirbana_docker::archive::{read, written};
use zirbana_docker::container::Wanted;
use zirbana_docker::endpoint::Docker;
use zirbana_docker::rollout::{ProjectObservation, same_revision};
use zirbana_document::catalog::postgres::{USER, VOLUME};
use zirbana_document::catalog::{Member, Service, Upload, major};
use zirbana_document::process::Ready;
use zirbana_shares::postgres::MAINTENANCE;
use zirbana_shares::postgres::configuration::{Changes, LOADED, OBSERVE, RELOAD, ServerSettings, render};
use zirbana_shares::postgres::server::Address;

use crate::DriverError;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const CONFIG: &str = "/etc/zirbana.conf";

pub(crate) async fn changes(docker: &Docker, id: &str, desired: &BTreeMap<String, String>, expected: Option<u64>) -> Result<Changes, DriverError> {
    let answer = docker.output(id, command("postgres", OBSERVE)).await?;
    Ok(ServerSettings::read(&answer)?.plan(id, desired, expected)?)
}

pub(crate) struct Reload {
    name: String,
    id: String,
    bytes: Vec<u8>,
    was_loaded: bool,
    drain: Option<(NonZero<u16>, SecretString)>,
}

#[derive(Debug, thiserror::Error)]
#[error("could not restore the PostgreSQL configuration for `{unit}`: {rollback}")]
struct ConfigurationRollback {
    unit: String,
    source: DriverError,
    rollback: DriverError,
}

impl Reload {
    pub(super) async fn apply(self, docker: &Docker) -> Result<(), DriverError> {
        let Self { name, id, bytes, was_loaded, drain } = self;
        let reconnect = async || {
            OptionFuture::from(drain.as_ref().map(|(port, password)| {
                crate::shares::with_pooler(docker, *port, password, async |local, credential| {
                    Ok::<_, DriverError>(zirbana_shares::postgres::pooler::reconnect(local, credential, None).await?)
                })
            })).await.transpose().map(drop)
        };
        let active = docker.inspect_container(&name, None).await?;
        let current = active.id.ok_or_else(|| io::Error::other(format!("missing PostgreSQL container identity for {name}")))?;
        let previous = read(docker, &current, CONFIG).await?.ok_or_else(|| io::Error::other(format!("missing {CONFIG} for {name}")))?;
        if current != id {
            let loaded = docker.output(&current, command("postgres", LOADED)).await?;
            (previous == bytes && loaded.trim_ascii() == b"t")
                .then_some(())
                .ok_or_else(|| io::Error::other(format!("replacement PostgreSQL container {current} does not hold the planned configuration of {name}")))?;
            return reconnect().await;
        }
        written(docker, &id, CONFIG, USER, &bytes).await?;
        let source = match reload(docker, &id).await {
            Ok(()) => match reconnect().await {
                result @ Ok(()) => return result,
                Err(source) if !was_loaded => return Err(source),
                Err(source) => source,
            },
            Err(source) => source,
        };
        if previous == bytes {
            return Err(source);
        }
        let rollback = async {
            written(docker, &id, CONFIG, USER, &previous).await?;
            reload(docker, &id).await
        }
        .await;
        match rollback {
            Ok(()) => Err(source),
            Err(rollback) => Err(io::Error::other(ConfigurationRollback { unit: name, source, rollback }).into()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn argument() -> String { format!("config_file={CONFIG}") }

pub(crate) fn access() -> Upload {
    let (uid, gid) = USER;
    let release = major(Member::Postgres);
    let rules = format!("include {VOLUME}/{release}/docker/pg_hba.conf\nhost all all all scram-sha-256\n");
    Upload { path: "/etc/zirbana_hba.conf", uid, gid, bytes: rules.into_bytes().into() }
}

pub(crate) fn upload(bytes: Vec<u8>) -> Upload {
    let (uid, gid) = USER;
    Upload { path: CONFIG, uid, gid, bytes: bytes.into() }
}

pub(super) fn startup(server: &mut Service) {
    let hba = access();
    server.command.extend(["-c".to_owned(), argument(), "-c".to_owned(), format!("hba_file={}", hba.path)]);
    server.uploads.push(hba);
}

fn file(settings: &BTreeMap<String, String>) -> Vec<u8> {
    let release = major(Member::Postgres);
    render(&format!("{VOLUME}/{release}/docker/postgresql.conf"), settings)
}

fn command(database: &str, query: &str) -> ExecConfig {
    let words = ["psql", "-XAt", "-v", "ON_ERROR_STOP=1", "-U", "postgres", "-d", database, "-c", query];
    let options = MAINTENANCE.iter().copied().chain([("session_preload_libraries", "")]).format_with(" ", |(name, value), out| out(&format_args!("-c {name}={value}")));
    ExecConfig { cmd: Some(words.map(str::to_owned).into()), env: Some(vec![format!("PGOPTIONS={options}")]), ..ExecConfig::default() }
}

pub(super) async fn database_identity(docker: &Docker, unit: &str, database: &str) -> Result<zirbana_state::journal::DatabaseIdentity, DriverError> {
    let query = "SELECT json_build_object('cluster', (pg_control_system()).system_identifier, 'oid', oid::bigint) FROM pg_database WHERE datname = current_database()";
    let result = docker.output(unit, command(database, query)).await?;
    Ok(zirbana_document::wire::read(&result).map_err(io::Error::other)?)
}

async fn reload(docker: &Docker, id: &str) -> Result<(), DriverError> {
    docker.output(id, command("postgres", RELOAD)).await?;
    let missing = || DriverError::from(io::Error::other(format!("PostgreSQL {id} did not load {CONFIG}")));
    tokio::time::timeout(Duration::from(Ready::within()), async {
        let mut delays = ExponentialBuilder::default()
            .with_min_delay(Duration::from_millis(10))
            .with_max_delay(Duration::from_secs(1))
            .with_jitter()
            .without_max_times()
            .build();
        loop {
            let answer = docker.output(id, command("postgres", LOADED)).await?;
            match answer.trim_ascii() {
                b"t" => return Ok(()),
                b"f" if let Some(delay) = delays.next() => tokio::time::sleep(delay).await,
                _ => return Err(missing()),
            }
        }
    }).await.map_err(|_| missing())?
}

fn identity(unit: &str, expected: Option<u64>, actual: u64) -> Result<(), DriverError> {
    match expected {
        Some(previous) if previous != actual => Err(io::Error::other(format!("PostgreSQL {unit} holds cluster {actual}, expected {previous}")).into()),
        _ => Ok(()),
    }
}

pub(super) async fn system(docker: &Docker, unit: &str, expected: Option<u64>) -> Result<u64, DriverError> {
    let bytes = docker.output(unit, command("postgres", "SELECT (pg_control_system()).system_identifier")).await?;
    let actual = zirbana_document::wire::read(&bytes).map_err(io::Error::other)?;
    identity(unit, expected, actual)?;
    Ok(actual)
}

pub(super) async fn configure(
    docker: &Docker,
    groups: &mut [NEVec<Wanted>],
    observed: &mut ProjectObservation,
    mut servers: BTreeMap<String, (BTreeMap<String, String>, Option<u64>, Address<'_>)>,
    bound: NonZero<usize>,
) -> Result<Vec<Reload>, NEVec<DriverError>> {
    let existing = observed.containers.iter().filter_map(|held| Some((held.name.as_deref()?.trim_start_matches('/'), held))).collect::<BTreeMap<_, _>>();
    let managed = groups.iter_mut().filter_map(|group| {
        let row = group.first_mut();
        let (desired, expected, pooler) = servers.remove(&row.name)?;
        let bytes = file(&desired);
        row.uploads.push(upload(bytes.clone()));
        let held = existing.get(row.name.as_str()).filter(|held| expected.is_some() || same_revision(row, held))?;
        Some((&row.name, held.id.as_ref()?, held.state.as_ref().is_some_and(|state| state.running == Some(true) && state.restarting != Some(true) && state.paused != Some(true)), desired, expected, bytes, pooler))
    });
    let (observations, failures): (Vec<_>, Vec<_>) = stream::iter(managed)
        .map(async |(name, id, running, desired, expected, bytes, pooler)| {
            if !running {
                return Ok((Some(id.clone()), None));
            }
            let changes = changes(docker, id, &desired, expected).await?;
            let restart = !changes.restart.is_empty();
            let reload = (!restart && (!changes.loaded || !changes.reload.is_empty())).then(|| {
                let drain = (!changes.reconnect.is_empty()).then(|| (pooler.pooler, pooler.password.clone()));
                Reload { name: name.clone(), id: id.clone(), bytes, was_loaded: changes.loaded, drain }
            });
            Ok::<_, DriverError>((restart.then(|| id.clone()), reload))
        })
        .buffered(bound.get())
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .partition_result();
    NEVec::try_from_vec(failures).map_or(Ok(()), Err)?;
    Ok(observations
        .into_iter()
        .filter_map(|(restart, reload)| {
            observed.pending_restart.extend(restart);
            reload
        })
        .collect())
}
