use core::convert::identity;
use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::PathBuf;
use std::sync::Arc;

use futures::future::OptionFuture;
use futures::{Stream, StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use oci_spec::distribution::Reference;
use serde::{Deserialize, Serialize};
use serde_with::{base64::Base64, serde_as};
use tempfile::NamedTempFile;
use tokio::fs::File;
use tokio::io::AsyncWriteExt;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::environment::Environment;
use zirbana::errors::{Site, grouped};
use zirbana::hosting::HostedService;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities;
use zirbana::reference::{Address, Segment};
use zirbana::resource::{Copies, Request, postgres::Postgres};
use zirbana::secrets;
use zirbana::values::View;
use zirbana_backup::{Archive, Capture, Expiry, Problem, Repository, RepositoryError, Selection, Subject, Versions};
use zirbana_docker::{Docker, Project};
use zirbana_jobs::postgres::schema::{History, Schema};
use zirbana_placement::services::{Instance, ServicePlacement, Share, ShareKind};
use zirbana_placement::{catalog::postgres_image, postgres};
use zirbana_postgres::docker::{Cleared, Preparation, sanitize};
use zirbana_registry::Client;
use zirbana_state::Claim;
use zirbana_valkey::Server;

use super::data::{Captured, Contents};
use super::rehearsal::image;
use super::server_copies::{self, HostedDatabase};
use super::{Archives, Backups, Exclusion, ExclusionReason, Failure, branches, listed_in, recovery, refused, repository_as};
use crate::accounts::Secrets;
use crate::accounts::requirements::{Scope, sanitizing};
use crate::containers::pinned;
use crate::controller::duties::is_awaited;
use crate::definition::target::{self, placement};
use crate::errors::both;
use crate::host::ownership::NAMESPACE;
use crate::host::paths::EngineHome;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::state::controllers::Fleet;
use crate::state::work::continuity::{Data, Database};
use crate::state::work::duties::ArchiveFolder;
use crate::state::{Snapshot, claimed};
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const ATTEMPTS: &str = "sanitized-archives";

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
    Supplier(HostedDatabase),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Attempt {
    at: Timestamp,
    failures: BTreeSet<String>,
}

#[derive(Clone, Copy)]
pub(super) struct Place<'run> {
    pub(super) docker: &'run Docker,
    pub(super) project: &'run Project,
    pub(super) registry: (&'run Client, Option<&'run Reference>),
    pub(super) state: &'run Snapshot,
    pub(super) originals: &'run Repository,
    pub(super) bound: NonZero<usize>,
}

impl Original {
    pub(super) async fn sanitize(&self, Place { docker, project, registry, state, originals, bound }: Place<'_>) -> Result<(Captured, Vec<Cleared>), DeploymentError> {
        let Self { data, changes } = self;
        if let Changes::Objects(copies) = changes {
            let captured = data.open((docker, project, EngineHome::System), state, bound).await?.capture(|name| copies.omits(name), drop).await?;
            return Ok((captured, Vec::new()));
        }
        let (_, Captured { at, contents, file: archive }) =
            read(originals, &data.subject(state)).await?.ok_or_else(|| refused(data, "has no archive that could be sanitized. `backup create` makes one"))?;
        contents.require(data)?;
        let image = image(docker, &contents, registry).await?;
        let (copy, file) = (File::from_std(archive.reopen()?), NamedTempFile::new()?);
        let mut output = File::from_std(file.reopen()?);
        let (contents, cleared) = match (contents, changes) {
            (Contents::Postgres(_), Changes::Rows(rows)) => {
                let (snapshot, prepared) = Box::pin(sanitize(docker, &NAMESPACE, &image, copy, &rows.preparation(), &mut output)).await?;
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
        let is_hosted = instance.hosting.engine().is_none();
        Ok(match (request, &share.kind) {
            (Request::Postgres(declared), ShareKind::Database { extensions, .. }) => {
                let database = Database { instance: instance.name().clone().into(), name: share.object().to_owned() };
                let rows = Rows::read(host, app, declared, &share.owner).await?;
                Some(if is_hosted {
                    let installation = postgres::installation([(share.object(), extensions)]).map_err(|unusable| refused(&share.owner, unusable))?;
                    Self::Supplier(HostedDatabase { database, image: pinned(postgres_image(&installation)), preparation: rows.preparation() })
                } else {
                    Self::Machine(Original { data: Data::Database(database), changes: Changes::Rows(rows) })
                })
            }
            (Request::Kv(declared), ShareKind::Prefix) if !is_hosted => {
                let changes = Changes::Keys { namespace: share.native_name.clone(), copies: declared.copies.clone().unwrap_or_default() };
                Some(Self::Machine(Original { data: Data::KeyValue(instance.name().clone().into()), changes }))
            }
            (Request::Bucket(declared), ShareKind::Bucket(_)) if !is_hosted => {
                let data = Data::Bucket { owner: share.owner.clone(), instance: instance.name().clone().into(), name: share.object().to_owned(), writable: !share.is_read() };
                Some(Self::Machine(Original { data, changes: Changes::Objects(declared.copies.clone().unwrap_or_default()) }))
            }
            _ => None,
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn subjects(document: &Document, named: &Environment) -> BTreeSet<Subject> {
    let requests = View { document, environment: Some(named) }.apps().flat_map(|app| app.resources.iter().map(move |(key, request)| (app, key, request)));
    requests.filter(|(.., request)| request.is_copied()).map(|(app, key, request)| subject(&request.address(&app.id, key))).collect()
}

pub(super) fn subject(owner: &Address) -> Subject { Subject { service: owner.to_string(), name: owner.kind().to_string() } }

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

fn hosted<'placed, P: ServicePlacement>(
    document: &Document,
    named: &Environment,
    instances: &'placed [Instance<P>],
) -> impl Iterator<Item = (&'placed Instance<P>, &'placed HostedService, BTreeSet<Address>)> + use<'placed, P> {
    let copied = subjects(document, named);
    instances.iter().filter_map(move |instance| {
        let databases = instance.shares.iter().filter(|share| matches!(share.kind, ShareKind::Database { .. }) && copied.contains(&subject(&share.owner)));
        let owners = databases.map(|share| share.owner.clone()).collect::<BTreeSet<_>>();
        Some((instance, instance.hosting.provider()?, owners)).filter(|(.., owners)| !owners.is_empty())
    })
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
        Ok(Source::Supplier(_)) => None,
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
    recovery::go_on(run, operator).await?;
    server_copies::settle(run, document, environment, host).await?;
    let recorded = run.bounded(async || operator.state().await).await?;
    let instances = placement(document, named, &recorded.native())?.resources.instances;
    let (sources, excluded) = sources(host, document, named, &instances, selected).await;
    (!sources.is_empty()).ok_or_else(|| match (selected, excluded.first()) {
        (_, Some(Exclusion { resource, reason, .. })) => refused(resource, format_args!("is outside the coverage of sanitized archives ({reason})")),
        (Some(owner), None) => refused(owner, "states no `copies`, so nothing may hold a copy of it"),
        (None, None) => Site::from(&named.id).refuse("runs no app with a database, key-value store or bucket that states `copies`").into(),
    })?;
    let registry = operator.registry()?;
    let (originals, sanitized) = run.bounded(async || Ok::<_, DeploymentError>((opened.repository().await?, opened.sanitized().await?))).await?;
    let (self_hosted, hosted): (Vec<_>, Vec<_>) = sources.into_iter().partition_map(|(owner, source)| match source {
        Ok(Source::Machine(original)) => Either::Left((owner, Ok(original))),
        Ok(Source::Supplier(hosted)) => Either::Right((recorded.services.address(&hosted.database.instance), [(owner, hosted)])),
        Err(unread) => Either::Left((owner, Err(unread))),
    });
    let making = stream::iter(self_hosted).then(async |(owner, original)| {
        let make = async |original: &Original, state: &Snapshot| {
            let sanitizing = run.bounded(async || {
                let docker = original.data.docker(operator, state).await?;
                let place = Place { docker: &docker, project: &operator.project, registry: (&registry, operator.repository()), state, originals, bound: run.parallel };
                let (captured, cleared) = Box::pin(original.sanitize(place)).await?;
                Ok::<_, DeploymentError>((save(&sanitized, &owner, &captured, Expiry::Never).await?, cleared))
            });
            sanitizing.await
        };
        let made = async {
            let original = original?;
            let Original { data: data @ Data::Bucket { .. }, .. } = &original else { return make(&original, &recorded).await };
            let reads = data.server(&recorded).into_iter().chain([owner.clone()]).collect::<Vec<_>>();
            let scope = zirbana_state::Scope::default().reading(reads.iter().map(claimed));
            let reading = operator.claimed(run, scope, format!("backup create {environment} --sanitized"), async |claim| {
                let current = claim.state();
                current.require_idle(environment, None)?;
                make(&original, &current).await
            });
            reading.await
        };
        let made = made.await;
        (owner, made)
    });
    let working = async {
        let made = Box::pin(collected(making)).await?;
        let servers = grouped::<_, _, Vec<(Address, HostedDatabase)>>(hosted);
        let copying = stream::iter(servers).then(async |(server, databases)| server_copies::sanitize(run, operator, &server, &databases, (&sanitized, Expiry::Never)).await);
        let copied = Box::pin(copying.try_collect::<Vec<_>>()).await?;
        Ok::<_, DeploymentError>(iter::chain([made], copied).fold(Backups { excluded, ..Backups::default() }, Backups::beside))
    };
    let made = run.settling(working, sanitized.finished()).await?;
    Box::pin(branches::renew(run, &opened, &instances, made)).await
}

pub(super) async fn save(repository: &Repository, owner: &Address, Captured { at, contents, file }: &Captured, expiry: Expiry) -> Result<Archive, DeploymentError> {
    let capture = Capture { subject: &subject(owner), id: Uuid::now_v7(), captured: *at, expiry, description: contents, file: file.path(), .. };
    Ok(repository.save(capture).await?)
}

// --- [SCHEDULE]

pub(crate) async fn require_controllers<P: ServicePlacement>(operator: &Operator<'_>, named: &Environment, instances: &[Instance<P>]) -> Result<(), DeploymentError> {
    let document = operator.document;
    let Some(policy) = named.backup.as_ref().filter(|policy| policy.sanitized.is_some()) else { return Ok(()) };
    let branched = policy.branches.as_ref().into_iter().flat_map(|_| branches::copied(document, named, instances)).map(|(name, _)| (name, None));
    let servers = branched.chain(hosted(document, named, instances).map(|(instance, offering, _)| (instance.name(), Some(offering)))).collect::<BTreeMap<_, _>>();
    if servers.is_empty() {
        return Ok(());
    }
    let enrolled = document.state.as_ref().map(async |_| {
        let fleet = Fleet::open(operator.store().await?.environment(named.id.name())).await?;
        let enrollment = fleet.read().await?;
        let members = fleet.members(&enrollment).filter(|(machine, _)| named.machines.iter().any(|declared| declared.id == **machine));
        Ok::<_, DeploymentError>(members.map(|(machine, member)| (machine.clone(), member.settings.credentials.is_some())).collect::<Vec<_>>())
    });
    let enrolled = OptionFuture::from(enrolled).await.transpose()?.unwrap_or_default();
    let shared = match document.secret_sources(Some(named)).suppliers {
        secrets::Source::Environment(_) => None,
        source => Some(Secrets::read(source, operator.host).await?),
    };
    let known = |has_file: bool| shared.clone().or_else(|| (!has_file).then(|| Secrets::new(BTreeMap::new(), true)));
    let controllers = enrolled.into_iter().map(|(machine, has_file)| (machine, known(has_file))).collect();
    sanitizing(named, servers, &controllers).map_err(|refusals| DeploymentError::Refused { refusals, environment: None })
}

pub(crate) async fn tick(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<(), DeploymentError> {
    let named = target::environment(document, environment)?;
    let Some(schedule) = named.backup.as_ref().and_then(|policy| policy.sanitized) else { return Ok(()) };
    let limited = || run.unlimited().renewed().within(Some(schedule.limit()));
    let run = &limited();
    let archives = Archives::open(run, document, environment, host).await?;
    let operator = &archives.operator;
    let recorded = run.bounded(async || operator.state().await).await?;
    let instances = placement(document, named, &recorded.native())?.resources.instances;
    let servers = hosted(document, named, &instances).collect::<Vec<_>>();
    let is_branched = archives.policy.branches.is_some() && branches::copied(document, named, &instances).next().is_some();
    if servers.is_empty() && !is_branched {
        return Ok(());
    }
    let sanitized = run.bounded(async || archives.sanitized().await).await?;
    let attempts = operator.store().await?.environment(environment).child(ATTEMPTS);
    let claim = attempts.claim::<Address, Attempt>(zirbana_state::Scope::everything(), &host.claimant("make sanitized archives on schedule")).await?;
    let every = Duration::from(quantities::Duration::from(schedule.every));
    let is_past = |at: Timestamp| Timestamp::now().duration_since(at).unsigned_abs() >= every;
    let is_due = async |owner: &Address| match claim.found().get(owner) {
        Some(attempt) if !is_past(attempt.at) => Ok(false),
        _ => {
            let kept = limited().bounded(async || Ok::<_, DeploymentError>(sanitized.list(Some(&subject(owner)), Versions::Current).await?)).await?;
            Ok::<_, DeploymentError>(kept.archives.iter().filter(|archive| archive.expiry == Expiry::Scheduled).map(|archive| archive.captured).max().is_none_or(is_past))
        }
    };
    let working = async {
        let making = stream::iter(&servers).then(async |(instance, _, owners)| {
            let due = stream::iter(owners).then(async |owner| is_due(owner).await).try_collect::<Vec<_>>().await?;
            let copying = due.contains(&true).then(async || {
                let run = &limited();
                let copying = async || {
                    let (read, _) = sources(host, document, named, [*instance], None).await;
                    let read = read.into_iter().filter_map(|(owner, source)| match source {
                        Ok(Source::Supplier(database)) => Some(Ok((owner, database))),
                        Ok(Source::Machine(_)) => None,
                        Err(unread) => Some(Err(Failure { subject: subject(&owner), reason: Report::new(unread).to_string() })),
                    });
                    let (databases, failures): (Vec<_>, Vec<_>) = read.partition_result();
                    let server = recorded.services.address(instance.name());
                    let copying = (!databases.is_empty()).then(async || Box::pin(server_copies::sanitize(run, operator, &server, &databases, (&sanitized, Expiry::Scheduled))).await);
                    let made = OptionFuture::from(copying).await.transpose()?.unwrap_or_default();
                    Ok::<_, DeploymentError>(made.beside(Backups { failures, ..Backups::default() }))
                };
                attempted(&claim, owners, copying).await
            });
            OptionFuture::from(copying).await.transpose().map(drop)
        });
        let made = making.collect::<Vec<_>>().await;
        let (root, state) = (Address::from(Segment::Services).child(Segment::Backup), claim.state());
        let is_renewable = is_branched && state.get(&root).is_none_or(|attempt| attempt.failures.is_empty() || is_past(attempt.at));
        let renewing = is_renewable.then(async || {
            let run = &limited();
            let renew = async || Box::pin(branches::renew(run, &archives, &instances, Backups::default())).await;
            if branches::are_behind(run, &archives, (&sanitized, &recorded), &instances, is_past).await? { attempted(&claim, &BTreeSet::from([root.clone()]), renew).await } else { Ok(()) }
        });
        let renewed = OptionFuture::from(renewing).await.transpose().map(drop);
        let current = servers.iter().flat_map(|(.., owners)| owners).chain(is_branched.then_some(&root)).collect::<BTreeSet<_>>();
        let (reported, former): (Vec<_>, Vec<_>) = claim.state().iter().map(|(subject, attempt)| (subject.clone(), attempt.failures.clone())).partition(|(subject, _)| current.contains(subject));
        claim.update(|draft| former.into_iter().try_for_each(|(subject, _)| draft.set(subject, None))).await?;
        let failures = reported.into_iter().flat_map(|(_, failures)| failures).collect::<BTreeSet<_>>();
        let failures = failures.into_iter().map(|reason| DeploymentError::reported(FailureClass::Unavailable, reason));
        DeploymentError::all(made.into_iter().chain([renewed]).filter_map(Result::err).chain(failures))
    };
    let worked = Box::pin(run.settling(working, sanitized.finished())).await;
    both(worked, claim.release().await.map_err(DeploymentError::from)).map(drop)
}

async fn attempted(claim: &Claim<Address, Attempt>, subjects: &BTreeSet<Address>, work: impl AsyncFnOnce() -> Result<Backups, DeploymentError>) -> Result<(), DeploymentError> {
    let at = Timestamp::now();
    let record = async |attempt: Attempt| claim.update(|draft| subjects.iter().try_for_each(|subject| draft.set(subject.clone(), Some(attempt.clone())))).await;
    record(Attempt { at, failures: BTreeSet::from(["the controller ended while it made sanitized archives".to_owned()]) }).await?;
    let failures = match work().await {
        Err(awaited) if is_awaited(&awaited) => {
            let restoring = claim.update(|draft| subjects.iter().try_for_each(|subject| draft.set(subject.clone(), claim.found().get(subject).cloned()))).await;
            return DeploymentError::cleaned(Err(awaited), restoring.map_err(DeploymentError::from));
        }
        Err(error) => BTreeSet::from([Report::new(error).to_string()]),
        Ok(Backups { failures, .. }) => failures.into_iter().map(|Failure { subject, reason }| format!("{subject}: {reason}")).collect(),
    };
    Ok(record(Attempt { at, failures }).await?)
}

// --- [FINDING]

pub(crate) async fn list(run: &Run, document: &Document, environment: &Name, host: &Host, owner: Option<&Address>, versions: Versions) -> Result<Backups, DeploymentError> {
    let stores = Archives::every(run, document, environment, host, &Scope::Backup).await?;
    listed_in(run, &stores, async |archives| Ok(archives.sanitized().await?.list(owner.map(subject).as_ref(), versions).await?)).await
}

pub(crate) async fn find(run: &Run, document: &Document, environment: &Name, host: &Host, resources: &BTreeSet<Address>) -> Result<Vec<(Address, Archive)>, DeploymentError> {
    each(run, document, environment, host, resources, async |repository, subject| Ok(repository.select(subject, &Selection::Latest).await?)).await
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
        let accounts = Secrets::caller(host).await?.accounts();
        let repository = repository_as(&document.backend, environment, ArchiveFolder::Sanitized, &policy.store, policy.store.credential_scope(), &accounts).await?;
        let reading = stream::iter(resources).map(async |owner| Ok::<_, DeploymentError>(read(&repository, &subject(owner)).await?.map(|found| (owner.clone(), found))));
        reading.buffered(run.parallel.get()).try_filter_map(async |found| Ok(found)).try_collect::<Vec<_>>().await
    });
    let found = finding.await?;
    (!found.is_empty()).then_some(found).ok_or_else(|| refused(environment, format_args!("has no sanitized archive of these resources. `backup create {environment} --sanitized` makes one")))
}

async fn read(repository: &Repository, subject: &Subject) -> Result<Option<(Uuid, Captured)>, DeploymentError> {
    loop {
        let Some(archive) = repository.select(subject, &Selection::Latest).await? else { return Ok(None) };
        match repository.download(&archive, NamedTempFile::new()?).await {
            Err(RepositoryError::Archive { problem: Problem::Missing, .. }) => {}
            downloaded => return Ok(Some((archive.id, Captured { at: archive.captured, contents: archive.read_description()?, file: downloaded? }))),
        }
    }
}
