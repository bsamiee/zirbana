use core::num::NonZero;
use core::pin::pin;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::OptionFuture;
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
use zirbana::provider::{Admission, neon};
use zirbana::reference::{Address, Origin, Segment};
use zirbana_accounts::{ObjectReference, Supplier};
use zirbana_backup::{Archive, Capture, Expiry, Repository, Selection, Subject, Versions};
use zirbana_managed_databases::copies::CopyOrder;
use zirbana_managed_databases::servers::{self, Endpoint, Engine, Point, Server, Source, SourceChange};
use zirbana_managed_databases::{Administrator, ServerClient, public_address};
use zirbana_placement::catalog::postgres_image;
use zirbana_placement::services::{Hosting, Instance, ShareKind, resource_name};
use zirbana_postgres::connection::Connection;
use zirbana_postgres::docker::ArchivedDatabase;
use zirbana_postgres::installation::Installation;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::{Action, Change};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Record;
use zirbana_state::Scope;

use super::sanitized::{copied, subject, subjects};
use super::server_copies::{CopiedServer, Copier, LONGEST, limited};
use super::{Archives, CreatedArchives, refused};
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::changes::execution::Executor;
use crate::containers::pinned;
use crate::definition::target::placement;
use crate::errors::unsupported_by;
use crate::operator::{Claimed, Context, Operator};
use crate::plan::Original;
use crate::services::Administration;
use crate::services::hosted::{managed, tls};
use crate::state::Snapshot;
use crate::state::checkouts::BranchedDatabase;
use crate::state::copies::{CopiedResource, CopySource};
use crate::state::work::branches::{ArchiveServer, BranchedArchive, ServerBranch};
use crate::state::work::duties::ArchiveFolder;
use crate::state::work::servers::{ArchiveBranch, ServerCopy};
use crate::state::work::{Infrastructure, Supplied, Work};

// --- [VALUES] --------------------------------------------------------------------------

const ENTRY: &str = "branch";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SharedBranch {
    copy: ServerCopy,
    object: ObjectReference,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ADDRESSES]

pub(super) fn root() -> Address { Address::from(Segment::Services).child(Segment::Backup) }

fn newest(state: &Snapshot) -> BTreeMap<&Name, ArchiveBranch<'_>> { state.archive_branches().map(|branch| (&branch.copy.instance.0, branch)).collect() }

fn new_branch() -> Result<Address, DeploymentError> { Ok(root().child(Segment::Snapshot(Name::try_new(format!("archive-{}", Uuid::now_v7()))?))) }

pub(crate) fn shares_storage(offering: &HostedService, archives: &HostedService) -> bool {
    let (HostedService::NeonPostgres(own), HostedService::NeonPostgres(archives)) = (offering, archives) else { return false };
    own.region == archives.region && own.organization.as_ref().zip(archives.organization.as_ref()).is_none_or(|(own, archives)| own == archives)
}

fn entry(instance: &Name) -> Subject { Subject { service: Address::from(Segment::Instance(instance.clone())).to_string(), name: ENTRY.to_owned() } }

pub(super) fn entries<'placed, P: 'placed>(named: &Environment, instances: impl IntoIterator<Item = &'placed Instance<P>>) -> impl Iterator<Item = Subject> {
    let shared = named.backup.as_ref().is_some_and(|policy| policy.branches.is_some()).then_some(instances);
    shared.into_iter().flatten().map(|instance| entry(instance.name()))
}

// --- [PREVIEWS]

impl<'plan> Original<'plan> {
    pub(crate) fn operator<'run>(self, context: &Context<'run>) -> Result<Operator<'run>, DeploymentError>
    where 'plan: 'run {
        Context::new(context.run, context.host, self.document).operator(self.environment)
    }

    pub(crate) async fn branch(self, operator: &Operator<'_>, instance: &Instance<Hosting>) -> Result<Option<ServerBranch>, DeploymentError> {
        let refuse = |reason: String| unsupported_by(instance.name(), reason);
        let source = self.operator(operator)?;
        let copied = subjects(&source);
        let own = instance.shares.iter().filter(|share| matches!(share.kind, ShareKind::Database { .. }) && !share.is_read() && copied.contains(&subject(&share.owner)));
        let wanted = own.map(|share| (&share.owner, share.object())).collect::<BTreeMap<_, _>>();
        if wanted.is_empty() {
            return Ok(None);
        }
        let archives = source.environment.backup.as_ref().and_then(|policy| policy.branches.as_ref());
        let archives = archives.filter(|archives| managed(instance).is_some_and(|offering| shares_storage(offering, archives)));
        let archives = archives.ok_or_else(|| refuse(format!("a preview starts there from a branch, and the `backup` of {} states no `branches` in its region and organization", self.environment)))?;
        let state = source.state().await?;
        let archived = |copy: &ServerCopy| {
            let wanted = copy.archives.iter().filter(|(owner, archive)| wanted.get(owner) == Some(&archive.database.as_str()));
            wanted.map(|(owner, archive)| (owner.clone(), archive.clone())).collect::<BTreeMap<_, _>>()
        };
        let missing = || refuse(format!("no branch holds sanitized archives of its databases. `backup create {} --sanitized` makes one", self.environment));
        let branches = newest(&state).into_values().map(|branch| (archived(branch.copy), branch)).filter(|(archives, _)| !archives.is_empty());
        let (archived, ArchiveBranch { copy, object, .. }) = branches.max_by_key(|(archives, _)| archives.len()).ok_or_else(missing)?;
        let stated = operator.environment.instances.iter().find(|declared| instance.declared.as_ref() == Some(&declared.id)).and_then(|declared| declared.major);
        stated.is_none_or(|major| major == copy.major).ok_or_else(|| refuse(format!("the archives of {} are on PostgreSQL {}. State that `major`, or none", self.environment, copy.major)))?;
        let service = operator.accounts.database_account(instance.name(), archives).await?;
        let server = (&*service as &dyn Supplier<Server>).recorded(object).await?.ok_or_else(missing)?;
        let longest = service.copying(&server, &Point::Latest)?.lifetime;
        Ok(Some(ServerBranch {
            environment: self.environment.clone().into(),
            offering: archives.clone(),
            major: copy.major,
            archive: object.clone(),
            archives: archived,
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

impl Operator<'_> {
    pub(crate) async fn shared_branches(&self, owners: &BTreeSet<Address>) -> Result<Vec<SharedBranch>, DeploymentError> {
        let policy = self.environment.backup.as_ref().ok_or_else(|| refused(self.name(), "declares no `backup`"))?;
        let reading = self.run.bounded(async || {
            let repository = self.as_caller().archive_folder(ArchiveFolder::Sanitized, &policy.store).await?;
            let listed = repository.list(None, Versions::Current).await?.archives.into_iter().filter(|archive| archive.subject.name == ENTRY).unique_by(|archive| archive.subject.service.clone());
            let reading = stream::iter(listed).then(async |archive| {
                let file = repository.download(&archive, NamedTempFile::new()?).await?;
                Ok::<_, DeploymentError>(zirbana::decoding::read::<SharedBranch>(&fs_err::tokio::read(file.path()).await?)?)
            });
            reading.try_collect::<Vec<_>>().await
        });
        let (_, chosen) = reading.await?.into_iter().fold((owners.clone(), Vec::new()), |(left, chosen), shared| {
            let held = shared.copy.archives.keys().filter(|owner| left.contains(*owner)).cloned().collect::<BTreeSet<_>>();
            let found = (!held.is_empty()).then_some(shared);
            (&left - &held, chosen.into_iter().chain(found).collect())
        });
        Ok(chosen)
    }

    pub(super) async fn prune_branches(&self) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        if !state.records.keys().any(|address| root().contains(address)) {
            return Ok(());
        }
        let instances = placement(self.document, self.environment, &state.native())?.resources.instances;
        let pruning = self.claimed(Scope::write([root()]), format!("backup prune {}", self.name()), async |claimed| {
            let copier = Copier::new(claimed);
            copier.settle_branches().await?;
            copier.reap(&instances.iter().map(Instance::name).collect()).await
        });
        pruning.await
    }
}

impl Claimed<'_, Context<'_>> {
    pub(crate) async fn branch(
        &self,
        environment: &Name,
        shared: &[SharedBranch],
        owners: &BTreeSet<Address>,
        expires: Option<Timestamp>,
    ) -> Result<(BTreeMap<Address, CopiedResource>, BTreeMap<Address, BranchedDatabase>), DeploymentError> {
        let copier = Copier { claimed: *self, accounts: Accounts::caller(self.host) };
        copier.settle_branches().await?;
        let copying = stream::iter(shared).then(async |SharedBranch { copy, object }| {
            let source = copier.source(&copy.instance, &copy.offering, object).await?;
            let order = self.run.bounded(async || Ok::<_, DeploymentError>(limited(CopyOrder::prepare(&source, Point::Latest).await?, &*source.service, expires)?)).await?;
            let expires = order.expires_at;
            let order = ServerCopy { resource: format!("checkout-{}", copy.instance.0), copy: order, ..copy.clone() };
            let addressing = async |CopiedServer { administrator, .. }: &CopiedServer<'_>, _: &Step<'_, Infrastructure, DeploymentError>| {
                let Administrator { endpoint: Endpoint { host, port, .. }, trust, login, .. } = administrator;
                let tls = tls(trust.clone());
                let addressed = copy.archives.iter().filter(|(owner, _)| owners.contains(*owner)).map(|(owner, BranchedArchive { archive, captured, database })| {
                    let connection = Connection { host, port: *port, tls: &tls, user: &login.user, password: &login.password, database, .. };
                    let url = connection.url("").map_err(|unusable| refused(owner, format!("has no address on its branch: {unusable}")))?.to_string();
                    let source = CopySource::Branch { name: environment.clone().into(), archive: *archive, server: object.identity.id.clone() };
                    let resource = CopiedResource { source, captured: *captured, cleared: None };
                    Ok::<_, DeploymentError>(((owner.clone(), resource), (owner.clone(), BranchedDatabase { url, environment: environment.clone().into(), expires })))
                });
                addressed.collect::<Result<Vec<_>, _>>()
            };
            Box::pin(copier.copy(&new_branch()?, order, addressing)).await
        });
        let copied = copying.try_collect::<Vec<_>>().await?.into_iter().flatten().unzip();
        let serving = shared.iter().map(|shared| &shared.copy.instance.0).collect();
        let reaped = copier.reap(&serving).await;
        reaped.unwrap_or_else(|unreaped| tracing::warn!(error = %Report::new(unreaped), "a former branch of this checkout stays until its supplier ends it"));
        Ok(copied)
    }
}

// --- [ARCHIVES]

async fn latest(context: &Context<'_>, repository: &Repository, owners: &[&Address]) -> Result<BTreeMap<Address, Archive>, DeploymentError> {
    let selecting = context.run.bounded(async || {
        let selecting = stream::iter(owners).then(async |owner| Ok::<_, DeploymentError>(repository.select(&subject(owner), &Selection::Latest).await?.map(|archive| ((*owner).clone(), archive))));
        selecting.try_filter_map(async |found| Ok(found)).try_collect().await
    });
    selecting.await
}

fn branched(archives: &BTreeMap<Address, Archive>) -> BTreeMap<Address, BranchedArchive> {
    let named = |owner| resource_name(owner, ServiceKind::Resource(ResourceKind::Postgres));
    archives.iter().map(|(owner, Archive { id, captured, .. })| (owner.clone(), BranchedArchive { archive: *id, captured: *captured, database: named(owner) })).collect()
}

impl Archives<'_> {
    pub(super) async fn are_branches_behind<P>(&self, repository: &Repository, state: &Snapshot, instances: &[Instance<P>], is_past: impl Fn(Timestamp) -> bool) -> Result<bool, DeploymentError> {
        let current = newest(state);
        let comparing = stream::iter(copied(&self.operator, instances)).then(async |(instance, owners)| {
            let latest = branched(&latest(&self.operator, repository, &owners).await?);
            let branch = current.get(instance.name()).map(|branch| &branch.copy.archives);
            let changed = latest.iter().filter(|(owner, archive)| branch.and_then(|archives| archives.get(*owner)) != Some(*archive)).map(|(_, archive)| archive.captured).collect::<Vec<_>>();
            Ok::<_, DeploymentError>(!changed.is_empty() && (changed.len() == owners.len() || changed.into_iter().any(&is_past)))
        });
        Ok(comparing.try_collect::<Vec<_>>().await?.contains(&true))
    }

    pub(super) async fn renew_branches<P>(&self, instances: &[Instance<P>], made: CreatedArchives) -> CreatedArchives {
        let Self { operator, policy, .. } = self;
        let Some(offering) = &policy.branches else { return made };
        let renewing = operator.claimed(Scope::write([root()]), format!("backup create {} --sanitized", operator.name()), async |claimed| {
            let copier = Copier::new(claimed);
            copier.settle_branches().await?;
            let repository = operator.run.bounded(async || self.sanitized().await).await?;
            let copied = copied(operator, instances).map(|(instance, owners)| (instance.name(), owners));
            let loading = stream::iter(copied).then(async |(instance, owners)| {
                let loaded = DeploymentError::unless_ended(Box::pin(copier.load(offering, &repository, instance, &owners)).await)?;
                Ok::<_, DeploymentError>(loaded.err().map(|failure| failure.during(format!("renew the branch of {instance}"))))
            });
            let failures = loading.try_collect::<Vec<_>>().await?;
            let reaped = DeploymentError::contained(copier.reap(&instances.iter().map(Instance::name).collect()).await)?;
            let branches = newest(&claimed.state()).into_iter().map(|(instance, branch)| (instance.clone(), branch.object.identity.id.clone())).collect();
            let reaped = reaped.err().map(|failure| failure.during("remove former branches of sanitized archives"));
            Ok(CreatedArchives { failures: failures.into_iter().flatten().chain(reaped).collect(), branches, ..CreatedArchives::default() })
        });
        made.beside(renewing.await.unwrap_or_else(|failure| CreatedArchives { failures: vec![failure.during("renew the branches of sanitized archives")], ..CreatedArchives::default() }))
    }
}

pub(crate) async fn remove(
    accounts: &Accounts,
    offering: &HostedService,
    object: &ObjectReference,
    step: &mut Step<'_, Infrastructure, DeploymentError>,
) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let service = accounts.database_account(&step.change.address, offering).await?;
    step.remove(&*service as &dyn Supplier<Server>, object).await?;
    Ok(Outputs::default())
}

impl Copier<'_> {
    async fn source(&self, instance: &Name, offering: &HostedService, object: &ObjectReference) -> Result<ServerClient, DeploymentError> {
        let opening = self.claimed.run.bounded(async || Ok::<_, DeploymentError>(ServerClient::open(self.accounts.database_account(instance, offering).await?, object).await?));
        opening.await?.ok_or_else(|| refused(instance, format_args!("its branch {} is gone at the supplier. `backup create --sanitized` makes another", object.identity.id)))
    }

    async fn load(&self, offering: &HostedService, repository: &Repository, instance: &Name, owners: &[&Address]) -> Result<(), DeploymentError> {
        let (run, state) = (self.claimed.run, &self.claimed.state());
        let selected = latest(&self.claimed, repository, owners).await?;
        let archives = branched(&selected);
        if !archives.is_empty() && newest(state).get(instance).is_none_or(|branch| branch.copy.archives != archives) {
            let downloading = run.bounded(async || {
                let downloading = stream::iter(&selected).then(async |(owner, archive)| {
                    let file = repository.download(archive, NamedTempFile::new()?).await?;
                    let manifest = ArchivedDatabase::read(&mut File::from_std(file.reopen()?)).await?;
                    Ok::<_, DeploymentError>(((owner.clone(), file), manifest.reader.major()))
                });
                downloading.try_collect::<Vec<_>>().await
            });
            let (files, majors): (BTreeMap<_, _>, Vec<_>) = downloading.await?.into_iter().unzip();
            let major = majors.into_iter().max().and_then(NonZero::new).ok_or_else(|| refused(instance, "has an archive that names no PostgreSQL version"))?;
            let docker = run.bounded(async || self.claimed.local_docker().await).await?;
            let (root, major) = self.converge_root(offering, major).await?;
            let source = self.source(instance, offering, &root).await?;
            let copy = run.bounded(async || Ok::<_, DeploymentError>(CopyOrder::prepare(&source, Point::Latest).await?)).await?;
            let order = ServerCopy { resource: format!("archive-{instance}"), instance: instance.clone().into(), offering: offering.clone(), major, copy, archives };
            let loading = async |copied: &CopiedServer<'_>, step: &Step<'_, Infrastructure, DeploymentError>| {
                let (image, archives) = (pinned(postgres_image(&Installation::default())), &copied.order.archives);
                let loading = async |server: Administration<'_>| {
                    for ((owner, BranchedArchive { database, .. }), file) in archives.iter().zip(files.values()) {
                        let loaded = server.administrator.load((&docker, &image), File::from_std(file.reopen()?), (database, server.owner)).await;
                        loaded.map_err(|failure| DeploymentError::from(failure).at(owner.clone()))?;
                    }
                    Ok(())
                };
                Box::pin(copied.client.administer(state, Some(step), loading)).await
            };
            Box::pin(self.copy(&new_branch()?, order, loading)).await?;
        }
        self.share(repository, instance).await
    }

    async fn share(&self, repository: &Repository, instance: &Name) -> Result<(), DeploymentError> {
        let state = self.claimed.state();
        let newest = newest(&state).remove(instance).and_then(|branch| Some((branch, branch.copy.archives.values().map(|archive| archive.captured).max()?)));
        let Some((ArchiveBranch { request: id, copy, object, .. }, captured)) = newest else { return Ok(()) };
        let file = NamedTempFile::new()?;
        serde_json::to_writer(file.reopen()?, &SharedBranch { copy: copy.clone(), object: object.clone() })?;
        let capture = Capture { subject: &entry(instance), id, captured, expiry: Expiry::Scheduled, description: &object.identity.id, file: file.path(), .. };
        self.claimed.run.bounded(async || Ok::<_, DeploymentError>(repository.save(capture).await?)).await.map(drop)
    }

    async fn settle_branches(&self) -> Result<(), DeploymentError> {
        let (state, address) = (self.claimed.state(), root());
        let settled = match state.record(&address).and_then(Record::open).filter(|request| request.action != Action::Remove) {
            Some(request) if request.is_sent() => self.order_root(request.resumed(address.clone())).await,
            Some(_) => Ok(self.claimed.claim.record(&address, |record| record.reject("the command ended before it ordered the server".to_owned())).await?),
            None => Ok(()),
        };
        self.forget(&address, settled).await?;
        let settling = stream::iter(state.unfinished_copies().filter(|copy| address.contains(copy))).then(async |copy| self.settle(&copy).await);
        DeploymentError::all(settling.collect::<Vec<_>>().await.into_iter().filter_map(Result::err))
    }

    async fn reap(&self, serving: &BTreeSet<&Name>) -> Result<(), DeploymentError> {
        let state = self.claimed.state();
        let current = newest(&state).into_iter().filter(|(instance, _)| serving.contains(instance)).map(|(_, branch)| branch.address).collect::<BTreeSet<_>>();
        let former = state.archive_branches().filter(|branch| !current.contains(branch.address)).collect::<Vec<_>>();
        let Some(ArchiveBranch { copy: ServerCopy { offering, .. }, .. }) = former.first() else { return Ok(()) };
        let service = self.accounts.database_account(root(), offering).await?;
        let copied = self.claimed.run.bounded(async || {
            let parents = (&*service as &dyn Supplier<Server>).discover().try_filter_map(async |server| Ok(server.observed.parent));
            Ok::<_, DeploymentError>(pin!(parents).try_collect::<BTreeSet<_>>().await?)
        });
        let copied = copied.await?;
        let leaving = former.into_iter().filter(|branch| !copied.contains(&branch.object.identity.id));
        let removing = stream::iter(leaving).then(async |ArchiveBranch { address, copy, object, .. }| {
            let removal = Change { within: Some(LONGEST), ..state.change(address.clone(), Action::Remove, Work::None) };
            let executor = Executor { claimed: self.claimed, .. };
            let removed = executor.perform(removal, async |step| Box::pin(remove(&self.accounts, &copy.offering, object, step)).await).await;
            self.forget(address, removed.map(drop)).await
        });
        DeploymentError::all(removing.collect::<Vec<_>>().await.into_iter().filter_map(Result::err))
    }

    // --- [ROOT]

    async fn converge_root(&self, offering: &HostedService, major: NonZero<u16>) -> Result<(ObjectReference, NonZero<u16>), DeploymentError> {
        let (state, address) = (self.claimed.state(), root());
        let recorded = state.record(&address).and_then(|record| record.live().find_map(|request| request.work_of::<ArchiveServer>()));
        let moved = recorded.filter(|server| !shares_storage(&server.offering, offering));
        moved.map_or(Ok(()), |server| {
            let reason = format!("is {}, and `branches` now names another region or organization. Leave `branches` out, run `destroy`, and state it again", server.offering);
            Err(refused(&address, reason))
        })?;
        let major = recorded.map_or(major, |server| server.major);
        let work = ArchiveServer { resource: format!("copies-{}", self.claimed.name()), offering: offering.clone(), major };
        let action = if state.object(&address).is_some() { Action::Update } else { Action::Create };
        self.order_root(state.change(address.clone(), action, work.into())).await?;
        Ok((self.claimed.state().object(&address).cloned().ok_or_else(|| refused(&address, "recorded no server"))?, major))
    }

    async fn order_root(&self, change: Change<Infrastructure>) -> Result<(), DeploymentError> {
        let (state, address) = (self.claimed.state(), root());
        let ordering = async |step: &mut Step<'_, Infrastructure, DeploymentError>| {
            let order = step.request.work_of::<ArchiveServer>().cloned().ok_or_else(|| refused(&address, "orders no server for copies"))?;
            let service = self.accounts.database_account(&address, &order.offering).await?;
            let (servers, capacity, version): (&dyn Supplier<Server>, _, _) = (&*service, order.capacity(), order.major.to_string());
            let sources = sources(&order.offering).await?;
            let object = match state.object(&address) {
                Some(object) => object.clone(),
                None => {
                    let origin = servers::Origin::Empty { engine: Engine::Postgres, version: Some(&version), administrator: None };
                    let request = servers::Request { name: &order.resource, origin, capacity: &capacity, network: None, sources: sources.as_ref(), expires_at: None };
                    step.create(servers, request).await?.0
                }
            };
            step.change(servers, &object, servers::Change { capacity: Some(&capacity), sources: sources.as_ref().map(SourceChange::Replace), .. }, None).await?;
            Ok(Outputs::of::<ArchiveServer>(Supplied { object, origin: Origin::Create, details: () }))
        };
        Executor { claimed: self.claimed, .. }.perform(change, async |step| Box::pin(ordering(step)).await).await.map(drop)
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
