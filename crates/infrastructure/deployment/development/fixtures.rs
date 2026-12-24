use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::OptionFuture;
use secrecy::SecretString;
use zirbana::hosting::ServiceKind;
use zirbana::resource::Request;
use zirbana::resource::connection::Property;
use zirbana_docker::{Docker, projects};
use zirbana_leases::{Isolation, LeaseRequest};
use zirbana_placement::catalog::{ServiceEngine, instance};
use zirbana_placement::connection::{Connection, outputs};
use zirbana_placement::postgres::{POOLER_PORT, PORT, installation};
use zirbana_postgres::docker::{self, Fixture, FixtureDatabase};
use zirbana_postgres::schema::read;

use crate::host::paths::{Directory, EngineHome, Location, path_digest};
use crate::services::postgres::schemas::SchemaInput;
use crate::services::postgres::{self, InstalledServer, RESERVED_SCHEMAS, requested_extensions, written};
use crate::{DeploymentError, ownership};

// --- [VALUES] --------------------------------------------------------------------------

const DATABASE: &str = "fixture";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn lease(docker: &Docker, home: EngineHome<'_>, owner: &projects::Owner, root: &Path, asked: LeaseRequest<Request>) -> Result<Fixture, DeploymentError> {
    let postgres = match &asked.request {
        Request::Postgres(postgres) => postgres,
        other => return Err(DeploymentError::Unsupported { target: instance(other.into()), reason: format!("this engine makes no fixture of a {} yet", ServiceKind::from(other)) }),
    };
    let name = instance(ServiceKind::RelationalDatabase);
    let invalid = postgres::invalid(&name);
    let files = OptionFuture::from(postgres.structure.as_ref().map(async |structure| read(&root.join(&*structure.folder)).await.map(|files| SchemaInput::new(Arc::new(files), structure))))
        .await
        .transpose()?;
    let requested = installation([(DATABASE, &postgres.extensions)]).map_err(&invalid)?;
    let installed = InstalledServer::new(&requested, &BTreeMap::new(), (None, 1)).map_err(invalid)?;
    let project = ownership::fixture(owner.clone());
    let lock = home.path(Location::FixtureLock { instance: &project.name });
    let isolation = match asked.instance {
        Isolation::Shared if !requested.dedicated() => docker::Isolation::Shared { lock: &lock },
        _ => docker::Isolation::Exclusive,
    };
    let (extensions, settings) = (requested_extensions(&postgres.extensions), written(&postgres.settings));
    let declared = FixtureDatabase {
        name: DATABASE,
        extensions: &extensions,
        settings: &settings,
        schema: files.as_ref().map(SchemaInput::declared),
        reserved_schemas: RESERVED_SCHEMAS,
        reserved_connections: postgres.limits.reserved_connections,
        temp_file_percent: postgres.limits.temp_file_percent,
    };
    Ok(Box::pin(Fixture::lease(docker, &project, &installed.configuration(), &declared, isolation)).await?)
}

pub(crate) fn connection(fixture: &Fixture) -> Result<Vec<(Property, SecretString)>, DeploymentError> {
    let category = ServiceKind::RelationalDatabase;
    let ports = [(PORT, fixture.ports.server), (POOLER_PORT, fixture.ports.pooler)].into();
    let connection = Connection::Database { native_name: &fixture.database, password: &fixture.password, reader: &fixture.reader_password };
    Ok(outputs(connection, category, &instance(category), ServiceEngine::Postgres, &ports)?)
}

pub(crate) async fn source_root(home: &Path) -> io::Result<PathBuf> {
    let home = home.to_owned();
    tokio::task::spawn_blocking(move || {
        let working = fs_err::canonicalize(".")?;
        let layout = EngineHome::User(&home);
        let checkouts = match fs_err::read_dir(layout.path(Location::Directory(Directory::Checkouts))) {
            Err(absent) if absent.kind() == io::ErrorKind::NotFound => Vec::new(),
            listed => listed?.map(|entry| entry.map(|entry| entry.file_name())).collect::<io::Result<Vec<_>>>()?,
        };
        for ancestor in working.ancestors() {
            let digest = path_digest(ancestor);
            let projects = checkouts.iter().filter_map(|name| name.to_str()).filter(|name| name.ends_with(&digest));
            for project in projects {
                match fs_err::read(layout.path(Location::CheckoutFolder { project })) {
                    Ok(bytes) if bytes == ancestor.as_os_str().as_encoded_bytes() => return Ok(ancestor.to_owned()),
                    Ok(_) => (),
                    Err(absent) if matches!(absent.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => (),
                    Err(failure) => return Err(failure),
                }
            }
        }
        Ok(working)
    })
    .await
    .map_err(io::Error::from)?
}
