use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use backon::{BackoffBuilder, ExponentialBuilder};
use bollard::models::ExecConfig;
use futures::{StreamExt, stream};
use hmac_sha256::Hash;
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use zirbana_docker::{Docker, ProjectObservation, Wanted, read, same_revision, written};
use zirbana_document::postgres::{Installation, USER, VOLUME};
use zirbana_document::{Member, Service, Upload, major};
use zirbana_shares::postgres::MAINTENANCE;

use crate::DriverError;

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const CONFIG: &str = "/etc/zirbana.conf";

const OBSERVE: &str = "
WITH files AS MATERIALIZED (SELECT * FROM pg_catalog.pg_file_settings),
managed AS (SELECT lower(name) AS key, setting FROM files
    WHERE sourcefile = current_setting('config_file') AND name IS NOT NULL AND setting IS NOT NULL)
SELECT json_build_object(
    'system', (pg_control_system()).system_identifier,
    'declared', coalesce((SELECT json_object_agg(key, setting) FROM managed WHERE key <> 'zirbana.revision'), '{}'),
    'contexts', (SELECT json_object_agg(lower(name), context) FROM pg_settings),
    'overrides', coalesce((SELECT json_agg(lower(name)) FROM files WHERE sourcefile = current_setting('data_directory') || '/postgresql.auto.conf' AND name IS NOT NULL), '[]'),
    'pending', coalesce((SELECT json_agg(lower(name)) FROM pg_settings WHERE pending_restart), '[]'),
    'loaded', coalesce((SELECT setting = current_setting('zirbana.revision', true) FROM managed WHERE key = 'zirbana.revision'), false)
        AND NOT EXISTS (SELECT FROM files WHERE error IS NOT NULL)
)";

const RELOAD: &str = "
DO $reload$
DECLARE reason text;
BEGIN
    SELECT string_agg(format('%s:%s %s %s', sourcefile, sourceline, name, error), E'\n')
    INTO reason FROM pg_file_settings WHERE error IS NOT NULL;
    IF reason IS NOT NULL THEN RAISE EXCEPTION '%', reason; END IF;
    IF NOT pg_reload_conf() THEN RAISE EXCEPTION 'PostgreSQL could not reload configuration'; END IF;
END
$reload$";

const LOADED: &str = "
SELECT coalesce(bool_and(setting = current_setting('zirbana.revision', true) AND applied), false)
FROM pg_file_settings WHERE sourcefile = current_setting('config_file') AND name = 'zirbana.revision'";

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Deserialize)]
struct Configuration {
    system: u64,
    declared: BTreeMap<String, String>,
    contexts: BTreeMap<String, String>,
    overrides: BTreeSet<String>,
    pending: BTreeSet<String>,
    loaded: bool,
}

#[derive(Debug, Serialize)]
pub(crate) struct Changes {
    pub reload: BTreeSet<String>,
    pub restart: BTreeSet<String>,
    pub loaded: bool,
}

impl Changes {
    pub(crate) async fn read(docker: &Docker, id: &str, desired: &BTreeMap<String, String>, expected: Option<u64>) -> Result<Self, DriverError> {
        let bytes = docker.output(id, command(OBSERVE)).await?;
        let Configuration { system, declared, contexts, overrides, mut pending, loaded } = zirbana_document::read(&bytes).map_err(io::Error::other)?;
        identity(id, expected, system)?;
        let replaced = overrides.iter().filter(|name| name.as_str() == "zirbana.revision" || desired.contains_key(*name)).join(", ");
        if !replaced.is_empty() {
            return Err(io::Error::other(format!("postgresql.auto.conf overrides {replaced} on {id}")).into());
        }
        let changed = desired.keys().merge(declared.keys()).dedup().filter(|key| declared.get(*key) != desired.get(*key));
        let invalid = changed
            .clone()
            .filter(|name| match contexts.get(*name).map(String::as_str) {
                Some("internal") => desired.contains_key(*name),
                None => desired.contains_key(*name) && !name.contains('.'),
                Some(_) => false,
            })
            .join(", ");
        if !invalid.is_empty() {
            return Err(io::Error::other(format!("PostgreSQL cannot configure {invalid} on {id}")).into());
        }
        let (reload, mut restart): (BTreeSet<_>, _) = changed.cloned().partition(|name| {
            contexts.get(name).is_some_and(|context| context != "postmaster")
                && !matches!(name.as_str(), "session_preload_libraries" | "local_preload_libraries")
                && !Installation::worker_restart_settings().contains(&name.as_str())
        });
        pending.append(&mut restart);
        Ok(Self { reload, restart: pending, loaded })
    }
}

pub(crate) struct Reload {
    name: String,
    id: String,
    bytes: Vec<u8>,
}

impl Reload {
    pub(super) async fn apply(self, docker: &Docker) -> Result<(), DriverError> {
        let Self { name, id, bytes } = self;
        let active = docker.inspect_container(&name, None).await?;
        if active.id.as_ref() != Some(&id) {
            return Ok(());
        }
        let previous = read(docker, &id, CONFIG).await?.ok_or_else(|| io::Error::other(format!("missing {CONFIG} for {name}")))?;
        written(docker, &id, CONFIG, USER, &bytes).await?;
        if let Err(error) = reload(docker, &id).await {
            written(docker, &id, CONFIG, USER, &previous).await?;
            if let Err(restore) = docker.output(&id, command(RELOAD)).await {
                tracing::error!(%restore, %name, "previous PostgreSQL configuration could not be reloaded");
            }
            return Err(error);
        }
        Ok(())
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
    let parameters = settings.iter().format_with("", |(name, value), output| {
        let literal = value.replace('\\', "\\\\").replace('\'', "''").replace('\n', "\\n").replace('\r', "\\r");
        output(&format_args!("{name} = '{literal}'\n"))
    });
    let body = format!("include_if_exists = '{VOLUME}/{release}/docker/postgresql.conf'\n{parameters}");
    let revision = hex::encode(Hash::hash(body.as_bytes()));
    format!("{body}zirbana.revision = '{revision}'\n").into_bytes()
}

fn command(query: &str) -> ExecConfig {
    let words = ["psql", "-XAt", "-v", "ON_ERROR_STOP=1", "-U", "postgres", "-d", "postgres", "-c", query];
    let options = MAINTENANCE.iter().copied().chain([("session_preload_libraries", "")]).format_with(" ", |(name, value), out| out(&format_args!("-c {name}={value}")));
    ExecConfig { cmd: Some(words.map(str::to_owned).into()), env: Some(vec![format!("PGOPTIONS={options}")]), ..ExecConfig::default() }
}

async fn reload(docker: &Docker, id: &str) -> Result<(), DriverError> {
    docker.output(id, command(RELOAD)).await?;
    let mut delays = ExponentialBuilder::default().build();
    loop {
        let answer = docker.output(id, command(LOADED)).await?;
        match answer.trim_ascii() {
            b"t" => return Ok(()),
            b"f" if let Some(delay) = delays.next() => tokio::time::sleep(delay).await,
            _ => return Err(io::Error::other(format!("PostgreSQL {id} did not load {CONFIG}")).into()),
        }
    }
}

fn identity(unit: &str, expected: Option<u64>, actual: u64) -> Result<(), DriverError> {
    match expected {
        Some(previous) if previous != actual => Err(io::Error::other(format!("PostgreSQL {unit} holds cluster {actual}, expected {previous}")).into()),
        _ => Ok(()),
    }
}

pub(super) async fn system(docker: &Docker, unit: &str, expected: Option<u64>) -> Result<u64, DriverError> {
    let bytes = docker.output(unit, command("SELECT (pg_control_system()).system_identifier")).await?;
    let actual = zirbana_document::read(&bytes).map_err(io::Error::other)?;
    identity(unit, expected, actual)?;
    Ok(actual)
}

pub(super) async fn configure(
    docker: &Docker,
    groups: &mut [NEVec<Wanted>],
    observed: &mut ProjectObservation,
    mut servers: BTreeMap<String, (BTreeMap<String, String>, Option<u64>)>,
    bound: NonZero<usize>,
) -> Result<Vec<Reload>, NEVec<DriverError>> {
    let existing = observed.containers.iter().filter_map(|held| Some((held.name.as_deref()?.trim_start_matches('/'), held))).collect::<BTreeMap<_, _>>();
    let managed = groups.iter_mut().filter_map(|group| {
        let row = group.first_mut();
        let (desired, expected) = servers.remove(&row.name)?;
        row.uploads.push(upload(file(&desired)));
        let held = existing.get(row.name.as_str()).filter(|held| expected.is_some() || same_revision(row, held))?;
        Some((&row.name, held.id.as_ref()?, held.state.as_ref().is_some_and(|state| state.running == Some(true) && state.restarting != Some(true)), desired, expected))
    });
    let (observations, failures): (Vec<_>, Vec<_>) = stream::iter(managed)
        .map(async |(name, id, running, desired, expected)| {
            if !running {
                return Ok((Some(id.clone()), None));
            }
            let changes = Changes::read(docker, id, &desired, expected).await?;
            let restart = !changes.restart.is_empty();
            let reload = (!restart && (!changes.loaded || !changes.reload.is_empty())).then(|| Reload { name: name.clone(), id: id.clone(), bytes: file(&desired) });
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
