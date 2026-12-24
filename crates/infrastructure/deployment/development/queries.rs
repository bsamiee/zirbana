use core::time::Duration;
use std::collections::BTreeMap;
use std::path::Path;

use zirbana::resource::Request;
use zirbana::resource::postgres::Postgres;
use zirbana_leases::{LeaseKey, LeaseRequest, Process, ReleaseMode};
use zirbana_postgres::statements::Description;

use crate::development::{fixtures, guest, sessions};
use crate::host::Host;
use crate::host::paths::EngineHome;
use crate::{DeploymentError, Exchange, ownership};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn describe(root: &Path, host: &Host, postgres: &Postgres, statements: BTreeMap<String, String>) -> Result<Vec<(String, Description)>, DeploymentError> {
    if statements.is_empty() {
        return Ok(Vec::new());
    }
    let home = EngineHome::User(&host.home);
    let docker = guest::connect(home).await?.ok_or_else(|| guest::stopped(home))?;
    let key = LeaseKey::from(Process::current().map_err(|source| DeploymentError::Session { exchange: Exchange::Hold, source })?);
    let owner = ownership::session(home, &host.engine.version, key.as_ref())?;
    let mut holding = sessions::held(&host.home, &host.engine, &key).await?;
    let result = async {
        let mut fixture = fixtures::lease(&docker, home, &owner, root, LeaseRequest::shared(Request::Postgres(postgres.clone()))).await?;
        let lock_timeout = postgres.structure.as_ref().map_or(Duration::from_secs(3), |structure| structure.lock_timeout.into());
        let described = fixture.describe(statements, lock_timeout).await.map_err(DeploymentError::from);
        DeploymentError::cleaned(described, fixture.release().await.map_err(DeploymentError::from))
    }
    .await;
    let release = holding.release(&key, ReleaseMode::Immediate).await.map_err(|source| DeploymentError::Session { exchange: Exchange::Fixture, source });
    DeploymentError::cleaned(result, release)
}
