use core::convert::identity;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::PathBuf;
use std::sync::Arc;

use futures::{Stream, StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize};
use serde_with::{base64::Base64, serde_as};
use tempfile::NamedTempFile;
use tokio::fs::File;
use tokio::io::AsyncWriteExt;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::environment::Environment;
use zirbana::errors::Site;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Segment};
use zirbana::resource::{Copies, Request, postgres::Postgres};
use zirbana::values::View;
use zirbana_backup::{Archive, Capture, Expiry, Listing, Repository, RepositoryError, Subject, Versions};
use zirbana_docker::{Docker, Project};
use zirbana_jobs::postgres::schema::{History, Schema};
use zirbana_placement::services::{Instance, ServicePlacement, Share, ShareKind};
use zirbana_placement::{PlanError, postgres};
use zirbana_postgres::Connection;
use zirbana_postgres::docker::{Cleared, Preparation, sanitize};
use zirbana_postgres::installation::Installation;
use zirbana_registry::Client;
use zirbana_valkey::Server;

use super::data::{Captured, Contents, Data, Database};
use super::rehearsal::image;
use super::{Archives, Backups, Exclusion, ExclusionReason, Failure, Folder, ensure_idle, latest, refused, repository_as};
use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::containers::pinned;
use crate::definition::target::{self, placement};
use crate::host::ownership::NAMESPACE;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::services::hosted::{self, Opened};
use crate::state::{Snapshot, claimed};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CHANGES]

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Changes {
    Rows(Rows),
    Keys { namespace: String, copies: Copies },
    Objects(Copies),
}

#[serde_as]
#[derive(Serialize, Deserialize)]
struct Rows {
    #[serde_as(as = "BTreeMap<_, Base64>")]
    sanitize: BTreeMap<PathBuf, Vec<u8>>,
    omit: BTreeSet<String>,
}

impl Rows {
    async fn read(host: &Host, app: &App, declared: &Postgres, owner: &Address) -> Result<Self, DeploymentError> {
        let sanitize = match app.sanitizer(declared) {
            None => BTreeMap::new(),
            Some(folder) => {
                let files = Arc::unwrap_or_clone(host.read_sql(&folder).await?);
                let site = Site::from(owner.clone()).keys(&["copies", "sanitize"]);
                (!files.is_empty()).then_some(files).ok_or_else(|| site.refuse("names a folder without an `.sql` file, so its rows would be copied as they are"))?
            }
        };
        Ok(Self { sanitize, omit: declared.copies.iter().flat_map(|copies| &copies.omit).map(ToString::to_string).collect() })
    }

    fn preparation(&self) -> Preparation {
        let Self { sanitize, omit } = self;
        Preparation { sanitize: sanitize.clone(), omit: omit.clone(), statements: vec![Schema::default().fork_statement(History::Discard)] }
    }
}

// --- [SOURCES]

#[derive(Serialize, Deserialize)]
pub(crate) struct Original {
    pub(crate) data: Data,
    changes: Changes,
}

enum Source {
    Machine(Original),
    Supplier { database: Database, installation: Installation, rows: Rows },
}

#[derive(Clone, Copy)]
pub(super) struct Place<'run> {
    pub(super) docker: &'run Docker,
    pub(super) project: &'run Project,
    pub(super) registry: &'run Client,
    pub(super) state: &'run Snapshot,
    pub(super) originals: &'run Repository,
    pub(super) bound: NonZero<usize>,
}

impl Original {
    pub(super) async fn sanitize(&self, Place { docker, project, registry, state, originals, bound }: Place<'_>) -> Result<(Captured, Vec<Cleared>), DeploymentError> {
        let Self { data, changes } = self;
        if let Changes::Objects(copies) = changes {
            let captured = data.open(docker, project, state, bound).await?.capture(|name| copies.omits(name), drop).await?;
            return Ok((captured, Vec::new()));
        }
        let (_, Captured { at, contents, file: archive }) =
            read(originals, &data.subject(state)).await?.ok_or_else(|| refused(data, "has no archive that could be sanitized. `backup create` makes one"))?;
        contents.require(data)?;
        let image = image(docker, &contents, registry).await?;
        let (copy, file) = (File::from_std(archive.reopen()?), NamedTempFile::new()?);
        let mut output = File::from_std(file.reopen()?);
        let (contents, cleared) = match (contents, changes) {
            (Contents::Postgres(snapshot), Changes::Rows(rows)) => {
                let (snapshot, prepared) = Box::pin(sanitize(docker, &NAMESPACE, &image, (&snapshot, copy), &rows.preparation(), &mut output)).await?;
                (Contents::Postgres(snapshot), prepared.cleared)
            }
            (Contents::KeyValue(dataset), Changes::Keys { namespace, copies }) => {
                let exporting = async |server: Server| Ok::<_, DeploymentError>(server.export_keys(namespace, |name| copies.omits(name), &mut output).await?);
                dataset.with_server(docker, &NAMESPACE, &image, copy, exporting).await?;
                (Contents::Keys, Vec::new())
            }
            _ => return Err(refused(data, "its archive holds another kind of data")),
        };
        output.flush().await?;
        Ok((Captured { at, contents, file }, cleared))
    }
}

impl Source {
    async fn of(host: &Host, app: &App, request: &Request, (instance, share): (&Instance<impl ServicePlacement>, &Share)) -> Result<Option<Self>, DeploymentError> {
        let database = |name: &str| Database { instance: instance.name().clone(), name: name.to_owned() };
        let is_hosted = instance.placed.engine().is_none();
        Ok(match (request, &share.kind) {
            (Request::Postgres(declared), ShareKind::Database { extensions, .. }) => {
                let (database, rows) = (database(share.object()), Rows::read(host, app, declared, &share.owner).await?);
                Some(if is_hosted {
                    let installation = postgres::installation([(share.object(), extensions)]).map_err(|unusable| refused(&share.owner, unusable))?;
                    Self::Supplier { database, installation, rows }
                } else {
                    Self::Machine(Original { data: Data::Database(database), changes: Changes::Rows(rows) })
                })
            }
            (Request::Kv(declared), ShareKind::Prefix) if !is_hosted => {
                let changes = Changes::Keys { namespace: share.native_name.clone(), copies: declared.copies.clone().unwrap_or_default() };
                Some(Self::Machine(Original { data: Data::Database(database(Database::KEY_VALUE)), changes }))
            }
            (Request::Bucket(declared), ShareKind::Bucket(_)) if !is_hosted => {
                let data = Data::Bucket { owner: share.owner.clone(), instance: instance.name().clone(), name: share.object().to_owned(), writable: !share.is_read() };
                Some(Self::Machine(Original { data, changes: Changes::Objects(declared.copies.clone().unwrap_or_default()) }))
            }
            _ => None,
        })
    }

    fn machine(&self, named: &Environment, state: &Snapshot) -> Result<Name, DeploymentError> {
        match self {
            Self::Machine(original) => original.data.machine(state).cloned(),
            Self::Supplier { database, .. } => {
                let configuration = hosted::configuration(state, &server(state, database))?.ok_or_else(|| PlanError::unrecorded(&database.instance))?;
                let machine = configuration.collector(named).map(|machine| machine.name().clone());
                machine.ok_or_else(|| refused(database, format_args!("needs a machine in {} that sanitizes a copy, as original rows stay in their environment", named.id)))
            }
        }
    }

    async fn sanitize(&self, run: &Run, operator: &Operator<'_>, place: Place<'_>) -> Result<(Captured, Vec<Cleared>), DeploymentError> {
        match self {
            Self::Machine(original) => original.sanitize(place).await,
            Self::Supplier { database, installation, rows } => {
                let Place { docker, state, bound, .. } = place;
                let address = server(state, database);
                let opened = Opened::of(operator.supplier_accounts().await?, state, &address, state.held(&address)?).await?;
                let opened = opened.ok_or_else(|| refused(&address, "its server is gone at the supplier"))?;
                let (image, file) = (pinned(&postgres::image(installation)), NamedTempFile::new()?);
                let mut output = File::from_std(file.reopen()?);
                let sanitizing = opened.administer(&address, state, bound, Some(run), async |server, _| {
                    let login = Connection { database: &database.name, ..server.administrator };
                    Ok(Box::pin(login.sanitize(docker, &NAMESPACE, &image, &rows.preparation(), &mut output)).await?)
                });
                let (snapshot, prepared) = Box::pin(sanitizing).await?;
                output.flush().await?;
                Ok((Captured { at: snapshot.captured, contents: Contents::Postgres(snapshot), file }, prepared.cleared))
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn subjects(document: &Document, named: &Environment) -> BTreeSet<Subject> {
    let requests = View { document, environment: Some(named) }.apps().flat_map(|app| app.resources.iter().map(move |(key, request)| (app, key, request)));
    requests.filter(|(.., request)| request.is_copied()).map(|(app, key, request)| subject(&request.address(&app.id, key))).collect()
}

pub(super) fn subject(owner: &Address) -> Subject { Subject { service: owner.to_string(), name: owner.kind().to_string() } }

fn server(state: &Snapshot, database: &Database) -> Address { state.services.address(&database.instance).child(Segment::Runtime) }

// --- [MAKING]

async fn sources<'placed, P: ServicePlacement + 'placed>(
    host: &Host,
    document: &Document,
    named: &Environment,
    instances: impl IntoIterator<Item = &'placed Instance<P>>,
    selected: Option<&Address>,
) -> (Vec<(Address, Result<Source, DeploymentError>)>, BTreeSet<Exclusion>) {
    let shares = instances.into_iter().flat_map(|instance| instance.shares.iter().map(move |share| (&share.owner, (instance, share)))).collect::<BTreeMap<_, _>>();
    let requests = View { document, environment: Some(named) }.apps().flat_map(|app| app.resources.iter().map(move |(key, request)| (request.address(&app.id, key), (app, request))));
    let copied = requests.filter(|(owner, (_, request))| request.is_copied() && selected.is_none_or(|selected| selected == owner)).collect::<BTreeMap<_, _>>();
    let reading = stream::iter(copied).then(async |(owner, (app, request))| {
        let Some(&(instance, share)) = shares.get(&owner) else {
            return Either::Right(Exclusion { resource: owner, instance: named.id.name().clone(), reason: ExclusionReason::Endpoint });
        };
        match Source::of(host, app, request, (instance, share)).await {
            Ok(Some(source)) => Either::Left((owner, Ok(source))),
            Ok(None) => Either::Right(Exclusion { resource: owner, instance: instance.name().clone(), reason: ExclusionReason::ObjectStorage }),
            Err(unread) => Either::Left((owner, Err(unread))),
        }
    });
    reading.collect::<Vec<_>>().await.into_iter().partition_map(identity)
}

pub(crate) fn unscheduled<'placed, P: ServicePlacement + 'placed>(document: &Document, named: &Environment, instances: impl IntoIterator<Item = &'placed Instance<P>>) -> Option<DeploymentError> {
    named.backup.as_ref()?.sanitized?;
    let copied = subjects(document, named);
    let hosted = instances.into_iter().filter(|instance| instance.placed.provider().is_some()).flat_map(|instance| &instance.shares);
    let database = hosted.filter(|share| matches!(share.kind, ShareKind::Database { .. })).find(|share| copied.contains(&subject(&share.owner)))?;
    let reason =
        format!("{} is on a server of a supplier, whose login no machine holds. Leave this out, and run `backup create {} --sanitized` from a schedule of your own", database.owner, named.id.name());
    Some(Site::from(&named.id).keys(&["backup", "sanitized"]).refuse(reason).into())
}

pub(crate) async fn originals<'placed, P: ServicePlacement + 'placed>(
    host: &Host,
    document: &Document,
    named: &Environment,
    instances: impl IntoIterator<Item = &'placed Instance<P>>,
) -> Result<BTreeMap<Address, Original>, DeploymentError> {
    if named.backup.as_ref().is_none_or(|policy| policy.sanitized.is_none()) {
        return Ok(BTreeMap::new());
    }
    let (sources, _) = sources(host, document, named, instances, None).await;
    let originals = sources.into_iter().filter_map(|(owner, source)| match source {
        Ok(Source::Machine(original)) => Some(Ok((owner, original))),
        Ok(Source::Supplier { .. }) => None,
        Err(error) => Some(Err(error.at(owner))),
    });
    originals.collect()
}

pub(super) async fn collected(making: impl Stream<Item = (Address, Result<(Archive, Vec<Cleared>), DeploymentError>)>) -> Result<Backups, DeploymentError> {
    let attributing = making.map(|(owner, made)| match made {
        Err(ended @ DeploymentError::Ended { .. }) => Err(ended),
        made => {
            let attributed = DeploymentError::contained(made)?.map_err(|error| Failure { subject: subject(&owner), reason: Report::new(error).to_string() });
            Ok(attributed.map(|(archive, cleared)| (archive, (owner, cleared))))
        }
    });
    let (made, failures) = attributing.try_collect::<Vec<_>>().await?.into_iter().partition_result::<Vec<_>, Vec<_>, _, _>();
    let (archives, cleared) = made.into_iter().unzip();
    Ok(Backups { archives, failures, cleared, ..Backups::default() })
}

pub(crate) async fn create(run: &Run, document: &Document, environment: &Name, host: &Host, selected: Option<&Address>) -> Result<Backups, DeploymentError> {
    let opened = Archives::open(run, document, environment, host).await?;
    let (operator, named) = (&opened.operator, opened.named);
    let recorded = run.bounded(async || operator.state().await).await?;
    let (sources, excluded) = sources(host, document, named, &placement(document, named, &recorded.native())?.resources.instances, selected).await;
    (!sources.is_empty()).ok_or_else(|| match (selected, excluded.first()) {
        (_, Some(Exclusion { resource, reason, .. })) => refused(resource, format_args!("is outside the coverage of sanitized archives ({reason})")),
        (Some(owner), None) => refused(owner, "states no `copies`, so nothing may hold a copy of it"),
        (None, None) => Site::from(&named.id).refuse("runs no app with a database, key-value store or bucket that states `copies`").into(),
    })?;
    let registry = operator.registry()?;
    let (originals, sanitized) = run.bounded(async || Ok::<_, DeploymentError>((opened.repository().await?, opened.sanitized().await?))).await?;
    let making = stream::iter(sources).then(async |(owner, source)| {
        let make = async |source: &Source, state: &Snapshot| {
            let sanitizing = run.bounded(async || {
                let docker = operator.docker(Some(&source.machine(named, state)?), state).await?;
                let place = Place { docker: &docker, project: &operator.project, registry: &registry, state, originals, bound: run.parallel };
                let (captured, cleared) = Box::pin(source.sanitize(run, operator, place)).await?;
                Ok::<_, DeploymentError>((save(&sanitized, &owner, &captured, Expiry::Never).await?, cleared))
            });
            sanitizing.await
        };
        let made = async {
            let source = source?;
            let Source::Machine(Original { data: data @ Data::Bucket { .. }, .. }) = &source else { return make(&source, &recorded).await };
            let reads = data.server(&recorded).into_iter().chain([owner.clone()]).collect::<Vec<_>>();
            let scope = zirbana_state::Scope::default().reading(reads.iter().map(claimed));
            let reading = operator.claimed(run, scope, format!("backup create {environment} --sanitized"), async |claim| {
                let current = claim.state();
                ensure_idle(&current)?;
                make(&source, &current).await
            });
            reading.await
        };
        let made = made.await;
        (owner, made)
    });
    Ok(Backups { excluded, ..Box::pin(collected(making)).await? })
}

pub(super) async fn save(repository: &Repository, owner: &Address, Captured { at, contents, file }: &Captured, expiry: Expiry) -> Result<Archive, DeploymentError> {
    let capture = Capture { subject: &subject(owner), id: Uuid::now_v7(), captured: *at, expiry, description: contents, file: file.path(), .. };
    Ok(repository.save(capture).await?)
}

// --- [FINDING]

pub(crate) async fn list(run: &Run, document: &Document, environment: &Name, host: &Host, owner: Option<&Address>, versions: Versions) -> Result<Backups, DeploymentError> {
    let opened = Archives::open(run, document, environment, host).await?;
    let listing = run.bounded(async || Ok::<_, DeploymentError>(opened.sanitized().await?.list(owner.map(subject).as_ref(), versions, run.parallel).await?));
    let Listing { archives, unread } = listing.await?;
    Ok(Backups { archives, unread, ..Backups::default() })
}

pub(crate) async fn find(run: &Run, document: &Document, environment: &Name, host: &Host, resources: &BTreeSet<Address>) -> Result<Vec<(Address, Archive)>, DeploymentError> {
    each(run, document, environment, host, resources, latest).await
}

pub(crate) async fn newest(run: &Run, document: &Document, environment: &Name, host: &Host, resources: &BTreeSet<Address>) -> Result<Vec<(Address, Uuid, Captured)>, DeploymentError> {
    let found = each(run, document, environment, host, resources, read).await?;
    Ok(found.into_iter().map(|(owner, (id, captured))| (owner, id, captured)).collect())
}

async fn each<T>(
    run: &Run,
    document: &Document,
    environment: &Name,
    host: &Host,
    resources: &BTreeSet<Address>,
    read: impl AsyncFn(&Repository, &Subject) -> Result<Option<T>, DeploymentError>,
) -> Result<Vec<(Address, T)>, DeploymentError> {
    let named = target::environment(document, environment)?;
    let policy = named.backup.as_ref().ok_or_else(|| Site::from(&named.id).refuse("declares no `backup`, so it has no sanitized archives"))?;
    let finding = run.bounded(async || {
        let accounts = Secrets::suppliers(document, None, host).await?.accounts();
        let repository = repository_as(&document.backend, environment, Folder::Sanitized, &policy.store, policy.store.credential_scope(), &accounts).await?;
        let reading = stream::iter(resources).map(async |owner| Ok::<_, DeploymentError>(read(&repository, &subject(owner)).await?.map(|found| (owner.clone(), found))));
        reading.buffered(run.parallel.get()).try_filter_map(async |found| Ok(found)).try_collect::<Vec<_>>().await
    });
    let found = finding.await?;
    (!found.is_empty()).then_some(found).ok_or_else(|| refused(environment, format_args!("has no sanitized archive of these resources. `backup create {environment} --sanitized` makes one")))
}

async fn read(repository: &Repository, subject: &Subject) -> Result<Option<(Uuid, Captured)>, DeploymentError> {
    loop {
        let Some(archive) = latest(repository, subject).await? else { return Ok(None) };
        match repository.download(&archive, NamedTempFile::new()?).await {
            Err(RepositoryError::Missing { .. }) => {}
            downloaded => return Ok(Some((archive.id, Captured { at: archive.captured, contents: archive.read_description()?, file: downloaded? }))),
        }
    }
}
