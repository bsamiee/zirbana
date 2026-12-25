use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use futures::future::join_all;
use itertools::Itertools;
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
    let located = tree.locate(apps).await?.into_iter().map(|(app, file)| match file {
        Ok(file) => Ok((app, file)),
        Err(error) => Err(DeploymentError::from((app.id.name().clone(), error))),
    });
    let generated = render(host, &host.root, collected(located)?, bound).await?;
    let files = tree.write(generated.into_iter().map(|(app, path, text)| (app.id.name(), path, text))).await?;
    if !files.is_empty() {
        register(host, &checkout(backend, &host.root)).await?;
    }
    Ok(files)
}

pub(crate) async fn render<'app>(host: &Host, root: &Path, located: Vec<(&'app App, GeneratedFile)>, bound: NonZero<usize>) -> Result<Vec<(&'app App, PathBuf, String)>, DeploymentError> {
    let databases = located.iter().flat_map(|&(app, _)| {
        app.resources.iter().filter_map(move |(key, request)| if let Request::Postgres(database) = request { Some((app, key, database, database.queries.as_ref()?)) } else { None })
    });
    let read = join_all(databases.map(async |(app, key, database, folder)| {
        let source = app.source.folder().ok_or_else(|| Site::from(&app.id).keys(&["resources", key.as_ref(), "queries"]).refuse("needs an app with source files"))?;
        let directory = root.join(&*source.join(folder));
        let statements = statements(app, key, &directory).await?;
        let subject = Request::Postgres(database.clone()).address(&app.id, key);
        Ok::<_, DeploymentError>(((app.id.name(), key, directory), (subject, app.fixture(database), statements)))
    }))
    .await;
    let (named, requests): (Vec<_>, Vec<_>) = collected(read)?.into_iter().unzip();
    let described = Box::pin(describe(root, host, bound, requests)).await?;
    let described = collected(iter::zip(named, described).map(|((app, resource, directory), described)| match described {
        Ok(described) => Ok((app, resource, described)),
        Err(source) => Err(DeploymentError::QueryFiles { app: app.clone(), resource: resource.clone(), directory, source: Box::new(source) }),
    }))?;
    let queries =
        described.into_iter().flat_map(|(app, resource, described)| described.into_iter().map(move |(statement, description)| (app, Query { resource: resource.as_ref(), statement, description })));
    let queries = queries.into_group_map();
    let rendered = located.into_iter().map(|(app, file)| {
        let statements = queries.get(app.id.name()).map_or(&[][..], Vec::as_slice);
        let text =
            file.target.render_with_queries(app, statements).map_err(|source| DeploymentError::foreign(FailureClass::Refused, source).during(format!("generate SQL for app `{}`", app.id.name())))?;
        Ok((app, file.path, text))
    });
    collected(rendered)
}

fn collected<T>(outcomes: impl IntoIterator<Item = Result<T, DeploymentError>>) -> Result<Vec<T>, DeploymentError> {
    let (values, failed): (Vec<_>, Vec<_>) = outcomes.into_iter().partition_result();
    DeploymentError::all(failed).map(|()| values)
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
