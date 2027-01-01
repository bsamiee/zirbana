use core::num::NonZero;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use secrecy::ExposeSecret;
use serde::de::IgnoredAny;
use sqlx::{ConnectOptions, postgres::PgConnectOptions};
use tokio::sync::OnceCell;
use validated::Validated;
use zirbana::app::{App, api::Api};
use zirbana::declaration::Lookup;
use zirbana::errors::Site;
use zirbana::literal;
use zirbana::names::{Key, VariableName};
use zirbana::reference::{ProcessReference, Segment};
use zirbana::resource::Request;
use zirbana::resource::connection::Property;
use zirbana::resource::postgres::Postgres;
use zirbana_configuration::queries::Query;
use zirbana_configuration::{Inputs, Interface, ProjectError, Reader, RenderError, RenderErrors, SourceTree, Variables, Written};
use zirbana_filesystem::Cache;
use zirbana_postgres::PostgresError;
use zirbana_postgres::statements::{Description, Descriptions};
use zirbana_state::records::Fingerprint;

use super::fixtures::{Isolation, LeasedServers, LocalServices, ResourceRequest, random_name};
use super::sessions::{SessionKey, SessionProcess};
use super::settings::Settings;
use crate::accounts::Secrets;
use crate::application::sources::{discovery_secrets, place, source_tree};
use crate::definition::values::{Program, Unstarted, Values};
use crate::errors::both;
use crate::host::Host;
use crate::host::docker::LocalEngine;
use crate::host::paths::{EngineHome, Location};
use crate::operator::Context;
use crate::{DeploymentError, FailureClass, during};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILES]

impl Context<'_> {
    pub async fn generate<'app>(&self, apps: impl IntoIterator<Item = &'app App>) -> Result<Written, DeploymentError> {
        let apps = apps.into_iter().collect::<Vec<_>>();
        let generating = async || {
            let context = self.with_settings(apps.iter().copied().any(discovery_secrets)).await?;
            let refreshed = self.refresh(&apps).await;
            let is_read = |process: &ProcessReference| apps.iter().any(|app| app.id == process.app || app.calls(process));
            let described = source_tree(self.host, self.document, self.run.parallel).interfaces(is_read).await;
            let read = described.iter().filter_map(|(process, interface)| Some((process, interface.as_ref().ok()?)));
            let called = read.filter(|(process, _)| self.document.callers(process).next().is_some());
            called.for_each(|(process, interface)| interface.omissions().iter().for_each(|omission| tracing::warn!(%process, "{omission}")));
            let advise = |app: &App, config: &Path| {
                let config = config.display();
                tracing::warn!(app = %app.id, "`{config}` checks JavaScript and refuses imports of the generated `.ts` files. Set `allowImportingTsExtensions` to true in its `compilerOptions`");
            };
            let (written, refreshed) = both(context.write_readers(&apps, Some(&described), advise).await, refreshed)?;
            Ok::<_, DeploymentError>(Written { refreshed, ..written })
        };
        self.run.bounded(generating).await
    }

    pub(super) async fn with_settings(&self, needs_shell: bool) -> Result<Self, DeploymentError> {
        let shell = Secrets::application_if(self, self.run, self.host, needs_shell).await?;
        let (_, secrets) = Settings::read(self.home(), &self.project.name).await?.resolve(self.document, &shell, Timestamp::MAX);
        Ok(self.clone().with_secrets(secrets))
    }

    pub(super) async fn write_readers(
        &self,
        apps: &[&App],
        described: Option<&[(ProcessReference, Result<Interface, ProjectError>)]>,
        advise: impl Fn(&App, &Path),
    ) -> Result<Written, DeploymentError> {
        let values = self.values();
        let mounts = apps.iter().filter(|app| discovery_secrets(app)).map(|app| {
            let [_, mounts] = values.build(app);
            Ok::<_, DeploymentError>((app.id.name(), mounts.resolve(&Unstarted)?.variables))
        });
        let mounts = mounts.collect::<Result<BTreeMap<_, _>, _>>()?;
        let secret = |app: &App, id: &VariableName| Some(mounts.get(app.id.name())?.get(id.as_ref())?.expose_secret().to_owned());
        let tree = SourceTree { secret: Some(&secret), ..source_tree(self.host, self.document, self.run.parallel) };
        let readers = tree.locate(apps.iter().copied()).await?;
        let incomplete = readers.iter().filter_map(|(app, reader)| Some((app, reader.as_ref().ok()?.incomplete_config.as_ref()?)));
        incomplete.for_each(|(app, config)| advise(app, config));
        let files = render(self.host, tree, readers, described).await?;
        let written = place(self.host, self.document, files).await?;
        if !written.files.is_empty() {
            self.register().await?;
        }
        Ok(written)
    }

    async fn refresh(&self, apps: &[&App]) -> Result<Vec<PathBuf>, DeploymentError> {
        let supplied = self.with_settings(printing(apps, self.values()).any(|(_, program)| program.requirements().next().is_some())).await?;
        let variables = printing(apps, supplied.values()).map(|(process, program)| {
            let read = program.inputs().iter().map(|input| program.content(input, &Unstarted).map(|content| (input.name(), content)).map_err(|_| input.name()));
            let (known, missing): (Vec<_>, _) = read.partition_result();
            let supplied = known.into_iter().filter_map(|(name, content)| Some((name, str::from_utf8(content?.expose_secret()).ok()?.to_owned()))).collect();
            (process, Variables { supplied, missing })
        });
        let variables = variables.collect::<BTreeMap<_, _>>();
        let printed = source_tree(self.host, self.document, self.run.parallel).refresh_interfaces(|process| variables.get(process).cloned()).await;
        let refreshed = printed.into_iter().map(|(process, printed)| printed.map_err(|error| DeploymentError::from(error).at(&process)));
        DeploymentError::collected(refreshed.flatten_ok())
    }
}

fn printing<'held>(apps: &[&App], values: Values<'held>) -> impl Iterator<Item = (ProcessReference, Program<'held>)> {
    let printed = apps.iter().flat_map(|app| app.processes()).filter(|process| matches!(process.api, Some(Api::Openapi { print: Some(_), .. })));
    printed.map(move |process| (process.reference(), values.command(process.app, Some(process.name))))
}

// --- [READERS]

pub(crate) async fn render<'app>(
    host: &Host,
    tree: SourceTree<'_>,
    readers: Vec<(&'app App, Result<Reader, ProjectError>)>,
    interfaces: Option<&[(ProcessReference, Result<Interface, ProjectError>)]>,
) -> Result<Vec<(&'app App, Vec<(PathBuf, String)>)>, DeploymentError> {
    let (queries, unread) = queries(host, readers.iter().map(|(app, _)| *app), tree.bound.map_or(1, NonZero::get)).await;
    let rendered = tree.render(readers, Inputs { queries: &queries, interfaces }).await.map_err(|RenderErrors(refusals)| {
        let failures = refusals.into_nonempty_iter().map(|(subject, refusal)| match refusal {
            RenderError::Project(error) => DeploymentError::from(error).at(subject),
            refusal => DeploymentError::reported(FailureClass::Refused, refusal).at(subject),
        });
        DeploymentError::from(failures.collect::<NEVec<_>>())
    });
    both(rendered, DeploymentError::all(unread)).map(|(files, ())| files)
}

// --- [QUERIES]

async fn queries<'app>(host: &Host, apps: impl Iterator<Item = &'app App>, bound: usize) -> (Vec<Query<'app>>, Vec<DeploymentError>) {
    let (home, opened) = (EngineHome::User(&host.home), OnceCell::new());
    let connect = async || {
        let connecting = async { Ok::<_, DeploymentError>(SessionProcess::connect(&host.home, &host.engine, &LocalEngine::find(home)?.connect().await?).await?) };
        connecting.await.map_err(during("open a session for describing the queries"))
    };
    let readings = Cache::new(home.path(Location::Descriptions), host.root.clone());
    let databases = apps.flat_map(|app| {
        app.connections().filter_map(move |connection| {
            let directory = app.source.folder()?.join(connection.request.try_as_postgres_ref()?.queries.as_ref()?);
            Some((app, connection.key, connection.address(), connection.fixture().try_as_postgres()?, directory.to_path_buf()))
        })
    });
    let described = stream::iter(databases).map(async |(app, key, subject, database, directory)| {
        let refused = |reason: String| Site::from(&app.id).keys(&["resources", key.as_ref(), "queries"]).refuse(format!("cannot be read from {}. {reason}", directory.display()));
        let statements = statements(Arc::unwrap_or_clone(host.read_sql(&directory).await?)).map_err(refused)?;
        let structure = OptionFuture::from(database.structure.as_ref().map(|structure| host.read_sql(&structure.folder))).await.transpose()?;
        let stated = Fingerprint::of(&(&host.engine.version, &database, structure.as_deref(), &statements))?;
        let produce = async || {
            let process = opened.get_or_init(connect).await.as_ref().map_err(DeploymentError::clone)?;
            let described = describe(process, host, database, statements).await;
            described.map_err(|failure| failure.during(format!("describe the queries for `{key}` in `{}`", directory.display())).at(Segment::App(app.id.name().clone())))
        };
        let descriptions = readings.get_or_insert(&stated.to_string(), &Fingerprint::of(&subject)?.to_string(), produce).await?;
        let descriptions = zirbana::decoding::read::<Vec<Description>>(&descriptions)?;
        Ok::<_, DeploymentError>(descriptions.into_iter().map(|description| Query { app: app.id.name().as_ref(), resource: key.as_ref(), description }).collect::<Vec<_>>())
    });
    let (queries, failures): (Vec<_>, Vec<_>) = described.buffered(bound).collect::<Vec<_>>().await.into_iter().partition_result();
    (queries.into_iter().flatten().collect(), failures.into_iter().unique_by(ToString::to_string).collect())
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
    let servers = ResourceRequest::new(random_name()?, host.root.clone(), &resources, Isolation::Shared, LocalServices::default())?;
    let (mut lease, (_, servers)) = process.lease::<(IgnoredAny, LeasedServers)>(SessionKey::Fixtures, Some(servers), "lease a database").await?;
    let describing = async {
        let view = servers.view();
        let connection = servers.values(&view).connection(servers.document.apps.require(&app)?, &key)?;
        let url = connection.and_then(|(_, mut connection)| connection.remove(&Property::Url)).ok_or(DeploymentError::unresolved("the address of the database that describes the queries"))?;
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
