use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::PathBuf;

use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use secrecy::ExposeSecret;
use validated::Validated;
use zirbana::app::App;
use zirbana::errors::Site;
use zirbana::names::Key;
use zirbana::project::Document;
use zirbana::reference::Segment;
use zirbana_configuration::queries::Query;
use zirbana_configuration::{Reader, SourceTree, Toolchain, Written};
use zirbana_postgres::PostgresError;
use zirbana_postgres::statements::Descriptions;

use crate::accounts::Secrets;
use crate::definition::values::{Unstarted, Values};
use crate::development::checkouts::register;
use crate::development::fixtures::describe;
use crate::errors::both;
use crate::host::Host;
use crate::host::ownership::checkout;
use crate::{DeploymentError, FailureClass};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn source_tree(host: &Host, bound: NonZero<usize>) -> SourceTree<'_> {
    SourceTree { root: &host.root, toolchain: Toolchain { path: Some(&host.path), compiler_root: Some(&host.root) }, bound: Some(bound), .. }
}

pub(crate) fn discovery_secrets(app: &App) -> bool { SourceTree::reader_secrets(app).next().is_some() }

pub async fn write<'app>(document: &Document, apps: impl IntoIterator<Item = &'app App>, host: &Host, bound: NonZero<usize>) -> Result<Written, DeploymentError> {
    let apps = apps.into_iter().collect::<Vec<_>>();
    let held = Secrets::application_if(document, None, host, apps.iter().copied().any(discovery_secrets)).await?;
    write_using(document, apps, host, bound, &held).await
}

pub(crate) async fn write_using<'app>(document: &Document, apps: impl IntoIterator<Item = &'app App>, host: &Host, bound: NonZero<usize>, held: &Secrets) -> Result<Written, DeploymentError> {
    let (apps, values) = (apps.into_iter().collect::<Vec<_>>(), Values { document, environment: None, secrets: &held.names });
    let mounts = apps.iter().filter(|app| discovery_secrets(app)).map(|app| {
        let [_, mounts] = values.build(app);
        Ok::<_, DeploymentError>((app.id.name(), mounts.resolve(&Unstarted)?.variables))
    });
    let mounts = mounts.collect::<Result<BTreeMap<_, _>, _>>()?;
    let located = source_tree(host, bound)
        .locate(apps, |app, id| mounts.get(app.id.name())?.get(id.as_ref()).map(ExposeSecret::expose_secret))
        .await?
        .into_iter()
        .map(|(app, reader)| reader.map(|reader| (app, reader)).map_err(|error| DeploymentError::from((app.id.name().clone(), error))));
    let (located, unlocated): (Vec<_>, Vec<_>) = located.partition_result();
    let readers = located.iter().map(|(app, reader)| (*app, reader)).collect_vec();
    let (files, ()) = both(render(host, document, &readers, bound).await, DeploymentError::all(unlocated))?;
    let written = place(host, &document.apps, files).await?;
    if !written.files.is_empty() {
        register(host, &checkout(&document.backend, &host.root)).await?;
    }
    Ok(written)
}

pub(crate) async fn place<'app>(host: &Host, declared: &[App], files: impl IntoIterator<Item = (&'app App, PathBuf, String)>) -> Result<Written, DeploymentError> {
    let writing = SourceTree { root: &host.root, .. }.write(declared, files.into_iter().map(|(app, path, text)| (app.id.name(), path, text))).await;
    let written = writing.map_err(|(app, error)| match app {
        Some(app) => DeploymentError::from((app, error)),
        None => error.into(),
    })?;
    written.removed.iter().for_each(|path| tracing::info!(path = %path.display(), "removed the generated file that no app needs"));
    written.kept.iter().for_each(|path| tracing::warn!(path = %path.display(), "no app needs the file generated here, and what your team changed or added stays"));
    Ok(written)
}

pub(crate) async fn render<'app>(host: &Host, document: &Document, readers: &[(&'app App, &Reader)], bound: NonZero<usize>) -> Result<Vec<(&'app App, PathBuf, String)>, DeploymentError> {
    let databases = readers.iter().flat_map(|&(app, _)| {
        app.resources.iter().filter_map(move |(key, request)| {
            let directory = app.source.folder()?.join(request.try_as_postgres_ref()?.queries.as_ref()?);
            Some((app, key, request.address(&app.id, key), app.fixture(request).try_as_postgres()?, directory.to_path_buf()))
        })
    });
    let read = stream::iter(databases).map(async |(app, key, subject, database, directory)| {
        let refused = |reason: String| Site::from(&app.id).keys(&["resources", key.as_ref(), "queries"]).refuse(format!("cannot be read from {}. {reason}", directory.display()));
        let statements = statements(std::sync::Arc::unwrap_or_clone(host.read_sql(&directory).await?)).map_err(refused)?;
        Ok::<_, DeploymentError>(((app.id.name(), key, directory), (subject, database, statements)))
    });
    let (databases, unread): (Vec<_>, Vec<_>) = read.buffered(bound.get()).collect::<Vec<_>>().await.into_iter().partition_result();
    let (named, requests): (Vec<_>, Vec<_>) = databases.into_iter().unzip();
    let (answers, unavailable) = Box::pin(describe(host, bound, requests)).await.map_or_else(|error| (Vec::new(), Some(error)), |answers| (answers, None));
    let (queries, refused): (Vec<_>, Vec<_>) = iter::zip(named, answers)
        .map(|((app, resource, directory), described)| {
            let (statements, refusals) = described.map_or_else(
                |error| (Vec::new(), vec![error]),
                |Descriptions { statements, refusals }| (statements, refusals.into_iter().map(|refusal| PostgresError::from(refusal).into()).collect()),
            );
            let located = move |error: DeploymentError| error.during(format!("describe the queries for `{resource}` in `{}`", directory.display())).at(Segment::App(app.clone()));
            let queries = statements.into_iter().map(move |(statement, description)| (app, Query { resource: resource.as_ref(), statement, description }));
            (queries, refusals.into_iter().map(located))
        })
        .unzip();
    let queries = queries.into_iter().flatten().into_group_map();
    let rendered = readers.iter().map(|&(app, reader)| match reader.render_with_queries(document, app, queries.get(app.id.name()).map_or(&[][..], Vec::as_slice)) {
        Ok(files) => Ok(files.into_iter().map(move |(path, text)| (app, path, text))),
        Err(refusals) => {
            let failures = refusals.into_nonempty_iter().map(|refusal| DeploymentError::foreign(FailureClass::Refused, refusal));
            Err(DeploymentError::from(failures.collect::<NEVec<_>>()).at(Segment::App(app.id.name().clone())))
        }
    });
    let (files, unfit): (Vec<_>, Vec<_>) = rendered.partition_result();
    DeploymentError::all(unread.into_iter().chain(unavailable).chain(refused.into_iter().flatten()).chain(unfit)).map(|()| files.into_iter().flatten().collect())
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
