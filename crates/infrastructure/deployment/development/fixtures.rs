use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use secrecy::SecretString;
use tokio::sync::OnceCell;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::reference::Address;
use zirbana::resource::Request;
use zirbana::resource::connection::Property;
use zirbana::resource::postgres::{Percent, Postgres};
use zirbana_docker::{Docker, projects};
use zirbana_filesystem::Cache;
use zirbana_leases::{Isolation, LeaseKey, LeaseRequest, ReleaseMode};
use zirbana_placement::catalog::{ServiceEngine, instance};
use zirbana_placement::connection::{Credential, outputs};
use zirbana_placement::postgres::{EngineRole, engine_role, installation};
use zirbana_postgres::docker::{self, Fixture, FixtureDatabase};
use zirbana_postgres::pgbouncer;
use zirbana_postgres::schema::read;
use zirbana_postgres::server::PORT;
use zirbana_postgres::statements::Description;
use zirbana_state::records::Fingerprint;

use crate::development::checkouts::registered;
use crate::development::cleanup::entries;
use crate::development::{guest, sessions};
use crate::host::Host;
use crate::host::paths::{Directory, EngineHome, Location, path_digest};
use crate::services::postgres::schemas::CapturedSchema;
use crate::services::postgres::{self, InstalledServer, RESERVED_SCHEMAS, requested_extensions, written};
use crate::{DeploymentError, Exchange, ownership};

// --- [VALUES] --------------------------------------------------------------------------

const DATABASE: &str = "fixture";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn lease(docker: &Docker, home: EngineHome<'_>, owner: &projects::Owner, root: &Path, asked: LeaseRequest<Request>) -> Result<Fixture, DeploymentError> {
    match &asked.request {
        Request::Postgres(postgres) => database(docker, home, owner, postgres, schema(root, postgres).await?.as_ref(), asked.instance).await,
        other => Err(DeploymentError::Unsupported { target: instance(other.into()), reason: format!("this engine makes no fixture of a {} yet", ServiceKind::from(other)) }),
    }
}

async fn schema(root: &Path, postgres: &Postgres) -> Result<Option<CapturedSchema>, DeploymentError> {
    let reading = postgres.structure.as_ref().map(async |structure| read(&root.join(&*structure.folder)).await.map(|files| CapturedSchema::new(Arc::new(files), structure)));
    Ok(OptionFuture::from(reading).await.transpose()?)
}

async fn database(docker: &Docker, home: EngineHome<'_>, owner: &projects::Owner, postgres: &Postgres, schema: Option<&CapturedSchema>, instance: Isolation) -> Result<Fixture, DeploymentError> {
    let name = self::instance(ServiceKind::Resource(ResourceKind::Postgres));
    let invalid = postgres::invalid(&name);
    let requested = installation([(DATABASE, &postgres.extensions)]).map_err(&invalid)?;
    let installed = InstalledServer::new(&requested, &BTreeMap::new(), None).map_err(invalid)?;
    let project = ownership::fixture(owner.clone());
    let lock = home.path(Location::FixtureLock { instance: &project.name });
    let isolation = match instance {
        Isolation::Shared if !requested.dedicated() => docker::Isolation::Shared { lock: &lock },
        _ => docker::Isolation::Exclusive,
    };
    let (extensions, settings) = (requested_extensions(&postgres.extensions), written(&postgres.settings));
    let declared = FixtureDatabase {
        name: DATABASE,
        extensions: &extensions,
        settings: &settings,
        schema: schema.map(CapturedSchema::declared),
        reserved_schemas: RESERVED_SCHEMAS,
        reserved_connections: postgres.limits.reserved_connections,
        temp_file_percent: postgres.limits.temp_file_percent.map(Percent::get),
    };
    Ok(Box::pin(Fixture::lease(docker, &project, &installed.configuration(), &declared, isolation)).await?)
}

pub(crate) fn connection(fixture: &Fixture) -> Result<Vec<(Property, SecretString)>, DeploymentError> {
    let category = ServiceKind::Resource(ResourceKind::Postgres);
    let ports = [(PORT, fixture.ports.server), (pgbouncer::PORT, fixture.ports.pooler)].into();
    let (login, reader) = (fixture.database.as_str(), engine_role(&fixture.database, EngineRole::Reader));
    let credentials = [(login, Credential::Password(&fixture.password)), (reader.as_str(), Credential::Password(&fixture.reader_password))].into();
    Ok(outputs(category, &instance(category), ServiceEngine::Postgres, &ports, (login, login), &credentials)?)
}

pub(crate) async fn source_root(home: &Path) -> Result<PathBuf, DeploymentError> {
    let working = fs_err::tokio::canonicalize(".").await?;
    let listed = entries(EngineHome::User(home).path(Location::Directory(Directory::Checkouts))).await?;
    let projects = listed.iter().filter_map(|(path, _)| path.file_name()?.to_str()).collect::<Vec<_>>();
    for ancestor in working.ancestors() {
        let digest = path_digest(ancestor);
        for project in projects.iter().filter(|project| project.ends_with(&digest)) {
            if registered(home, project).await?.is_some_and(|checkout| checkout.folder == *ancestor) {
                return Ok(ancestor.to_owned());
            }
        }
    }
    Ok(working)
}

pub(crate) async fn describe(
    root: &Path,
    host: &Host,
    bound: NonZero<usize>,
    requests: Vec<(Address, Postgres, BTreeMap<String, String>)>,
) -> Result<Vec<Result<Vec<(String, Description)>, DeploymentError>>, DeploymentError> {
    let home = EngineHome::User(&host.home);
    let key = LeaseKey::of_this_process().map_err(|source| DeploymentError::Session { exchange: Exchange::Hold, source })?;
    let (readings, holding) = (Cache::new(home.path(Location::Directory(Directory::Readings)), host.root.clone()), OnceCell::new());
    let hold = async || Ok::<_, DeploymentError>((guest::connect(home).await?, ownership::session(home, &host.engine.version, key.as_ref())?, sessions::held(&host.home, &host.engine, &key).await?));
    let described = stream::iter(requests).map(async |(subject, postgres, statements)| {
        let schema = schema(root, &postgres).await?;
        let stated = (&host.engine.version, ServiceEngine::Postgres.image(), &postgres, schema.as_ref().map(|schema| schema.declared().approval_digest()), &statements);
        let (stated, purpose) = (Fingerprint::of(&stated)?.to_string(), Fingerprint::of(&subject)?.to_string());
        let produce = async || {
            let (docker, owner, _) = holding.get_or_try_init(hold).await?;
            let mut fixture = database(docker, home, owner, &postgres, schema.as_ref(), Isolation::Shared).await?;
            let lock_timeout = postgres.structure.as_ref().map_or(Duration::from_secs(3), |structure| structure.lock_timeout.into());
            let described = fixture.describe(statements, lock_timeout).await.map_err(DeploymentError::from);
            let described = DeploymentError::cleaned(described, fixture.release().await.map_err(DeploymentError::from))?;
            Ok::<_, DeploymentError>(serde_json::to_vec(&described)?)
        };
        Ok(zirbana::decoding::read(&readings.get_or_insert(&stated, &purpose, produce).await?)?)
    });
    let described = described.buffered(bound.get()).collect().await;
    if let Some((_, _, mut lease)) = holding.into_inner() {
        lease.release(&key, ReleaseMode::Immediate).await.map_err(|source| DeploymentError::Session { exchange: Exchange::Fixture, source })?;
    }
    Ok(described)
}
