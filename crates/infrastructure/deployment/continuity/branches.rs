use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio::fs::File;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::hosting::{HostedService, ResourceKind, ServiceKind};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::provider::{Admission, neon};
use zirbana::reference::{Address, Origin, Segment};
use zirbana_accounts::{ObjectReference, Supplier};
use zirbana_backup::{Archive, Capture, Expiry, Repository, Selection, Subject, Versions};
use zirbana_docker::Docker;
use zirbana_managed_databases::admission::public_address;
use zirbana_managed_databases::servers::{self, Access, Administrator, Connection, Endpoint, Engine, Point, Route, Server, Source, SourceChange};
use zirbana_placement::catalog::postgres_image;
use zirbana_placement::services::{Hosting, Instance, ShareKind, resource_name};
use zirbana_postgres::connection;
use zirbana_postgres::docker::ArchivedDatabase;
use zirbana_postgres::installation::Installation;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::{Action, Change};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::Next;
use zirbana_provisioning::record::Record;
use zirbana_state::{Scope, StateFailure};

use super::sanitized::{subject, subjects};
use super::{Archives, Backups, Failure, refused, repository_as};
use crate::DeploymentError;
use crate::accounts::{Accounts, Secrets};
use crate::changes::change;
use crate::changes::execution::Executor;
use crate::containers::pinned;
use crate::definition::target::{environment, placement};
use crate::errors::unsupported_by;
use crate::host::ownership::NAMESPACE;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::plan::Original;
use crate::services::hosted::{managed, tls};
use crate::state::checkouts::BranchedDatabase;
use crate::state::copies::{CopiedResource, CopySource};
use crate::state::work::branches::{ArchiveBranch, ArchiveServer, BranchStage, BranchedArchive, ServerBranch};
use crate::state::work::duties::ArchiveFolder;
use crate::state::work::{Infrastructure, Resource, Settled, Supplied, Work};
use crate::state::{Claim, ClaimStore, Snapshot};

// --- [VALUES] --------------------------------------------------------------------------

const LONGEST_LOAD: Duration = Duration::from_hours(24);

const ENTRY: &str = "branch";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Branching<'run> {
    run: &'run Run,
    operator: &'run Operator<'run>,
    accounts: &'run Accounts,
    claim: &'run Claim,
}

struct Contents {
    docker: Docker,
    files: BTreeMap<Address, NamedTempFile>,
}

#[derive(Clone, Copy)]
enum Filling<'run> {
    Archives(&'run Contents),
    Login(&'run Mutex<Option<Administrator>>),
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SharedBranch {
    server: ArchiveServer,
    object: ObjectReference,
}

impl SharedBranch {
    fn archives(&self) -> impl Iterator<Item = (&Address, &BranchedArchive)> { self.server.branch.iter().flat_map(|branch| &branch.archives) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ADDRESSES]

fn root() -> Address { Address::from(Segment::Services).child(Segment::Backup) }

fn newest(state: &Snapshot) -> BTreeMap<&Name, (&Address, &ArchiveServer, &ArchiveBranch, &ObjectReference)> {
    state.archive_branches().map(|(address, server, branch, object)| (&branch.instance.0, (address, server, branch, object))).collect()
}

pub(crate) fn shares_storage(offering: &HostedService, archives: &HostedService) -> bool {
    let (HostedService::NeonPostgres(own), HostedService::NeonPostgres(archives)) = (offering, archives) else { return false };
    own.region == archives.region && own.organization.as_ref().zip(archives.organization.as_ref()).is_none_or(|(own, archives)| own == archives)
}

fn databases<P>(instance: &Instance<P>) -> impl Iterator<Item = (&Address, &str)> {
    instance.shares.iter().filter(|share| matches!(share.kind, ShareKind::Database { .. }) && !share.is_read()).map(|share| (&share.owner, share.object()))
}

fn entry(instance: &Name) -> Subject { Subject { service: Address::from(Segment::Instance(instance.clone())).to_string(), name: ENTRY.to_owned() } }

pub(super) fn entries<'placed, P: 'placed>(named: &Environment, instances: impl IntoIterator<Item = &'placed Instance<P>>) -> impl Iterator<Item = Subject> {
    let shared = named.backup.as_ref().is_some_and(|policy| policy.branches.is_some()).then_some(instances);
    shared.into_iter().flatten().map(|instance| entry(instance.name()))
}

// --- [PREVIEWS]

impl Original<'_> {
    pub(crate) async fn branch(self, operator: &Operator<'_>, named: &Environment, instance: &Instance<Hosting>) -> Result<Option<ServerBranch>, DeploymentError> {
        let refuse = |reason: String| unsupported_by(instance.name(), reason);
        let source = environment(self.document, self.environment)?;
        let copied = subjects(self.document, source);
        let wanted = databases(instance).filter(|(owner, _)| copied.contains(&subject(owner))).collect::<BTreeMap<_, _>>();
        if wanted.is_empty() {
            return Ok(None);
        }
        let archives = source.backup.as_ref().and_then(|policy| policy.branches.as_ref());
        let archives = archives.filter(|archives| managed(instance).is_some_and(|offering| shares_storage(offering, archives)));
        let archives = archives.ok_or_else(|| refuse(format!("a preview starts there from a branch, and the `backup` of {} states no `branches` in its region and organization", self.environment)))?;
        let state = ClaimStore::declared(self.document, operator.host, Some(source)).await?.read(self.environment).await?;
        let holds = |branch: &ArchiveBranch| branch.archives.iter().filter(|(owner, archive)| wanted.get(owner) == Some(&archive.database.as_str())).count();
        let held = newest(&state).into_values().map(|found @ (_, _, branch, _)| (holds(branch), found)).filter(|(count, _)| *count > 0).max_by_key(|(count, _)| *count);
        let missing = || refuse(format!("no branch holds sanitized archives of its databases. `backup create {} --sanitized` makes one", self.environment));
        let (_, (_, server, branch, archive)) = held.ok_or_else(missing)?;
        let stated = named.instances.iter().find(|declared| instance.declared.as_ref() == Some(&declared.id)).and_then(|declared| declared.major);
        stated.is_none_or(|major| major == server.major).ok_or_else(|| refuse(format!("the archives of {} are on PostgreSQL {}. State that `major`, or none", self.environment, server.major)))?;
        let account = operator.supplier_accounts().await?.database_account(instance.name(), archives).await?;
        let found = (&*account as &dyn Supplier<Server>).recorded(archive).await?.ok_or_else(missing)?;
        let longest = (&*account as &dyn Access).copying(&found, &Point::Latest)?.lifetime;
        Ok(Some(ServerBranch {
            environment: self.environment.clone().into(),
            offering: archives.clone(),
            major: server.major,
            archive: archive.clone(),
            archives: branch.archives.iter().filter(|(owner, archive)| wanted.get(owner) == Some(&archive.database.as_str())).map(|(owner, archive)| (owner.clone(), archive.clone())).collect(),
            expires: self.expires,
            longest: longest.and_then(|longest| longest.unsigned_abs().try_into().ok()),
        }))
    }
}

impl ServerBranch {
    pub(crate) fn serving(&self, declared: &HostedService) -> HostedService {
        match (declared, &self.offering) {
            (HostedService::NeonPostgres(declared), HostedService::NeonPostgres(neon::Postgres { organization, credential, .. })) =>
                HostedService::NeonPostgres(neon::Postgres { organization: organization.clone(), credential: credential.clone(), admits: None, ..declared.clone() }),
            _ => declared.clone(),
        }
    }
}

// --- [CHECKOUTS]

pub(crate) async fn shared(run: &Run, document: &Document, named: &Environment, host: &Host, owners: &BTreeSet<Address>) -> Result<Vec<SharedBranch>, DeploymentError> {
    let policy = named.backup.as_ref().ok_or_else(|| refused(named.id.name(), "declares no `backup`"))?;
    let reading = run.bounded(async || {
        let accounts = Secrets::caller(host).await?.accounts();
        let repository = repository_as(&document.backend, named.id.name(), ArchiveFolder::Sanitized, &policy.store, policy.store.credential_scope(), &accounts).await?;
        let listed = repository.list(None, Versions::Current).await?.archives.into_iter().filter(|archive| archive.subject.name == ENTRY).unique_by(|archive| archive.subject.service.clone());
        let reading = stream::iter(listed).then(async |archive| {
            let file = repository.download(&archive, NamedTempFile::new()?).await?;
            Ok::<_, DeploymentError>(zirbana::decoding::read::<SharedBranch>(&fs_err::tokio::read(file.path()).await?)?)
        });
        reading.try_collect::<Vec<_>>().await
    });
    let (_, chosen) = reading.await?.into_iter().fold((owners.clone(), Vec::new()), |(left, chosen), shared| {
        let held = shared.archives().map(|(owner, _)| owner.clone()).filter(|owner| left.contains(owner)).collect::<BTreeSet<_>>();
        let found = (!held.is_empty()).then_some(shared);
        (&left - &held, chosen.into_iter().chain(found).collect())
    });
    Ok(chosen)
}

pub(crate) async fn branch(
    (run, operator, claim): (&Run, &Operator<'_>, &Claim),
    environment: &Name,
    shared: &[SharedBranch],
    owners: &BTreeSet<Address>,
    expires: Option<Timestamp>,
) -> Result<(BTreeMap<Address, CopiedResource>, BTreeMap<Address, BranchedDatabase>), DeploymentError> {
    let accounts = &run.bounded(async || Ok::<_, DeploymentError>(Secrets::caller(operator.host).await?.accounts())).await?;
    let branching = Branching { run, operator, accounts, claim };
    branching.settle().await?;
    let copying = stream::iter(shared).then(async |shared| {
        let (Administrator { connection: Connection { endpoint: Endpoint { host, port, .. }, trust, .. }, login, .. }, expires) = Box::pin(branching.copy(shared, expires)).await?;
        let tls = tls(trust);
        let copied = shared.archives().filter(|(owner, _)| owners.contains(*owner)).map(|(owner, BranchedArchive { archive, captured, database })| {
            let connection = connection::Connection { host: &host, port, tls: &tls, user: &login.user, password: &login.password, database, .. };
            let url = connection.url("").map_err(|unusable| refused(owner, format!("has no address on its branch: {unusable}")))?.to_string();
            let source = CopySource::Branch { name: environment.clone().into(), archive: *archive, server: shared.object.identity.id.clone() };
            let resource = CopiedResource { source, captured: *captured, cleared: None };
            Ok::<_, DeploymentError>(((owner.clone(), resource), (owner.clone(), BranchedDatabase { url, environment: environment.clone().into(), expires })))
        });
        copied.collect::<Result<Vec<_>, _>>()
    });
    let copied = copying.try_collect::<Vec<_>>().await?.into_iter().flatten().unzip();
    let serving = shared.iter().filter_map(|shared| Some(&shared.server.branch.as_ref()?.instance.0)).collect();
    let reaped = branching.reap(&serving).await;
    reaped.unwrap_or_else(|unreaped| tracing::warn!(error = %Report::new(unreaped), "a former branch of this checkout stays until its supplier ends it"));
    Ok(copied)
}

// --- [ARCHIVES]

pub(super) fn copied<'placed, P>(document: &Document, named: &Environment, instances: &'placed [Instance<P>]) -> impl Iterator<Item = (&'placed Name, Vec<&'placed Address>)> + use<'placed, P> {
    let copied = subjects(document, named);
    let owners = move |instance: &'placed Instance<P>| databases(instance).map(|(owner, _)| owner).filter(|owner| copied.contains(&subject(owner))).collect::<Vec<_>>();
    instances.iter().map(move |instance| (instance.name(), owners(instance))).filter(|(_, owners)| !owners.is_empty())
}

async fn latest(run: &Run, repository: &Repository, owners: &[&Address]) -> Result<(BTreeMap<Address, Archive>, BTreeMap<Address, BranchedArchive>), DeploymentError> {
    let selecting = run.bounded(async || {
        let selecting = stream::iter(owners).then(async |owner| Ok::<_, DeploymentError>(repository.select(&subject(owner), &Selection::Latest).await?.map(|archive| ((*owner).clone(), archive))));
        selecting.try_filter_map(async |found| Ok(found)).try_collect::<BTreeMap<_, _>>().await
    });
    let selected = selecting.await?;
    let branched = selected.iter().map(|(owner, Archive { id, captured, .. })| {
        (owner.clone(), BranchedArchive { archive: *id, captured: *captured, database: resource_name(owner, ServiceKind::Resource(ResourceKind::Postgres)) })
    });
    let branched = branched.collect();
    Ok((selected, branched))
}

pub(super) async fn are_behind<P>(
    run: &Run,
    archives: &Archives<'_>,
    (repository, state): (&Repository, &Snapshot),
    instances: &[Instance<P>],
    is_past: impl Fn(Timestamp) -> bool,
) -> Result<bool, DeploymentError> {
    let current = newest(state);
    let comparing = stream::iter(copied(archives.operator.document, archives.named, instances)).then(async |(instance, owners)| {
        let (_, latest) = latest(run, repository, &owners).await?;
        let branch = current.get(instance).map(|(_, _, branch, _)| &branch.archives);
        let changed = latest.iter().filter(|(owner, archive)| branch.and_then(|archives| archives.get(*owner)) != Some(*archive)).map(|(_, archive)| archive.captured).collect::<Vec<_>>();
        Ok::<_, DeploymentError>(!changed.is_empty() && (changed.len() == owners.len() || changed.into_iter().any(&is_past)))
    });
    Ok(comparing.try_collect::<Vec<_>>().await?.contains(&true))
}

pub(super) async fn renew<P>(run: &Run, archives: &Archives<'_>, instances: &[Instance<P>], made: Backups) -> Result<Backups, DeploymentError> {
    let Archives { operator, named, policy, .. } = archives;
    let Some(offering) = &policy.branches else { return Ok(made) };
    let renewing = operator.claimed(run, Scope::write([root()]), format!("backup create {} --sanitized", operator.name()), async |claim| {
        let branching = Branching { run, operator, accounts: operator.supplier_accounts().await?, claim };
        branching.settle().await?;
        let repository = run.bounded(async || archives.sanitized().await).await?;
        let loading = stream::iter(copied(operator.document, named, instances)).then(async |(instance, owners)| {
            let loading = async {
                Box::pin(branching.load((offering, &repository), instance, &owners)).await?;
                branching.share(&repository, instance).await
            };
            let loaded = match loading.await {
                Err(ended @ DeploymentError::Ended { .. }) => return Err(ended),
                loaded => DeploymentError::contained(loaded)?,
            };
            Ok::<_, DeploymentError>(loaded.map_err(|error| failure(instance, error)))
        });
        let failures = loading.try_collect::<Vec<_>>().await?.into_iter().filter_map(Result::err).collect::<Vec<_>>();
        let unreaped = DeploymentError::contained(branching.reap(&instances.iter().map(Instance::name).collect()).await)?.err().map(|error| failure(root(), error));
        let servers = newest(&claim.state()).into_iter().map(|(instance, (.., server))| (instance.clone(), server.identity.id.clone())).collect::<BTreeMap<_, _>>();
        Ok((servers, iter::chain(failures, unreaped).collect()))
    });
    let renewed = match renewing.await {
        Err(ended @ DeploymentError::Ended { .. }) => return Err(ended),
        renewed => DeploymentError::contained(renewed)?,
    };
    let (servers, failures) = renewed.unwrap_or_else(|error| (BTreeMap::new(), vec![failure(root(), error)]));
    Ok(Backups { failures: made.failures.into_iter().chain(failures).collect(), branches: servers, ..made })
}

fn failure(service: impl fmt::Display, error: DeploymentError) -> Failure {
    Failure { subject: Subject { service: service.to_string(), name: "branch".to_owned() }, reason: Report::new(error).to_string() }
}

pub(super) async fn prune(run: &Run, document: &Document, named: &Environment, host: &Host) -> Result<(), DeploymentError> {
    let operator = &Operator::connecting(run, document, Some(named), host);
    let state = run.bounded(async || operator.state().await).await?;
    if state.archive_servers().next().is_none() {
        return Ok(());
    }
    let instances = placement(document, named, &state.native())?.resources.instances;
    let pruning = operator.claimed(run, Scope::write([root()]), format!("backup prune {}", operator.name()), async |claim| {
        let branching = Branching { run, operator, accounts: operator.supplier_accounts().await?, claim };
        branching.settle().await?;
        branching.reap(&instances.iter().map(Instance::name).collect()).await
    });
    pruning.await
}

pub(crate) async fn remove(
    accounts: &Accounts,
    server: &ArchiveServer,
    object: &ObjectReference,
    step: &mut Step<'_, Infrastructure, DeploymentError>,
) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let account = accounts.database_account(&step.change.address, &server.offering).await?;
    step.remove(&*account as &dyn Supplier<Server>, object).await?;
    Ok(Outputs::default())
}

impl Branching<'_> {
    async fn load(&self, (offering, repository): (&HostedService, &Repository), instance: &Name, owners: &[&Address]) -> Result<(), DeploymentError> {
        let (selected, archives) = latest(self.run, repository, owners).await?;
        let state = self.claim.state();
        if archives.is_empty() || newest(&state).get(instance).is_some_and(|(_, _, branch, _)| branch.archives == archives) {
            return Ok(());
        }
        let downloading = self.run.bounded(async || {
            let downloading = stream::iter(&selected).then(async |(owner, archive)| {
                let file = repository.download(archive, NamedTempFile::new()?).await?;
                let manifest = ArchivedDatabase::read(&mut File::from_std(file.reopen()?)).await?;
                Ok::<_, DeploymentError>(((owner.clone(), file), manifest.reader.major()))
            });
            downloading.try_collect::<Vec<_>>().await
        });
        let (files, majors): (BTreeMap<_, _>, Vec<_>) = downloading.await?.into_iter().unzip();
        let major = majors.into_iter().max().and_then(NonZero::new).ok_or_else(|| refused(instance, "has an archive that names no PostgreSQL version"))?;
        let docker = self.run.bounded(async || self.operator.docker(None, &state).await).await?;
        let (server, major) = self.root(offering, major).await?;
        let id = Uuid::now_v7();
        let (address, branch) = (root().child(Segment::Snapshot(Name::try_new(format!("archive-{id}"))?)), ArchiveBranch { root: server, instance: instance.clone().into(), archives, expires: None });
        let work = ArchiveServer { resource: format!("archive-{instance}"), offering: offering.clone(), major, branch: Some(branch) };
        let ordering = Change { references: BTreeSet::from([root()]), ..change(&self.claim.state(), address, Action::Create, work.into()) };
        self.perform(ordering, Some(Filling::Archives(&Contents { docker, files }))).await.map(drop)
    }

    async fn share(&self, repository: &Repository, instance: &Name) -> Result<(), DeploymentError> {
        let state = self.claim.state();
        let Some((address, server, branch, object)) = newest(&state).remove(instance) else { return Ok(()) };
        let id = address.segments().last().and_then(|segment| if let Segment::Snapshot(name) = segment { name.as_ref().strip_prefix("archive-")?.parse::<Uuid>().ok() } else { None });
        let Some((id, captured)) = id.zip(branch.archives.values().map(|archive| archive.captured).max()) else { return Ok(()) };
        let file = NamedTempFile::new()?;
        serde_json::to_writer(file.reopen()?, &SharedBranch { server: server.clone(), object: object.clone() })?;
        let capture = Capture { subject: &entry(instance), id, captured, expiry: Expiry::Scheduled, description: &object.identity.id, file: file.path(), .. };
        self.run.bounded(async || Ok::<_, DeploymentError>(repository.save(capture).await?)).await.map(drop)
    }

    async fn copy(&self, SharedBranch { server, object }: &SharedBranch, expires: Option<Timestamp>) -> Result<(Administrator, Option<Timestamp>), DeploymentError> {
        let shared = server.branch.as_ref().ok_or_else(|| refused(&object.identity.id, "holds no archives"))?;
        let account = self.accounts.database_account(&shared.instance.0, &server.offering).await?;
        let gone = || refused(&shared.instance.0, format!("its branch {} is gone at the supplier. `backup create --sanitized` makes another", object.identity.id));
        let reading = async || Ok::<_, DeploymentError>((&*account as &dyn Supplier<Server>).recorded(object).await?.ok_or_else(gone)?);
        let found = self.run.bounded(reading).await?;
        let longest = (&*account as &dyn Access).copying(&found, &Point::Latest)?.lifetime.map(|longest| Timestamp::now() + longest);
        let expires = [expires, longest].into_iter().flatten().min();
        let branch = ArchiveBranch { root: object.clone(), expires, ..shared.clone() };
        let work = ArchiveServer { resource: format!("checkout-{}", shared.instance.0), branch: Some(branch), ..server.clone() };
        let (address, drawn) = (root().child(Segment::Snapshot(Name::try_new(format!("archive-{}", Uuid::now_v7()))?)), Mutex::new(None));
        self.perform(change(&self.claim.state(), address.clone(), Action::Create, work.into()), Some(Filling::Login(&drawn))).await?;
        let administrator = drawn.into_inner().ok_or_else(|| refused(&address, "recorded no login"))?;
        Ok((administrator, expires))
    }

    async fn root(&self, offering: &HostedService, major: NonZero<u16>) -> Result<(ObjectReference, NonZero<u16>), DeploymentError> {
        let (state, address) = (self.claim.state(), root());
        let recorded = state.archive_servers().find(|(held, _)| **held == address).map(|(_, server)| server);
        let moved = recorded.filter(|server| !shares_storage(&server.offering, offering));
        moved.map_or(Ok(()), |server| {
            let reason = format!("is {}, and `branches` now names another region or organization. Leave `branches` out, run `destroy`, and state it again", server.offering);
            Err(refused(&address, reason))
        })?;
        let major = recorded.map_or(major, |server| server.major);
        let work = ArchiveServer { resource: format!("copies-{}", self.operator.name()), offering: offering.clone(), major, branch: None };
        let action = if state.object(&address).is_some() { Action::Update } else { Action::Create };
        let outputs = self.perform(change(&state, address.clone(), action, work.into()), None).await?;
        let server = outputs.outputs_of::<ArchiveServer>().map(|supplied| supplied.object.clone()).ok_or_else(|| refused(&address, "recorded no server"))?;
        Ok((server, major))
    }

    async fn settle(&self) -> Result<(), DeploymentError> {
        let (claim, state) = (self.claim, self.claim.state());
        let open = |state: &Snapshot, address: &Address| state.record(address).and_then(Record::open).filter(|request| request.action != Action::Remove).cloned();
        match open(&state, &root()) {
            Some(request) if request.is_sent() => drop(self.perform(request.resumed(root()), None).await?),
            Some(_) => claim.record(&root(), |record| record.reject("the command ended before it ordered the server".to_owned())).await?,
            None => (),
        }
        let left = state.archive_servers().filter(|(_, server)| server.branch.is_some()).filter_map(|(address, _)| Some((address.clone(), open(&state, address)?)));
        let settling = stream::iter(left).then(async |(address, request)| {
            let reason = "the command that loaded it ended before it was whole".to_owned();
            let withdrawing = claim.record(&address, |record| match record.stage::<BranchStage>() {
                Some(_) => record.withdraw(reason, BranchStage::undo::<DeploymentError>),
                None => {
                    record.reject(reason);
                    Ok(())
                }
            });
            withdrawing.await?.map_err(|fault| refused(&address, format!("cannot be removed, as {fault}")))?;
            let removing = open(&claim.state(), &address).map(async |_| self.perform(request.resumed(address.clone()), None).await);
            let removed = OptionFuture::from(removing).await.transpose();
            if open(&claim.state(), &address).is_some() { removed.map(drop) } else { Ok(()) }
        });
        DeploymentError::all(settling.collect::<Vec<_>>().await.into_iter().filter_map(Result::err))?;
        self.forget().await
    }

    async fn reap(&self, serving: &BTreeSet<&Name>) -> Result<(), DeploymentError> {
        let state = self.claim.state();
        let current = newest(&state).into_iter().filter(|(instance, _)| serving.contains(instance)).map(|(_, (address, ..))| address).collect::<BTreeSet<_>>();
        let former = state.archive_branches().filter(|(address, ..)| !current.contains(address)).collect_vec();
        let Some((_, ArchiveServer { offering, .. }, ..)) = former.first() else { return self.forget().await };
        let account = self.accounts.database_account(root(), offering).await?;
        let copied = self.run.bounded(async || {
            let parents = (&*account as &dyn Supplier<Server>).discover().try_filter_map(async |server| Ok(server.observed.parent));
            Ok::<_, DeploymentError>(pin!(parents).try_collect::<BTreeSet<_>>().await?)
        });
        let copied = copied.await?;
        let leaving = former.into_iter().filter(|(.., object)| !copied.contains(&object.identity.id));
        let removing = stream::iter(leaving).then(async |(address, server, _, object)| {
            let removal = Change { within: Some(LONGEST_LOAD), ..change(&state, address.clone(), Action::Remove, Work::None) };
            Executor { run: self.run, claim: self.claim, .. }.perform(removal, async |step| Box::pin(remove(self.accounts, server, object, step)).await).await.map(drop)
        });
        DeploymentError::all(removing.collect::<Vec<_>>().await.into_iter().filter_map(Result::err))?;
        self.forget().await
    }

    async fn forget(&self) -> Result<(), DeploymentError> {
        let forgetting = self.claim.update(|state| {
            state.records.retain(|address, record| !root().contains(address) || !record.is_vacant());
            Ok::<_, StateFailure>(())
        });
        Ok(forgetting.await?)
    }

    async fn perform(&self, change: Change<Infrastructure>, contents: Option<Filling<'_>>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (Self { run, claim, .. }, state) = (*self, self.claim.state());
        let change = Change { within: Some(LONGEST_LOAD), ..change };
        Executor { run, claim, .. }.perform(change, async |step| Box::pin(self.proceed(&state, contents, step)).await).await
    }

    async fn proceed(&self, state: &Snapshot, contents: Option<Filling<'_>>, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (operator, address) = (self.operator, step.change.address.clone());
        let archives = ArchiveServer::work(&step.request.work).cloned().ok_or_else(|| refused(&address, "orders no server for copies"))?;
        let account = self.accounts.database_account(&address, &archives.offering).await?;
        let suppliers: &dyn Supplier<Server> = &*account;
        let (capacity, version) = (archives.capacity(), archives.major.to_string());
        let expires_at = archives.branch.as_ref().and_then(|branch| branch.expires);
        let request = |origin, sources| servers::Request { name: &archives.resource, origin, capacity: &capacity, network: None, sources, expires_at };
        let object = match &archives.branch {
            None => {
                let (sources, empty) = (sources(&archives.offering).await?, servers::Origin::Empty { engine: Engine::Postgres, version: Some(&version), administrator: None });
                let object = match state.object(&address) {
                    Some(object) => object.clone(),
                    None => step.create(suppliers, request(empty, sources.as_ref())).await?.0,
                };
                step.change(suppliers, &object, servers::Change { capacity: Some(&capacity), sources: sources.as_ref().map(SourceChange::Replace), .. }, None).await?;
                object
            }
            Some(branch) => {
                let performing = async |step: &mut Step<'_, Infrastructure, DeploymentError>, stage| match stage {
                    BranchStage::Ordering => {
                        let (object, _) = step.create(suppliers, request(servers::Origin::Restored { server: &branch.root.identity.id, point: &Point::Latest }, None)).await?;
                        Ok(Next::Stage(BranchStage::Loading(object)))
                    }
                    BranchStage::Loading(object) => {
                        let filling = contents.ok_or_else(|| refused(&address, "was ordered by a command that has ended"))?;
                        let server = step.change(suppliers, &object, servers::Change { capacity: Some(&capacity), .. }, None).await?;
                        let Contents { docker, files } = match filling {
                            Filling::Archives(contents) => contents,
                            Filling::Login(drawn) => {
                                let issuing = (&*account as &dyn Access).issue_administrator(&object, Route::Public, None, step.request.id, step.remaining()?);
                                *drawn.lock() = Some(step.bounded(issuing).await??);
                                return Ok(Next::Complete(object));
                            }
                        };
                        let image = pinned(postgres_image(&Installation::default()));
                        let opened = archives.opened(operator, branch, Arc::clone(&account), (object.clone(), server));
                        let loading = async |server: zirbana_postgres::Server<'_>, _: &Connection| {
                            for (owner, BranchedArchive { database, .. }) in &branch.archives {
                                let file = files.get(owner).ok_or_else(|| refused(owner, "was read with no contents"))?;
                                let loaded = server.administrator.load((docker, &NAMESPACE, &image), File::from_std(file.reopen()?), (database, server.owner)).await;
                                loaded.map_err(|failure| DeploymentError::from(failure).at(owner.clone()))?;
                            }
                            Ok(())
                        };
                        Box::pin(opened.administer(state, const { NonZero::<usize>::MIN }, &*step, loading)).await?;
                        Ok(Next::Complete(object))
                    }
                    BranchStage::Removing { branch, reason } => {
                        let left = match branch {
                            Some(branch) => vec![branch],
                            None => {
                                let left = step.abandoned(suppliers).await?;
                                step.bounded(join_all(left.iter().map(|(owner, left)| suppliers.record(left, Some(*owner))))).await?.into_iter().collect::<Result<Vec<_>, _>>()?
                            }
                        };
                        for branch in &left {
                            step.remove(suppliers, branch).await?;
                        }
                        Ok(Next::Undone { reason })
                    }
                };
                step.proceed(BranchStage::Ordering, performing, BranchStage::undo).await?
            }
        };
        Ok(ArchiveServer::complete(Supplied { object, origin: Origin::Create, details: () }, ()))
    }
}

async fn sources(offering: &HostedService) -> Result<Option<BTreeSet<Source>>, DeploymentError> {
    let Some(admits) = offering.terms().admits else { return Ok(None) };
    let runner = OptionFuture::from(admits.contains(&Admission::Runner).then(public_address)).await.transpose()?;
    let ranges = admits.iter().filter_map(|admission| match admission {
        Admission::Range(range) => Some(*range),
        Admission::Runner => None,
    });
    Ok(Some(ranges.chain(runner).map(Source::Network).collect()))
}
