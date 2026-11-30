use core::num::NonZero;
use std::collections::BTreeMap;

use bollard::query_parameters::KillContainerOptions;
use nonempty_collections::{IntoNonEmptyIterator as _, NEVec, NonEmptyIterator as _};
use zirbana_docker::{Docker, Project, read, written};
use zirbana_document::postgres::{EngineRole, LIMITS, POOLER, engine_role};
use zirbana_document::traefik::BUCKETS;
use zirbana_document::{Generated, Name};
use zirbana_planner::PlannerError;
use zirbana_shares::postgres::Databases;
use zirbana_shares::traefik::routers;
use zirbana_shares::{Instance, Procedure, SharesError, Steps, Wanted};
use zirbana_state::ShareCredentials;

use crate::DriverError;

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
            let limits = read(docker, &container(project, instance, Some(POOLER))?, LIMITS).await.map_err(DriverError::from)?;
            let server = zirbana_shares::postgres::observed(&input, wanted, bound).await.map_err(raised)?;
            let planned = zirbana_shares::postgres::planned(wanted, &server, limits.as_deref(), bound).map_err(|refusals| DriverError::from(SharesError::Refused(refusals)))?;
            Ok(Steps::Databases(planned))
        }
        Procedure::Valkey => zirbana_shares::valkey::planned(&input, wanted, bound).await.map(Steps::Users).map_err(raised),
        Procedure::Seaweedfs => zirbana_shares::seaweedfs::planned(&input, wanted, bound).await.map(Steps::Buckets).map_err(raised),
        Procedure::Traefik { unlocked } => traefik_planned(docker, project, instance, unlocked).await.map(Steps::Routers),
    }
}

pub async fn apply_shares(docker: &Docker, project: &Project, instance: &Name, record: &zirbana_state::Instance, steps: &Steps) -> Result<(), NEVec<DriverError>> {
    let input = held(instance, record);
    match steps {
        Steps::Databases(Databases { steps: databases, limits }) => {
            zirbana_shares::postgres::carried(&input, databases).await.map_err(raised)?;
            let Some(file) = limits else { return Ok(()) };
            let pooler = container(project, instance, Some(POOLER))?;
            written(docker, &pooler, LIMITS, (999, 999), file).await.map_err(DriverError::from)?;
            Ok(docker.kill_container(&pooler, Some(KillContainerOptions { signal: "HUP".to_owned() })).await.map_err(DriverError::from)?)
        }
        Steps::Users(users) => zirbana_shares::valkey::carried(&input, users).await.map_err(raised),
        Steps::Buckets(buckets) => zirbana_shares::seaweedfs::carried(&input, buckets).await.map_err(raised),
        Steps::Routers(routers) => traefik_carried(docker, project, instance, routers.as_deref()).await,
    }
}

fn raised(failures: NEVec<SharesError>) -> NEVec<DriverError> { failures.into_nonempty_iter().map(DriverError::from).collect() }

fn container(project: &Project, instance: &Name, unit: Option<&str>) -> Result<String, DriverError> {
    zirbana_docker::unit(project, instance, unit).map_err(|refusal| PlannerError::Plan(zirbana_plan::PlanError::Refused(NEVec::new(refusal))).into())
}

async fn traefik_planned(docker: &Docker, project: &Project, instance: &Name, unlocked: &[(Name, String)]) -> Result<Option<Vec<u8>>, NEVec<DriverError>> {
    let held = read(docker, &container(project, instance, None)?, BUCKETS).await.map_err(DriverError::from)?;
    Ok(routers(held.as_deref(), unlocked.iter().map(|(front, spelling)| (front, spelling.as_str()))).map_err(DriverError::from)?)
}

async fn traefik_carried(docker: &Docker, project: &Project, instance: &Name, rewritten: Option<&[u8]>) -> Result<(), NEVec<DriverError>> {
    let Some(file) = rewritten else { return Ok(()) };
    Ok(written(docker, &container(project, instance, None)?, BUCKETS, (0, 0), file).await.map_err(DriverError::from)?)
}
