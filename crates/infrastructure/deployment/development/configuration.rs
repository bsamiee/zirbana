use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use secrecy::ExposeSecret;
use validated::Validated;
use zirbana::app::{App, api::Api};
use zirbana::errors::Site;
use zirbana::names::{Key, Name, VariableName};
use zirbana::project::Document;
use zirbana::reference::{ProcessReference, Segment};
use zirbana_configuration::queries::Query;
use zirbana_configuration::{Interface, Reader, Variables, Written};
use zirbana_postgres::PostgresError;
use zirbana_postgres::statements::Descriptions;

use super::checkouts::{Stack, register};
use super::fixtures::describe;
use super::settings::Settings;
use crate::accounts::Secrets;
use crate::application::generated_files::{Readings, discovery_secrets, place, render, source_tree};
use crate::definition::values::{Program, Unstarted, Values};
use crate::errors::both;
use crate::host::Host;
use crate::host::ownership::checkout;
use crate::host::paths::EngineHome;
use crate::{DeploymentError, FailureClass};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILES]

pub async fn write<'app>(document: &Document, apps: impl IntoIterator<Item = &'app App>, host: &Host, bound: NonZero<usize>) -> Result<Written, DeploymentError> {
    let apps = apps.into_iter().collect::<Vec<_>>();
    let secrets = Secrets::application_if(document, None, host, apps.iter().copied().any(discovery_secrets)).await?;
    let refreshed = refresh(document, &apps, host, bound).await;
    let described = interfaces(document, host, bound, |process| apps.iter().any(|app| app.id == process.app || app.calls(process))).await;
    let called = described.0.iter().filter(|(process, _)| document.callers(process).next().is_some());
    called.for_each(|(process, interface)| interface.omissions().iter().for_each(|omission| tracing::warn!(%process, "{omission}")));
    let (written, refreshed) = both(write_using(document, apps, described, host, bound, &secrets).await, refreshed)?;
    Ok(Written { refreshed, ..written })
}

async fn refresh(document: &Document, apps: &[&App], host: &Host, bound: NonZero<usize>) -> Result<Vec<PathBuf>, DeploymentError> {
    let unsupplied = BTreeMap::new();
    let programs = printing(apps, Values { document, environment: None, secrets: &unsupplied });
    if programs.is_empty() {
        return Ok(Vec::new());
    }
    let shell = Secrets::application_if(document, None, host, programs.iter().any(|(_, program)| program.requirements().next().is_some())).await?;
    let settings = Settings::read(EngineHome::User(&host.home), &Stack::checkout(document, host).project.name).await?;
    let (_, held) = settings.resolve(document, &shell, Timestamp::MAX);
    let variables = printing(apps, Values { document, environment: None, secrets: &held.names }).into_iter().map(|(process, program)| {
        let read = program.inputs().iter().map(|input| program.content(input, &Unstarted).map(|content| (input.name(), content)).map_err(|_| input.name()));
        let (known, missing): (Vec<_>, _) = read.partition_result();
        let supplied = known.into_iter().filter_map(|(name, content)| Some((name, str::from_utf8(content?.expose_secret()).ok()?.to_owned()))).collect();
        (process, Variables { supplied, missing })
    });
    let variables = variables.collect::<BTreeMap<_, _>>();
    let printed = source_tree(host, bound).refresh_interfaces(apps.iter().copied(), |process| variables.get(process).cloned().unwrap_or_default()).await.into_iter();
    let refreshed = printed.map(|(process, printed)| printed.map_err(|error| DeploymentError::from((process.app.name().clone(), error))));
    DeploymentError::collected(refreshed).map(|refreshed| refreshed.into_iter().flatten().collect())
}

fn printing<'held>(apps: &[&App], values: Values<'held>) -> Vec<(ProcessReference, Program<'held>)> {
    let printed = apps.iter().flat_map(|app| app.processes().map(move |process| (*app, process))).filter(|(_, (_, process))| matches!(process.api, Some(Api::Openapi { print: Some(_), .. })));
    printed.map(|(app, (name, process))| (ProcessReference { app: app.id.clone(), process: name.clone() }, values.command(app, Some((name, process))))).collect()
}

pub(crate) async fn write_using<'app>(
    document: &Document,
    apps: impl IntoIterator<Item = &'app App>,
    (interfaces, undescribed): (Vec<(ProcessReference, Interface)>, Vec<DeploymentError>),
    host: &Host,
    bound: NonZero<usize>,
    secrets: &Secrets,
) -> Result<Written, DeploymentError> {
    let apps = apps.into_iter().collect::<Vec<_>>();
    let values = Values { document, environment: None, secrets: &secrets.names };
    let mounts = apps.iter().filter(|app| discovery_secrets(app)).map(|app| {
        let [_, mounts] = values.build(app);
        Ok::<_, DeploymentError>((app.id.name(), mounts.resolve(&Unstarted)?.variables))
    });
    let mounts = mounts.collect::<Result<BTreeMap<_, _>, _>>()?;
    let secret = |app: &App, id: &VariableName| mounts.get(app.id.name())?.get(id.as_ref()).map(ExposeSecret::expose_secret);
    let located = source_tree(host, bound).locate(apps, secret).await?.into_iter();
    let located = located.map(|(app, reader)| reader.map(|reader| (app, reader)).map_err(|error| DeploymentError::from((app.id.name().clone(), error))));
    let (located, unlocated): (Vec<_>, Vec<_>) = located.partition_result();
    let readers = located.iter().map(|(app, reader)| (*app, reader)).collect_vec();
    let (readings, unread) = readings(host, &readers, interfaces, bound, secret).await;
    let (files, ()) = both(render(document, &readers, &readings), DeploymentError::all(unlocated.into_iter().chain(undescribed).chain(unread)))?;
    let written = place(host, &document.apps, files).await?;
    if !written.files.is_empty() {
        register(host, &checkout(&document.backend, &host.root)).await?;
    }
    Ok(written)
}

// --- [DESCRIPTIONS]

pub(crate) async fn interfaces(document: &Document, host: &Host, bound: NonZero<usize>, is_read: impl Fn(&ProcessReference) -> bool) -> (Vec<(ProcessReference, Interface)>, Vec<DeploymentError>) {
    let is_described = |app: &&App| app.processes().any(|(name, process)| process.api.is_some() && is_read(&ProcessReference { app: app.id.clone(), process: name.clone() }));
    let described = source_tree(host, bound).interfaces(document.apps.iter().filter(is_described)).await.into_iter();
    let described = described.filter(|(process, _)| is_read(process)).map(|(process, interface)| match interface {
        Ok(interface) => Ok((process, interface)),
        Err(error) => Err(DeploymentError::foreign(FailureClass::Refused, error).at(&process)),
    });
    described.partition_result()
}

pub(crate) async fn readings<'app, 'secret>(
    host: &Host,
    readers: &[(&'app App, &Reader)],
    interfaces: Vec<(ProcessReference, Interface)>,
    bound: NonZero<usize>,
    secret: impl Fn(&App, &VariableName) -> Option<&'secret str>,
) -> (Readings<'app>, Vec<DeploymentError>) {
    let tree = source_tree(host, bound);
    let ((queries, undescribed), generated) = tokio::join!(queries(host, readers, bound), tree.stubs(readers, &interfaces, secret));
    let generated = generated.into_iter().map(|(app, process, files)| match files {
        Ok(files) => Ok((app.id.name(), (process, files))),
        Err(error) => Err(DeploymentError::from((app.id.name().clone(), error))),
    });
    let (stubs, ungenerated): (Vec<_>, Vec<_>) = generated.partition_result();
    (Readings { queries, interfaces, stubs: stubs.into_iter().into_group_map() }, undescribed.into_iter().chain(ungenerated).collect())
}

async fn queries<'app>(host: &Host, readers: &[(&'app App, &Reader)], bound: NonZero<usize>) -> (HashMap<&'app Name, Vec<Query<'app>>>, Vec<DeploymentError>) {
    let databases = readers.iter().flat_map(|&(app, _)| {
        app.resources.iter().filter_map(move |(key, request)| {
            let directory = app.source.folder()?.join(request.try_as_postgres_ref()?.queries.as_ref()?);
            Some((app, key, request.address(&app.id, key), app.fixture(request).try_as_postgres()?, directory.to_path_buf()))
        })
    });
    let read = stream::iter(databases).map(async |(app, key, subject, database, directory)| {
        let refused = |reason: String| Site::from(&app.id).keys(&["resources", key.as_ref(), "queries"]).refuse(format!("cannot be read from {}. {reason}", directory.display()));
        let statements = statements(Arc::unwrap_or_clone(host.read_sql(&directory).await?)).map_err(refused)?;
        Ok::<_, DeploymentError>(((app.id.name(), key, directory), (subject, database, statements)))
    });
    let (databases, unread): (Vec<_>, Vec<_>) = read.buffered(bound.get()).collect::<Vec<_>>().await.into_iter().partition_result();
    let (named, requests): (Vec<_>, Vec<_>) = databases.into_iter().unzip();
    let (answers, unavailable) = Box::pin(describe(host, bound, requests)).await.map_or_else(|error| (Vec::new(), Some(error)), |answers| (answers, None));
    let (queries, refused): (Vec<_>, Vec<_>) = iter::zip(named, answers)
        .map(|((app, resource, directory), described)| {
            let (statements, failures) = described.map_or_else(
                |error| (Vec::new(), vec![error]),
                |Descriptions { statements, rejections }| (statements, rejections.into_iter().map(|rejection| PostgresError::from(rejection).into()).collect()),
            );
            let located = move |error: DeploymentError| error.during(format!("describe the queries for `{resource}` in `{}`", directory.display())).at(Segment::App(app.clone()));
            let queries = statements.into_iter().map(move |description| (app, Query { resource: resource.as_ref(), description }));
            (queries, failures.into_iter().map(located))
        })
        .unzip();
    (queries.into_iter().flatten().into_group_map(), unread.into_iter().chain(unavailable).chain(refused.into_iter().flatten()).collect())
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
