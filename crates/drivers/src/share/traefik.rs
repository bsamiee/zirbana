use nonempty_collections::NEVec;
use zirbana_docker::{Docker, Project, read, written};
use zirbana_document::Name;
use zirbana_document::traefik::BUCKETS;
use zirbana_shares::traefik::routers;

use super::container;
use crate::DriverError;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn planned(docker: &Docker, project: &Project, instance: &Name, unlocked: &[(Name, String)]) -> Result<Option<Vec<u8>>, NEVec<DriverError>> {
    let held = read(docker, &container(project, instance, None)?, BUCKETS).await.map_err(DriverError::from)?;
    Ok(routers(held.as_deref(), unlocked.iter().map(|(front, spelling)| (front, spelling.as_str()))).map_err(DriverError::from)?)
}

pub(super) async fn carried(docker: &Docker, project: &Project, instance: &Name, rewritten: Option<&[u8]>) -> Result<(), NEVec<DriverError>> {
    let Some(file) = rewritten else { return Ok(()) };
    Ok(written(docker, &container(project, instance, None)?, BUCKETS, (0, 0), file).await.map_err(DriverError::from)?)
}
