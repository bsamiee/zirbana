use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::{env, io};

use jiff::Timestamp;
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tokio::task::JoinSet;
use zirbana_document::catalog::postgres::{EngineRole, PORT, engine_role};
use zirbana_document::host::Scope;
use zirbana_document::identity::{Id, Kind};
use zirbana_document::local::{CommandLine, Daemon};
use zirbana_document::names::Name;
use zirbana_document::process::{Attempts, Keep, Restart, Start};
use zirbana_document::secret::Generated;
use zirbana_plan::folder::{EngineHome, Own, kept};
use zirbana_plan::shares::Home;
use zirbana_plan::instances::Instance;
use zirbana_plan::error::PlanError;
use zirbana_shares::error::SharesError;
use zirbana_shares::postgres::server::mover;
use zirbana_state::record::{Record, ShareCredentials};

use crate::error::DeploymentError;
use crate::host::Run;

const VARIABLE: &str = "ZIRBANA_POSTGRES_WORK";
const COMMAND: &str = "work";
const SERVICE: &str = "daemon:postgres-work";

#[derive(Debug)]
struct Route {
    instance: Name,
    homes: BTreeSet<String>,
}

#[derive(Debug)]
pub(crate) struct Routes(BTreeMap<String, Route>);

#[derive(Deserialize, Serialize)]
struct Binding {
    port: NonZero<u16>,
    #[serde(serialize_with = "expose", deserialize_with = "conceal")]
    password: SecretString,
    homes: BTreeSet<String>,
}

fn expose<S: Serializer>(value: &SecretString, serializer: S) -> Result<S::Ok, S::Error> { serializer.serialize_str(value.expose_secret()) }

fn conceal<'de, D: Deserializer<'de>>(deserializer: D) -> Result<SecretString, D::Error> { String::deserialize(deserializer).map(SecretString::from) }

pub(crate) fn routes(instances: &[Instance], target: &Name) -> Result<Routes, DeploymentError> {
    let databases = instances.iter().flat_map(|instance| instance.shares.iter().filter(|share| share.kind.work().next().is_some()).map(move |share| (instance, share)));
    let homes = databases.clone().flat_map(|(_, share)| share.kind.work().filter(|row| matches!(row.home, Home::Here { .. })).map(move |row| (&row.name, &share.spelling))).collect::<BTreeMap<_, _>>();
    databases
        .map(|(instance, share)| {
            let homes = share
                .kind
                .work()
                .filter(|row| matches!(row.home, Home::There(_)))
                .map(|row| {
                    homes.get(&row.name).map(|&home| home.clone()).ok_or_else(|| DeploymentError::Unsupported {
                        target: target.clone(),
                        reason: format!("PostgreSQL work {} needs its home database on the same machine as {}", row.name, share.owner),
                    })
                })
                .collect::<Result<_, _>>()?;
            Ok((share.spelling.clone(), Route { instance: instance.name().clone(), homes }))
        })
        .collect::<Result<_, _>>()
        .map(Routes)
}

impl Routes {
    fn bound(&self, record: &Record) -> Result<BTreeMap<String, Binding>, DeploymentError> {
        self.0
            .iter()
            .map(|(database, Route { instance, homes })| {
                let held = record.instances.get(instance).ok_or_else(|| PlanError::Unrecorded { instance: instance.clone() })?;
                let port = held.ports.get(&PORT).copied().ok_or_else(|| SharesError::Unported { instance: instance.clone(), port: PORT })?;
                let role = engine_role(database, EngineRole::Mover);
                let password = match held.shares.get(&role) {
                    Some(ShareCredentials::Login { password }) => Ok(password.clone()),
                    _ => Err(SharesError::Keyless { instance: instance.clone(), share: role, word: Generated::Password }),
                }?;
                Ok((database.clone(), Binding { port, password, homes: homes.clone() }))
            })
            .collect()
    }

    pub(crate) fn start(&self, record: &Record) -> Result<JoinSet<Result<(), SharesError>>, DeploymentError> { start(self.bound(record)?) }

    pub(crate) fn daemon(&self, machine: &Id<{ Kind::Machine }>, record: &Record) -> Result<Option<Daemon<Keep<Start, Restart, NonZero<u16>>, Scope, Id<{ Kind::Machine }>>>, DeploymentError> {
        let encoded = self.bound(record)?;
        if encoded.is_empty() {
            return Ok(None);
        }
        let refused = |refusal| PlanError::Refused(NEVec::new(refusal));
        let executable = kept(EngineHome::System, Own::Engine { version: env!("CARGO_PKG_VERSION") });
        let program = executable.to_str().ok_or(io::ErrorKind::InvalidInput).map_err(io::Error::from)?.parse().map_err(refused)?;
        let work = serde_json::to_string(&encoded)?;
        let values = [(VARIABLE, work), ("ZIRBANA_LOG", "warn".to_owned())].into_iter().map(|(name, value)| name.parse().map(|name| (name, value)).map_err(refused)).collect::<Result<_, _>>()?;
        let daemon = Daemon {
            id: SERVICE.parse().map_err(refused)?,
            command: CommandLine { program, arguments: vec![COMMAND.to_owned()] },
            scope: Scope::System,
            env: values,
            keep: Keep { start: Start::Boot, restart: Restart::OnFailure, attempts: Attempts::Unlimited, ready: None, .. },
            on: machine.clone(),
            ..
        };
        Ok(Some(daemon))
    }
}

fn start(bindings: BTreeMap<String, Binding>) -> Result<JoinSet<Result<(), SharesError>>, DeploymentError> {
    let opened = bindings.iter().map(|(database, bound)| Ok((database.clone(), mover(bound.port, database, &bound.password)?))).collect::<Result<BTreeMap<_, _>, SharesError>>()?;
    let tasks = bindings
        .into_iter()
        .map(|(database, binding)| {
            let load = |name: &str| opened.get(name).cloned().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("PostgreSQL work has no database {name}")));
            let source = load(&database)?;
            let homes = binding.homes.iter().map(|home| load(home)).collect::<Result<Vec<_>, _>>()?;
            Ok(async move { source.run(&homes).await.map_err(|source| SharesError::Work { database, source }) })
        })
        .collect::<Result<Vec<_>, io::Error>>()?;
    Ok(tasks.into_iter().collect())
}

pub async fn run() -> Result<(), DeploymentError> {
    let mut lifetime = Run::new(COMMAND, Timestamp::now()).with_signals()?;
    let encoded = env::var(VARIABLE).map_err(io::Error::other)?;
    let bindings = zirbana_document::wire::read(encoded.as_bytes()).map_err(|failed| io::Error::new(io::ErrorKind::InvalidData, failed))?;
    let mut tasks = start(bindings)?;
    let done = lifetime
        .held(async || {
            tasks.join_next().await.transpose().map_err(io::Error::other)?.transpose()?;
            Ok(())
        })
        .await;
    tasks.shutdown().await;
    done
}
