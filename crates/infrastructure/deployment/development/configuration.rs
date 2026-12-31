use core::num::NonZero;
use std::collections::{BTreeMap, HashMap};
use std::error::Report;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use secrecy::ExposeSecret;
use sqlx::{ConnectOptions, postgres::PgConnectOptions};
use tokio::sync::OnceCell;
use validated::Validated;
use zirbana::app::{App, api::Api};
use zirbana::errors::Site;
use zirbana::literal;
use zirbana::names::{Key, Name, VariableName};
use zirbana::project::Document;
use zirbana::reference::{ProcessReference, Segment};
use zirbana::resource::Request;
use zirbana::resource::connection::Property;
use zirbana::resource::postgres::Postgres;
use zirbana_configuration::queries::Query;
use zirbana_configuration::{Inputs, Interface, Reader, Variables, Written};
use zirbana_filesystem::Cache;
use zirbana_postgres::PostgresError;
use zirbana_postgres::statements::{Description, Descriptions};
use zirbana_state::records::Fingerprint;

use super::fixtures::{Isolation, LocalServices, ResourceRequest};
use super::sessions::{LeaseRequest, ResourceValues, SessionProcess};
use super::settings::Settings;
use crate::accounts::Secrets;
use crate::application::generated_files::{discovery_secrets, place, source_tree};
use crate::definition::values::{Program, Unstarted, Values};
use crate::errors::both;
use crate::host::Host;
use crate::host::docker::LocalEngine;
use crate::host::paths::{EngineHome, Location};
use crate::operator::Context;
use crate::{DeploymentError, FailureClass};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILES]

impl Context<'_> {
    pub async fn generate<'app>(&self, apps: impl IntoIterator<Item = &'app App>) -> Result<Written, DeploymentError> {
        let apps = apps.into_iter().collect::<Vec<_>>();
        let generating = async || {
            let secrets = Secrets::application_if(self.document, None, self.host, apps.iter().copied().any(discovery_secrets)).await?;
            let context = self.clone().with_secrets(secrets);
            let refreshed = self.refresh(&apps).await;
            let described = interfaces(self.document, self.host, self.run.parallel, |process| apps.iter().any(|app| app.id == process.app || app.calls(process))).await;
            let called = described.iter().flatten().filter(|(process, _)| self.document.callers(process).next().is_some());
            called.for_each(|(process, interface)| interface.omissions().iter().for_each(|omission| tracing::warn!(%process, "{omission}")));
            let advise = |app: &App, config: &Path| {
                let config = config.display();
                tracing::warn!(app = %app.id, "`{config}` checks JavaScript and refuses imports of the generated `.ts` files. Set `allowImportingTsExtensions` to true in its `compilerOptions`");
            };
            let (written, refreshed) = both(context.write_readers(&apps, described, advise).await, refreshed)?;
            Ok::<_, DeploymentError>(Written { refreshed, ..written })
        };
        self.run.bounded(generating).await
    }

    pub(super) async fn application_secrets(&self, is_read: bool) -> Result<Secrets, DeploymentError> {
        let shell = Secrets::application_if(self.document, None, self.host, is_read).await?;
        let settings = Settings::read(self.home(), &self.project.name).await?;
        Ok(settings.resolve(self.document, &shell, Timestamp::MAX).1)
    }

    async fn refresh(&self, apps: &[&App]) -> Result<Vec<PathBuf>, DeploymentError> {
        let programs = printing(apps, self.values());
        if programs.is_empty() {
            return Ok(Vec::new());
        }
        let secrets = self.application_secrets(programs.iter().any(|(_, program)| program.requirements().next().is_some())).await?;
        let supplied = self.clone().with_secrets(secrets);
        let variables = printing(apps, supplied.values()).into_iter().map(|(process, program)| {
            let read = program.inputs().iter().map(|input| program.content(input, &Unstarted).map(|content| (input.name(), content)).map_err(|_| input.name()));
            let (known, missing): (Vec<_>, _) = read.partition_result();
            let supplied = known.into_iter().filter_map(|(name, content)| Some((name, str::from_utf8(content?.expose_secret()).ok()?.to_owned()))).collect();
            (process, Variables { supplied, missing })
        });
        let variables = variables.collect::<BTreeMap<_, _>>();
        let printed = source_tree(self.host, self.run.parallel).refresh_interfaces(apps.iter().copied(), |process| variables.get(process).cloned().unwrap_or_default()).await;
        let refreshed = printed.into_iter().map(|(process, printed)| printed.map_err(|error| DeploymentError::from((process.app.name().clone(), error))));
        DeploymentError::collected(refreshed).map(|refreshed| refreshed.into_iter().flatten().collect())
    }

    pub(super) async fn write_readers(&self, apps: &[&App], described: Vec<Result<(ProcessReference, Interface), DeploymentError>>, advise: impl Fn(&App, &Path)) -> Result<Written, DeploymentError> {
        let values = self.values();
        let mounts = apps.iter().filter(|app| discovery_secrets(app)).map(|app| {
            let [_, mounts] = values.build(app);
            Ok::<_, DeploymentError>((app.id.name(), mounts.resolve(&Unstarted)?.variables))
        });
        let mounts = mounts.collect::<Result<BTreeMap<_, _>, _>>()?;
        let secret = |app: &App, id: &VariableName| mounts.get(app.id.name())?.get(id.as_ref()).map(ExposeSecret::expose_secret);
        let located = source_tree(self.host, self.run.parallel).locate(apps.iter().copied(), secret).await?.into_iter();
        let located = located.map(|(app, reader)| reader.map(|reader| (app, reader)).map_err(|error| DeploymentError::from((app.id.name().clone(), error))));
        let (located, unlocated): (Vec<_>, Vec<_>) = located.partition_result();
        let readers = located.iter().map(|(app, reader)| (*app, reader)).collect_vec();
        readers.iter().for_each(|(app, reader)| reader.incomplete_config.iter().for_each(|config| advise(app, config)));
        let rendered = render(self.document, self.host, self.run.parallel, &readers, described, secret).await;
        let (files, ()) = both(rendered, DeploymentError::all(unlocated))?;
        let written = place(self.host, &self.document.apps, files).await?;
        if !written.files.is_empty() {
            self.register().await?;
        }
        Ok(written)
    }
}

fn printing<'held>(apps: &[&App], values: Values<'held>) -> Vec<(ProcessReference, Program<'held>)> {
    let printed = apps.iter().flat_map(|app| app.processes().map(move |process| (*app, process))).filter(|(_, (_, process))| matches!(process.api, Some(Api::Openapi { print: Some(_), .. })));
    printed.map(|(app, (name, process))| (ProcessReference { app: app.id.clone(), process: name.clone() }, values.command(app, Some((name, process))))).collect()
}

// --- [READERS]

pub(crate) async fn interfaces(document: &Document, host: &Host, bound: NonZero<usize>, is_read: impl Fn(&ProcessReference) -> bool) -> Vec<Result<(ProcessReference, Interface), DeploymentError>> {
    let is_described = |app: &&App| app.processes().any(|(name, process)| process.api.is_some() && is_read(&ProcessReference { app: app.id.clone(), process: name.clone() }));
    let described = source_tree(host, bound).interfaces(document.apps.iter().filter(is_described)).await.into_iter();
    let described = described.filter(|(process, _)| is_read(process)).map(|(process, interface)| match interface {
        Ok(interface) => Ok((process, interface)),
        Err(error) => Err(DeploymentError::foreign(FailureClass::Refused, error).at(&process)),
    });
    described.collect()
}

pub(crate) async fn render<'app, 'secret>(
    document: &Document,
    host: &Host,
    bound: NonZero<usize>,
    readers: &[(&'app App, &Reader)],
    described: Vec<Result<(ProcessReference, Interface), DeploymentError>>,
    secret: impl Fn(&App, &VariableName) -> Option<&'secret str>,
) -> Result<Vec<(&'app App, PathBuf, String)>, DeploymentError> {
    let (interfaces, undescribed): (Vec<_>, Vec<_>) = described.into_iter().partition_result();
    let tree = source_tree(host, bound);
    let ((queries, unread), stubs) = tokio::join!(queries(host, readers, bound), tree.stubs(readers, &interfaces, secret));
    let stubs = stubs.into_iter().map(|(app, process, files)| match files {
        Ok(files) => Ok((app.id.name(), (process, files))),
        Err(error) => Err(DeploymentError::from((app.id.name().clone(), error))),
    });
    let (stubs, ungenerated): (Vec<_>, Vec<_>) = stubs.partition_result();
    let stubs = stubs.into_iter().into_group_map();
    let rendered = readers.iter().map(|&(app, reader)| {
        let name = app.id.name();
        let inputs = Inputs { queries: queries.get(name).map_or(&[][..], Vec::as_slice), interfaces: &interfaces, stubs: stubs.get(name).map_or(&[][..], Vec::as_slice) };
        let files = reader.render(document, app, inputs).map_err(|refusals| {
            let failures = refusals.into_nonempty_iter().map(|refusal| DeploymentError::foreign(FailureClass::Refused, refusal));
            DeploymentError::from(failures.collect::<NEVec<_>>()).at(Segment::App(name.clone()))
        });
        files.map(|files| files.into_iter().map(move |(path, text)| (app, path, text)))
    });
    let (files, unrendered): (Vec<_>, Vec<_>) = rendered.partition_result();
    DeploymentError::all(unrendered.into_iter().chain(undescribed).chain(unread).chain(ungenerated)).map(|()| files.into_iter().flatten().collect())
}

// --- [QUERIES]

async fn queries<'app>(host: &Host, readers: &[(&'app App, &Reader)], bound: NonZero<usize>) -> (HashMap<&'app Name, Vec<Query<'app>>>, Vec<DeploymentError>) {
    let (home, opened) = (EngineHome::User(&host.home), OnceCell::new());
    let connect = async || {
        let connecting = async { Ok::<_, DeploymentError>(SessionProcess::connect(&host.home, &host.engine, &LocalEngine::find(home)?.connect().await?).await?) };
        connecting.await.map_err(|failure| Arc::new(failure.during("open a session for describing the queries")))
    };
    let readings = Cache::new(home.path(Location::Descriptions), host.root.clone());
    let databases = readers.iter().flat_map(|&(app, _)| {
        app.resources.iter().filter_map(move |(key, request)| {
            let directory = app.source.folder()?.join(request.try_as_postgres_ref()?.queries.as_ref()?);
            Some((app, key, request.address(&app.id, key), app.fixture(request).try_as_postgres()?, directory.to_path_buf()))
        })
    });
    let described = stream::iter(databases).map(async |(app, key, subject, database, directory)| {
        let refused = |reason: String| Site::from(&app.id).keys(&["resources", key.as_ref(), "queries"]).refuse(format!("cannot be read from {}. {reason}", directory.display()));
        let statements = statements(Arc::unwrap_or_clone(host.read_sql(&directory).await?)).map_err(refused)?;
        let structure = OptionFuture::from(database.structure.as_ref().map(|structure| host.read_sql(&structure.folder))).await.transpose()?;
        let stated = Fingerprint::of(&(&host.engine.version, &database, structure.as_deref(), &statements))?;
        let produce = async || {
            let process = opened.get_or_init(connect).await.as_ref().map_err(|unopened| DeploymentError::from(Arc::clone(unopened)))?;
            let described = describe(process, host, database, statements).await;
            described.map_err(|failure| failure.during(format!("describe the queries for `{key}` in `{}`", directory.display())).at(Segment::App(app.id.name().clone())))
        };
        let descriptions = readings.get_or_insert(&stated.to_string(), &Fingerprint::of(&subject)?.to_string(), produce).await?;
        let descriptions = zirbana::decoding::read::<Vec<Description>>(&descriptions)?;
        Ok::<_, DeploymentError>(descriptions.into_iter().map(|description| (app.id.name(), Query { resource: key.as_ref(), description })).collect::<Vec<_>>())
    });
    let (queries, failures): (Vec<_>, Vec<_>) = described.buffered(bound.get()).collect::<Vec<_>>().await.into_iter().partition_result();
    (queries.into_iter().flatten().into_group_map(), failures.into_iter().unique_by(|failure| Report::new(failure).to_string()).collect())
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

async fn describe(process: &SessionProcess<'_>, host: &Host, database: Postgres, statements: BTreeMap<String, String>) -> Result<Vec<u8>, DeploymentError> {
    const LIMIT: &str = "15s";
    let (app, key) = (literal!(Name, "queries"), literal!(Key, "described"));
    let resources = BTreeMap::from([(app.clone(), BTreeMap::from([(key.clone(), Request::Postgres(database))]))]);
    let request = LeaseRequest::Fixture(ResourceRequest::new(host.root.clone(), resources, Isolation::Shared, LocalServices::default())?);
    let (lease, ResourceValues { connections, .. }) = process.lease(&request, "lease a database").await?;
    let describing = async {
        let url = connections.get(&app, &key).and_then(|connection| connection.loopback.get(&Property::Url));
        let url = url.ok_or(DeploymentError::Unresolved("the address of the database that describes the queries"))?;
        let options = url.parse::<PgConnectOptions>().map_err(PostgresError::from)?.options([("statement_timeout", LIMIT), ("lock_timeout", LIMIT)]);
        let mut connection = options.connect().await.map_err(PostgresError::from)?;
        let Descriptions { statements, rejections } = zirbana_postgres::statements::describe(&mut connection, statements).await?;
        sqlx::Connection::close(connection).await.map_err(PostgresError::from)?;
        DeploymentError::all(rejections.into_iter().map(|rejection| PostgresError::from(rejection).into()))?;
        Ok(serde_json::to_vec(&statements)?)
    };
    let described = describing.await;
    DeploymentError::cleaned(described, lease.release().await.map_err(DeploymentError::from))
}
