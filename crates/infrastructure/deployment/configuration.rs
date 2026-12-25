use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use futures::future::join_all;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use zirbana::app::App;
use zirbana::errors::Site;
use zirbana::names::{Key, Name};
use zirbana::resource::Request;
use zirbana_configuration::queries::Query;
use zirbana_configuration::{GeneratedFile, SourceTree, Toolchain};
use zirbana_postgres::schema::read;

use crate::development::checkouts::register;
use crate::development::fixtures::describe;
use crate::host::{Host, processors};
use crate::ownership::checkout;
use crate::{DeploymentError, FailureClass};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn source_tree<'root>(host: &'root Host, root: &'root Path, bound: NonZero<usize>) -> SourceTree<'root> {
    SourceTree { root, toolchain: Toolchain { path: Some(&host.path), compiler_root: Some(&host.root) }, bound: Some(bound) }
}

pub async fn write<'app>(backend: &Name, apps: impl IntoIterator<Item = &'app App>, host: &Host) -> Result<Vec<PathBuf>, DeploymentError> { write_bounded(backend, apps, host, processors()).await }

pub(crate) async fn write_bounded<'app>(backend: &Name, apps: impl IntoIterator<Item = &'app App>, host: &Host, bound: NonZero<usize>) -> Result<Vec<PathBuf>, DeploymentError> {
    let tree = source_tree(host, &host.root, bound);
    let (located, failed): (Vec<_>, Vec<_>) = tree.locate(apps).await?.into_iter().partition_map(|(app, file)| match file {
        Ok(file) => Either::Left((app, file)),
        Err(error) => Either::Right(DeploymentError::from((app.id.name().clone(), error))),
    });
    DeploymentError::all(failed)?;
    let rendering = stream::iter(&located).map(async |(app, file)| Ok::<_, DeploymentError>((app.id.name(), &file.path, render(host, &host.root, app, file).await?)));
    let files = tree.write(rendering.buffered(bound.get()).try_collect::<Vec<_>>().await?).await?;
    if !files.is_empty() {
        register(host, &checkout(backend, &host.root)).await?;
    }
    Ok(files)
}

pub(crate) async fn render(host: &Host, root: &Path, app: &App, file: &GeneratedFile) -> Result<String, DeploymentError> {
    let databases = app.resources.iter().filter_map(|(key, request)| if let Request::Postgres(database) = request { Some((key, database, database.queries.as_ref()?)) } else { None });
    let described = join_all(databases.map(async |(key, database, folder)| {
        let within = app.source.folder().ok_or_else(|| Site::from(&app.id).keys(&["resources", key.as_ref(), "queries"]).refuse("needs an app with source files"))?;
        let directory = root.join(&*within.join(folder));
        let statements = statements(app, key, &directory).await?;
        let subject = Request::Postgres(database.clone()).address(&app.id, key);
        let described = Box::pin(describe(root, host, &subject, &app.fixture(database), statements)).await;
        let described = described.map_err(|source| DeploymentError::QueryFiles { app: app.id.name().clone(), resource: key.clone(), directory, source: Box::new(source) })?;
        Ok::<_, DeploymentError>(described.into_iter().map(|(statement, description)| Query { resource: key.as_ref(), statement, description }).collect::<Vec<_>>())
    }));
    let queries = described.await.into_iter().flatten_ok().collect::<Result<Vec<_>, _>>()?;
    file.target.render_with_queries(app, &queries).map_err(|source| DeploymentError::foreign(FailureClass::Refused, source).during(format!("generate SQL for app `{}`", app.id.name())))
}

async fn statements(app: &App, resource: &Key, directory: &Path) -> Result<BTreeMap<String, String>, DeploymentError> {
    let files = read(directory).await?;
    let invalid =
        |reason: String| DeploymentError::from(Site::from(&app.id).keys(&["resources", resource.as_ref(), "queries"]).refuse(format!("cannot be read from {}. {reason}", directory.display())));
    if files.is_empty() {
        return Err(invalid("Expected a SQL file for each named query".to_owned()));
    }
    files
        .into_iter()
        .map(|(path, bytes)| {
            let name = path
                .to_str()
                .and_then(|file| file.strip_suffix(".sql"))
                .and_then(|stem| stem.parse::<Key>().ok())
                .ok_or_else(|| invalid(format!("Name {} with an app key followed by .sql", path.display())))?;
            let text = String::from_utf8(bytes).map_err(|error| invalid(format!("Cannot decode {} as UTF-8. {error}", path.display())))?;
            Ok((name.to_string(), text))
        })
        .collect()
}
