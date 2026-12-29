use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use futures::{StreamExt, stream};
use itertools::Itertools;
use secrecy::ExposeSecret;
use validated::Validated;
use zirbana::app::App;
use zirbana::errors::Site;
use zirbana::names::Key;
use zirbana::project::Document;
use zirbana::resource::Request;
use zirbana_configuration::queries::Query;
use zirbana_configuration::{SourceTree, Target, Toolchain, Written};

use crate::accounts::Secrets;
use crate::development::checkouts::register;
use crate::development::fixtures::describe;
use crate::host::Host;
use crate::ownership::checkout;
use crate::{DeploymentError, FailureClass};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn source_tree(host: &Host, bound: NonZero<usize>) -> SourceTree<'_> {
    SourceTree { root: &host.root, toolchain: Toolchain { path: Some(&host.path), compiler_root: Some(&host.root) }, bound: Some(bound), .. }
}

pub(crate) fn discovery_secrets(app: &App) -> bool { !SourceTree::reader_secrets(app).is_empty() }

pub async fn write<'app>(document: &Document, apps: impl IntoIterator<Item = &'app App>, host: &Host, bound: NonZero<usize>) -> Result<Written, DeploymentError> {
    let apps = apps.into_iter().collect::<Vec<_>>();
    let held = Secrets::application_if(document, None, host, apps.iter().copied().any(discovery_secrets)).await?;
    write_using(document, apps, host, bound, &held).await
}

pub(crate) async fn write_using<'app>(document: &Document, apps: impl IntoIterator<Item = &'app App>, host: &Host, bound: NonZero<usize>, held: &Secrets) -> Result<Written, DeploymentError> {
    let located = source_tree(host, bound)
        .locate(apps, |name| held.names.get(name.as_ref()).map(ExposeSecret::expose_secret))
        .await?
        .into_iter()
        .map(|(app, file)| file.map(|file| (app, file)).map_err(|error| DeploymentError::from((app.id.name().clone(), error))));
    let located = collected(located)?;
    let render = renderer(host, located.iter().map(|(app, _)| *app), bound).await?;
    let generated = collected(located.iter().map(|(app, file)| Ok((*app, file.path.as_path(), render(app, file.target)?))))?;
    let written = place(host, &document.apps, generated).await?;
    if !written.files.is_empty() {
        register(host, &checkout(&document.backend, &host.root)).await?;
    }
    Ok(written)
}

pub(crate) async fn place<'app>(host: &Host, declared: &[App], files: impl IntoIterator<Item = (&'app App, &'app Path, String)>) -> Result<Written, DeploymentError> {
    let writing = SourceTree { root: &host.root, .. }.write(declared, files.into_iter().map(|(app, path, text)| (app.id.name(), path, text))).await;
    let written = writing.map_err(|(app, error)| match app {
        Some(app) => DeploymentError::from((app, error)),
        None => error.into(),
    })?;
    written.removed.iter().for_each(|path| tracing::info!(path = %path.display(), "removed the generated file that no app needs"));
    written.kept.iter().for_each(|path| tracing::warn!(path = %path.display(), "no app needs the file generated here, and what your team changed or added stays"));
    Ok(written)
}

pub(crate) async fn renderer<'app>(host: &Host, apps: impl IntoIterator<Item = &'app App>, bound: NonZero<usize>) -> Result<impl Fn(&App, Target) -> Result<String, DeploymentError>, DeploymentError> {
    let databases = apps.into_iter().flat_map(|app| {
        app.resources.iter().filter_map(move |(key, request)| match request {
            Request::Postgres(database) => {
                let queries = database.queries.as_ref()?;
                let directory = app.source.folder()?.join(queries);
                Some((app, key, request.address(&app.id, key), database, directory.to_path_buf()))
            }
            _ => None,
        })
    });
    let read = stream::iter(databases).map(async |(app, key, subject, database, directory)| {
        let refused = |reason: String| Site::from(&app.id).keys(&["resources", key.as_ref(), "queries"]).refuse(format!("cannot be read from {}. {reason}", directory.display()));
        let statements = statements(std::sync::Arc::unwrap_or_clone(host.read_sql(&directory).await?)).map_err(refused)?;
        Ok::<_, DeploymentError>(((app.id.name(), key, directory), (subject, app.fixture(database), statements)))
    });
    let (named, requests): (Vec<_>, Vec<_>) = collected(read.buffered(bound.get()).collect::<Vec<_>>().await)?.into_iter().unzip();
    let described = Box::pin(describe(host, bound, requests)).await?;
    let queries = collected(iter::zip(named, described).map(|((app, resource, directory), described)| {
        let described = described.map_err(|source| DeploymentError::QueryFiles { app: app.clone(), resource: resource.clone(), directory, source: Box::new(source) })?;
        Ok(described.into_iter().map(move |(statement, description)| (app, Query { resource: resource.as_ref(), statement, description })))
    }))?;
    let queries = queries.into_iter().flatten().into_group_map();
    Ok(move |app: &App, target: Target| {
        let statements = queries.get(app.id.name()).map_or(&[][..], Vec::as_slice);
        target.render_with_queries(app, statements).map_err(|source| DeploymentError::foreign(FailureClass::Refused, source).during(format!("generate SQL for app `{}`", app.id.name())))
    })
}

fn collected<T>(outcomes: impl IntoIterator<Item = Result<T, DeploymentError>>) -> Result<Vec<T>, DeploymentError> {
    let (values, failed): (Vec<_>, Vec<_>) = outcomes.into_iter().partition_result();
    DeploymentError::all(failed).map(|()| values)
}

fn statements(files: BTreeMap<PathBuf, Vec<u8>>) -> Result<BTreeMap<String, String>, String> {
    (!files.is_empty()).ok_or_else(|| "Expected a SQL file for each named query".to_owned())?;
    let named = files.into_iter().map(|(path, bytes)| {
        let name = path.to_str().and_then(|file| file.strip_suffix(".sql")?.parse::<Key>().ok()).ok_or_else(|| format!("Name {} with an app key followed by .sql", path.display()))?;
        let text = String::from_utf8(bytes).map_err(|error| format!("Cannot decode {} as UTF-8. {error}", path.display()))?;
        Ok((name.to_string(), text))
    });
    named.collect::<Validated<_, String>>().ok().map_err(|refused| refused.iter().join(". "))
}
