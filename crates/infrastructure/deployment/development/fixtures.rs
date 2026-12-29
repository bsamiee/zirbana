use core::num::NonZero;
use core::pin::pin;
use std::collections::BTreeMap;
use std::error::Report;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use secrecy::ExposeSecret;
use tokio::sync::OnceCell;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::reference::Address;
use zirbana::resource::Request;
use zirbana::resource::postgres::{Percent, Postgres};
use zirbana_docker::projects::Owner;
use zirbana_docker::{Docker, Project};
use zirbana_filesystem::Cache;
use zirbana_leases::{Isolation, LeaseKey, LeaseRequest};
use zirbana_placement::catalog::{ServiceEngine, instance};
use zirbana_placement::connection::{Credential, outputs};
use zirbana_placement::postgres::{EngineRole, engine_role, installation};
use zirbana_postgres::docker::{self, Fixture, FixtureDatabase};
use zirbana_postgres::installation::{POOLER_PORT, PORT};
use zirbana_postgres::schema::{Declaration, read};
use zirbana_postgres::statements::Description;
use zirbana_state::records::Fingerprint;

use crate::development::checkouts::{records, registered};
use crate::development::sessions;
use crate::host::Host;
use crate::host::paths::{Directory, EngineHome, Location, path_digest};
use crate::ownership::NAMESPACE;
use crate::services::postgres::schemas::CapturedSchema;
use crate::services::postgres::{self, RESERVED_SCHEMAS, requested_extensions, written};
use crate::{DeploymentError, Exchange, Language};

// --- [VALUES] --------------------------------------------------------------------------

const DATABASE: &str = "fixture";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn lease(docker: &Docker, host: &Host, owner: &Owner, asked: LeaseRequest<Request>) -> Result<(Fixture, BTreeMap<String, String>), DeploymentError> {
    match &asked.request {
        Request::Postgres(postgres) => {
            let home = EngineHome::User(&host.home);
            let schema = schema(postgres, async |folder| Ok(Arc::new(read(&source_root(&host.root, home).await?.join(folder)).await?))).await?;
            let mut fixture = database(docker, home, owner, postgres, schema.as_ref(), asked.instance).await?;
            match values(&fixture) {
                Ok(values) => Ok((fixture, values)),
                Err(failure) => DeploymentError::cleaned(Err(failure), fixture.release().await.map_err(DeploymentError::from)),
            }
        }
        other => Err(DeploymentError::Unsupported { target: instance(other.into()), reason: format!("this engine makes no fixture of a {} yet", ServiceKind::from(other)) }),
    }
}

pub(super) fn lock(home: EngineHome<'_>, engine: &str, session: &str) -> PathBuf { home.path(Location::FixtureLock { instance: &format!("{engine}.{}", path_digest(Path::new(session))) }) }

async fn schema(postgres: &Postgres, files: impl AsyncFnOnce(&Path) -> Result<Arc<BTreeMap<PathBuf, Vec<u8>>>, DeploymentError>) -> Result<Option<CapturedSchema>, DeploymentError> {
    let reading = postgres.structure.as_ref().map(async |structure| Ok::<_, DeploymentError>(CapturedSchema { files: files(&structure.folder).await?, source: structure.clone(), reviewed: None }));
    OptionFuture::from(reading).await.transpose()
}

async fn database(docker: &Docker, home: EngineHome<'_>, owner: &Owner, postgres: &Postgres, schema: Option<&CapturedSchema>, isolation: Isolation) -> Result<Fixture, DeploymentError> {
    let name = instance(ServiceKind::Resource(ResourceKind::Postgres));
    let invalid = postgres::invalid(&name);
    let requested = installation([(DATABASE, &postgres.extensions)]).map_err(&invalid)?;
    let configuration = postgres::configuration(&requested, &BTreeMap::new(), None).map_err(invalid)?;
    let scope = Fingerprint::of(&(&owner.home, &owner.engine))?;
    let project = Project::new(NAMESPACE, format!("fixture.{}.{scope}", owner.session)).owned_by(owner.clone());
    let lock = lock(home, &owner.engine, &owner.session);
    let isolation = match isolation {
        Isolation::Shared if !requested.is_dedicated() => docker::Isolation::Shared { lock: &lock },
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
    Ok(Box::pin(Fixture::lease(docker, &project, &configuration, &declared, isolation)).await?)
}

fn values(fixture: &Fixture) -> Result<BTreeMap<String, String>, DeploymentError> {
    let category = ServiceKind::Resource(ResourceKind::Postgres);
    let ports = [(PORT, fixture.ports.server), (POOLER_PORT, fixture.ports.pooler)].into();
    let (login, reader) = (fixture.database.as_str(), engine_role(&fixture.database, EngineRole::Reader));
    let credentials = [(login, Credential::Password(&fixture.password)), (reader.as_str(), Credential::Password(&fixture.reader_password))].into();
    let supplied = outputs(category, &instance(category), ServiceEngine::Postgres, &ports, (login, login), &credentials)?;
    Ok(supplied.into_iter().map(|(property, value)| (property.to_string(), value.expose_secret().to_owned())).collect())
}

async fn source_root(directory: &Path, home: EngineHome<'_>) -> Result<PathBuf, DeploymentError> {
    let (working, definition) = Language::project_at(directory).await?;
    let None = definition else { return Ok(working) };
    let listed = records(home).await?;
    let projects = listed.iter().filter_map(|records| records.file_name()?.to_str()).filter(|project| !project.starts_with('.'));
    let candidates = working.ancestors().flat_map(|ancestor| {
        let digest = path_digest(ancestor);
        projects.clone().filter(move |project| project.ends_with(&digest)).map(move |project| (ancestor, project))
    });
    let folders = stream::iter(candidates).filter_map(async |(ancestor, project)| {
        let found = registered(home, project).await;
        found.map(|held| held.map(|checkout| checkout.folder).filter(|folder| *folder == *ancestor)).transpose()
    });
    let folder = pin!(folders).next().await.transpose()?;
    Ok(folder.map_or(working, PathBuf::from))
}

pub(crate) async fn describe(
    host: &Host,
    bound: NonZero<usize>,
    requests: Vec<(Address, Postgres, BTreeMap<String, String>)>,
) -> Result<Vec<Result<Vec<(String, Description)>, DeploymentError>>, DeploymentError> {
    let home = EngineHome::User(&host.home);
    let (readings, session) = (Cache::new(home.path(Location::Directory(Directory::Readings)), host.root.clone()), OnceCell::new());
    let open = async || {
        let key = LeaseKey::of_this_process().map_err(|source| DeploymentError::Session { exchange: Exchange::Hold, source })?;
        sessions::opened(host, &key).await
    };
    let described = stream::iter(requests).map(async |(subject, postgres, statements)| {
        let schema = schema(&postgres, async |folder| Ok(host.read_sql(folder).await?)).await?;
        let declared = schema.as_ref().map(CapturedSchema::declared);
        let stated = Fingerprint::of(&(&host.engine.version, &postgres, declared.map(Declaration::digest), &statements))?;
        let produce = async || {
            let (docker, owner, _) = session.get_or_init(open).await.as_ref().map_err(|unopened| DeploymentError::Reported(Report::new(unopened).to_string()))?;
            let mut fixture = database(docker, home, owner, &postgres, schema.as_ref(), Isolation::Shared).await?;
            let described = fixture.describe(statements).await.map_err(DeploymentError::from);
            let described = DeploymentError::cleaned(described, fixture.release().await.map_err(DeploymentError::from))?;
            Ok::<_, DeploymentError>(serde_json::to_vec(&described)?)
        };
        Ok(zirbana::decoding::read(&readings.get_or_insert(&stated.to_string(), &Fingerprint::of(&subject)?.to_string(), produce).await?)?)
    });
    let described = described.buffered(bound.get()).collect().await;
    session.into_inner().transpose().map(|_| described).map_err(|unopened| unopened.during("open a session for describing the queries"))
}
