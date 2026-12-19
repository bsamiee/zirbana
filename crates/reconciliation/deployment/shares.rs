use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::ExecConfig;
use futures::stream::{self, StreamExt};
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use secrecy::SecretString;
use zirbana_docker::{Docker, Project, read, written};
use zirbana_document::postgres::{EngineRole, LIMITS, POOLER, POOLER_PORT, engine_role};
use zirbana_document::traefik::BUCKETS;
use zirbana_document::{Generated, Name};
use zirbana_shares::postgres::{Databases, Step, Structure, pooler};
use zirbana_shares::traefik::routers;
use zirbana_shares::{Instance, Procedure, SharesError, Steps, Wanted};
use zirbana_state::ShareCredentials;

use crate::{DriverError, structure};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub(crate) fn held<'record>(name: &'record Name, record: &'record zirbana_state::Instance) -> Instance<'record> {
    let credentials = record.shares.iter().flat_map(|(spelling, share)| match share {
        ShareCredentials::Login { password } => vec![(spelling.clone(), BTreeMap::from([(Generated::Password, password)]))],
        ShareCredentials::Migrated { password, migrator: owner } =>
            vec![(spelling.clone(), BTreeMap::from([(Generated::Password, password)])), (engine_role(spelling, EngineRole::Migrator), BTreeMap::from([(Generated::Password, owner)]))],
        ShareCredentials::Key { id, secret } => vec![(spelling.clone(), BTreeMap::from([(Generated::AccessKeyId, id), (Generated::SecretAccessKey, secret)]))],
    });
    Instance::new(name, &record.ports, &record.secrets, credentials, record.shares.keys().map(String::as_str))
}

pub async fn plan_shares(
    procedure: &Procedure,
    docker: &Docker,
    project: &Project,
    instance: &Name,
    record: &zirbana_state::Instance,
    wanted: &[Wanted<'_>],
    bound: NonZero<usize>,
) -> Result<Steps, NEVec<DriverError>> {
    let input = held(instance, record);
    match procedure {
        Procedure::Postgres => {
            let pooler = container(project, instance, Some(POOLER))?;
            let command = r#"for executable in /proc/[0-9]*/exe; do
    case "$(readlink "$executable")" in
        */pgbouncer|*/pgbouncer\ \(deleted\)) exec cat "${executable%/*}/limits";;
    esac
done
printf '%s\n' 'PgBouncer is not running' >&2
exit 1"#;
            let (limits, process) =
                tokio::join!(read(docker, &pooler, LIMITS), docker.output(&pooler, ExecConfig { cmd: Some(["sh", "-c", command].map(str::to_owned).into()), ..ExecConfig::default() }),);
            let limits = limits.map_err(DriverError::from)?;
            let nofile = zirbana_shares::postgres::pooler_nofile(&process.map_err(DriverError::from)?).map_err(DriverError::from)?;
            let server = zirbana_shares::postgres::observed(&input, wanted, bound, nofile).await.map_err(raised)?;
            let port = postgres_port(record, instance, POOLER_PORT)?;
            let active = pooler::active(port, postgres_admin(record, instance)?, limits.as_deref()).await.map_err(DriverError::from)?;
            let mut planned = zirbana_shares::postgres::planned(wanted, &server, active, bound).map_err(|refusals| DriverError::from(SharesError::Refused(refusals)))?;
            let changing = planned
                .steps
                .iter()
                .filter_map(|step| match step {
                    Step::Grant { database, .. } | Step::Own { database, .. } | Step::Extensions { database, .. } | Step::Configure { database, .. } => Some(database.clone()),
                    _ => None,
                })
                .collect::<BTreeSet<_>>();
            let observed = stream::iter(core::mem::take(&mut planned.steps))
                .map(async |step| {
                    let Step::Apply { database, structure: Structure::Declared { files, allow }, hash } = step else {
                        return Ok::<_, DriverError>(Some(step));
                    };
                    let seen = server.shares.get(&database).and_then(|share| share.database.as_ref());
                    let Some(found) = seen.filter(|_| !changing.contains(&database)) else {
                        return Ok(Some(Step::Apply { database, structure: Structure::Declared { files, allow }, hash }));
                    };
                    let secret = postgres_admin(record, instance)?;
                    let native = structure::prepare(docker, project, instance, &database, secret, &files, &allow).await?;
                    Ok((!native.is_empty() || found.structure.digest() != Some(&hash)).then_some(Step::Apply { database, structure: Structure::Planned(native), hash }))
                })
                .buffered(bound.get())
                .collect::<Vec<_>>()
                .await;
            let (structures, errors): (Vec<_>, Vec<_>) = observed.into_iter().partition_result();
            NEVec::try_from_vec(errors).map_or(Ok(()), Err)?;
            planned.steps.extend(structures.into_iter().flatten());
            Ok(Steps::Databases(planned))
        }
        Procedure::Valkey => zirbana_shares::valkey::planned(&input, wanted, bound).await.map(Steps::Users).map_err(raised),
        Procedure::Seaweedfs => zirbana_shares::seaweedfs::planned(&input, wanted, bound).await.map(Steps::Buckets).map_err(raised),
        Procedure::Traefik { unlocked } => {
            let held = read(docker, &container(project, instance, None)?, BUCKETS).await.map_err(DriverError::from)?;
            Ok(Steps::Routers(routers(held.as_deref(), unlocked.iter().map(|(front, spelling)| (front, spelling.as_str()))).map_err(DriverError::from)?))
        }
    }
}

pub async fn apply_shares(docker: &Docker, project: &Project, instance: &Name, record: &zirbana_state::Instance, steps: &Steps) -> Result<(), NEVec<DriverError>> {
    let input = held(instance, record);
    match steps {
        Steps::Databases(Databases { steps: databases, limits }) => {
            zirbana_shares::postgres::carried(&input, databases).await.map_err(raised)?;
            let structures = databases.iter().filter_map(|step| match step {
                Step::Apply { database, structure, hash } => Some((database, structure, hash)),
                _ => None,
            });
            let outcomes = stream::iter(structures)
                .then(async |(database, wanted, hash)| {
                    let role = engine_role(database, EngineRole::Migrator);
                    let password = match record.shares.get(&role) {
                        Some(ShareCredentials::Login { password }) => Some(password),
                        _ => match record.shares.get(database) {
                            Some(ShareCredentials::Migrated { migrator, .. }) => Some(migrator),
                            _ => None,
                        },
                    }
                    .ok_or_else(|| DriverError::Shares(SharesError::Keyless { instance: instance.clone(), share: role, word: Generated::Password }))?;
                    let prepared;
                    let native = match wanted {
                        Structure::Planned(native) => native,
                        Structure::Declared { files, allow } => {
                            let secret = postgres_admin(record, instance)?;
                            prepared = structure::prepare(docker, project, instance, database, secret, files, allow).await?;
                            &prepared
                        }
                    };
                    structure::apply(docker, project, instance, database, password, native).await?;
                    zirbana_shares::postgres::recorded_structure(&input, database, hash).await.map_err(raised)
                })
                .collect::<Vec<_>>()
                .await;
            let errors = outcomes.into_iter().filter_map(Result::err).flat_map(|failures| failures.into_nonempty_iter().into_iter()).collect::<Vec<_>>();
            NEVec::try_from_vec(errors).map_or(Ok(()), Err)?;
            if let Some(file) = limits {
                let pooler = container(project, instance, Some(POOLER))?;
                written(docker, &pooler, LIMITS, zirbana_document::postgres::USER, file).await.map_err(DriverError::from)?;
                pooler::reload(&input, file).await.map_err(raised)?;
            }
            Ok(())
        }
        Steps::Users(users) => zirbana_shares::valkey::carried(&input, users).await.map_err(raised),
        Steps::Buckets(buckets) => zirbana_shares::seaweedfs::carried(&input, buckets).await.map_err(raised),
        Steps::Routers(None) => Ok(()),
        Steps::Routers(Some(file)) => Ok(written(docker, &container(project, instance, None)?, BUCKETS, zirbana_document::traefik::USER, file).await.map_err(DriverError::from)?),
    }
}

pub(crate) fn postgres_port(record: &zirbana_state::Instance, instance: &Name, port: NonZero<u16>) -> Result<NonZero<u16>, DriverError> {
    record.ports.get(&port).copied().ok_or_else(|| SharesError::Unported { instance: instance.clone(), port }.into())
}

pub(crate) fn postgres_admin<'record>(record: &'record zirbana_state::Instance, instance: &Name) -> Result<&'record SecretString, DriverError> {
    record.secrets.get(&Generated::Password).ok_or_else(|| SharesError::Unkept { instance: instance.clone(), word: Generated::Password }.into())
}

fn raised(failures: NEVec<SharesError>) -> NEVec<DriverError> { failures.into_nonempty_iter().map(DriverError::from).collect() }

pub(crate) fn container(project: &Project, instance: &Name, unit: Option<&str>) -> Result<String, DriverError> {
    zirbana_docker::unit(project, instance, unit).map_err(|refusal| zirbana_plan::PlanError::Refused(NEVec::new(refusal)).into())
}
