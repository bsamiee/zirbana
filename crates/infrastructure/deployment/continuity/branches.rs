use core::future::ready;
use core::num::NonZero;
use core::pin::pin;
use core::slice;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio::fs::File;
use uuid::Uuid;
use zirbana::declaration::Lookup;
use zirbana::hosting::{HostedService, ResourceKind, ServiceKind};
use zirbana::names::Name;
use zirbana::provider::{Admission, neon};
use zirbana::quantities::Interval;
use zirbana::reference::{Address, Origin, Segment};
use zirbana_accounts::ObjectReference;
use zirbana_backup::{Archive, Capture, Expiry, Repository, Selection, Subject, Versions};
use zirbana_managed_databases::copies::CopyOrder;
use zirbana_managed_databases::servers::{self, Endpoint, Engine, Point, Source};
use zirbana_managed_databases::{Access, ServerClient, public_address};
use zirbana_placement::catalog::postgres_image;
use zirbana_placement::services::{Hosting, Instance, Share, resource_name};
use zirbana_postgres::connection::Connection;
use zirbana_postgres::docker::ArchivedDatabase;
use zirbana_postgres::installation::Installation;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::{Action, Change};
use zirbana_provisioning::outputs::Outputs;
use zirbana_state::Scope;

use super::sanitized::{copied, subject};
use super::server_copies::{CopiedServer, LONGEST};
use super::sources::is_past;
use super::{Archives, CreatedArchives};
use crate::changes::execution::Executor;
use crate::changes::objects::{acquired, withdraw};
use crate::containers::pinned;
use crate::operator::{Claimed, Context, Operator};
use crate::services::Administration;
use crate::services::hosted::{capacity, managed};
use crate::state::Snapshot;
use crate::state::copies::{CopiedResource, CopySource, Original};
use crate::state::work::branches::{ArchiveServer, BranchedArchive, ServerBranch};
use crate::state::work::duties::ArchiveFolder;
use crate::state::work::servers::{ArchiveBranch, HostedServer, ServerCopy};
use crate::state::work::{Infrastructure, Work};
use crate::{DeploymentError, Ended};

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

pub(crate) fn shares_storage(offering: &HostedService, archives: &HostedService) -> bool {
    let (HostedService::NeonPostgres(own), HostedService::NeonPostgres(archives)) = (offering, archives) else { return false };
    own.region == archives.region && own.organization.as_ref().zip(archives.organization.as_ref()).is_none_or(|(own, archives)| own == archives)
}

pub(super) fn root() -> Address { Address::from(Segment::Services).child(Segment::Backup) }
pub(super) fn entry(instance: &Name) -> Subject { Subject { service: Address::from(Segment::Instance(instance.clone())).to_string(), name: ENTRY.to_owned() } }

fn newest(state: &Snapshot) -> BTreeMap<&Name, ArchiveBranch<'_>> { state.archive_branches().map(|branch| (&branch.copy.server.instance.0, branch)).collect() }
fn new_branch() -> Result<Address, DeploymentError> { Ok(root().child(Segment::Snapshot(format!("archive-{}", Uuid::now_v7()).parse()?))) }

// --- [PREVIEWS]

impl<'plan> Original<'plan> {
    pub(crate) fn operator<'run>(self, context: &Context<'run>) -> Result<Operator<'run>, DeploymentError>
    where 'plan: 'run {
        Context::new(context.run, context.host, self.document).operator(self.environment)
    }

    pub(crate) async fn branch(self, operator: &Operator<'_>, instance: &Instance<Hosting>) -> Result<Option<ServerBranch>, DeploymentError> {
        let refuse = |reason: String| DeploymentError::refused(instance.name(), reason);
        let source = self.operator(operator)?;
        let own = copied(&source, slice::from_ref(instance)).flat_map(|(_, shares)| shares).filter(|share| !share.is_read());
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
        let stated = instance.declared.as_ref().and_then(|id| operator.environment.instances.find(id)?.major);
        let major = copy.server.major;
        stated.is_none_or(|stated| stated == major).ok_or_else(|| refuse(format!("the archives of {} are on PostgreSQL {major}. State that `major`, or none", self.environment)))?;
        let service = operator.accounts.database_account(archives).await?;
        let server = service.recorded(object).await?.ok_or_else(missing)?;
        service.copying(&server, &Point::Latest)?;
        Ok(Some(ServerBranch { environment: self.environment.clone().into(), offering: archives.clone(), major, archive: object.clone(), archives: archived, expires: self.expires }))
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
        let archives = Archives::open(&self.as_caller())?;
        let reading = self.run.bounded(async || {
            let repository = archives.folder(ArchiveFolder::Sanitized).await?;
            let listed = repository.list(None, Versions::Current).await?.archives.into_iter().filter(|archive| archive.subject.name == ENTRY).unique_by(|archive| archive.subject.service.clone());
            let reading = stream::iter(listed).then(async |archive| {
                let file = repository.download(&archive, NamedTempFile::new()?).await?.file;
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
        let instances = state.intent(self)?.resources.instances;
        let pruning = Context::claimed(self, Scope::write([root()]), format!("backup prune {}", self.name()), async |claimed| {
            claimed.settle_branches().await?;
            claimed.remove_former_branches(&instances.iter().map(Instance::name).collect()).await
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
    ) -> Result<(BTreeMap<Address, CopiedResource>, BTreeMap<Address, String>), DeploymentError> {
        let caller = self.as_caller();
        let claimed = Claimed::new(&caller, self.claim);
        claimed.settle_branches().await?;
        let copying = stream::iter(shared).then(async |SharedBranch { copy, object }| {
            let source = claimed.branched_server(&copy.server.instance, &copy.server.provider, object).await?;
            let order = self.run.bounded(async || Ok::<_, DeploymentError>(CopyOrder::prepare(&source, Point::Latest, Some(expires.unwrap_or(Timestamp::MAX))).await?)).await?;
            let expires = order.expires_at;
            let order = ServerCopy { server: HostedServer { resource: format!("checkout-{}", copy.server.instance.0), ..copy.server.clone() }, copy: order, ..copy.clone() };
            let addressing = async |CopiedServer { administrator, .. }: &CopiedServer<'_>, _: &Step<'_, Infrastructure>| {
                let Access { endpoint: Endpoint { host, port, .. }, transport, login, .. } = administrator;
                let addressed = copy.archives.iter().filter(|(owner, _)| owners.contains(*owner)).map(|(owner, BranchedArchive { archive, captured, database })| {
                    let connection = Connection { host, port: *port, tls: transport, user: &login.user, password: &login.password, database, .. };
                    let url = connection.url("").map_err(|unusable| DeploymentError::refused(owner, format!("has no address on its branch: {unusable}")))?.to_string();
                    let source = CopySource::Branch { name: environment.clone().into(), archive: *archive, server: object.identity.id.clone(), expires };
                    let resource = CopiedResource { source, captured: *captured, cleared: None };
                    Ok::<_, DeploymentError>(((owner.clone(), resource), (owner.clone(), url)))
                });
                addressed.collect::<Result<Vec<_>, _>>()
            };
            Box::pin(claimed.copy_server(&new_branch()?, order, addressing)).await
        });
        let copied = copying.try_collect::<Vec<_>>().await?.into_iter().flatten().unzip();
        let serving = shared.iter().map(|shared| &shared.copy.server.instance.0).collect();
        let removed = claimed.remove_former_branches(&serving).await;
        removed.unwrap_or_else(|failure| tracing::warn!(error = %failure, "a former branch of this checkout stays until its supplier ends it"));
        Ok(copied)
    }
}

// --- [ARCHIVES]

impl Archives<'_> {
    pub(super) async fn are_branches_behind<P>(&self, repository: &Repository, state: &Snapshot, instances: &[Instance<P>], every: Interval) -> Result<bool, DeploymentError> {
        let (current, copied) = (newest(state), self.policy.branches.iter().flat_map(|_| copied(&self.operator, instances)));
        let comparing = stream::iter(copied).then(async |(instance, shares)| {
            let latest = branched(&latest(&self.operator, repository, &shares).await?);
            let branch = current.get(instance.name()).map(|branch| &branch.copy.archives);
            let changed = latest.iter().filter(|(owner, archive)| branch.and_then(|archives| archives.get(*owner)) != Some(*archive)).map(|(_, archive)| archive.captured).collect::<Vec<_>>();
            Ok::<_, DeploymentError>(!changed.is_empty() && (changed.len() == shares.len() || changed.into_iter().any(|at| is_past(at, every))))
        });
        comparing.try_any(ready).await
    }

    pub(super) async fn renew_branches<P>(&self, instances: &[Instance<P>]) -> CreatedArchives {
        let Self { operator, policy, .. } = self;
        let Some(offering) = &policy.branches else { return CreatedArchives::default() };
        let renewing = Context::claimed(operator, Scope::write([root()]), format!("backup create {} --sanitized", operator.name()), async |claimed| {
            claimed.settle_branches().await?;
            let repository = operator.run.bounded(async || self.folder(ArchiveFolder::Sanitized).await).await?;
            let copied = copied(operator, instances).map(|(instance, shares)| (instance.name(), shares));
            let loading = stream::iter(copied).then(async |(instance, shares)| {
                let loaded = match Box::pin(claimed.load_branch(offering, &repository, instance, &shares)).await {
                    Err(ended) if ended.find::<Ended>().is_some() => return Err(ended),
                    loaded => DeploymentError::contained(loaded)?,
                };
                Ok::<_, DeploymentError>(loaded.err().map(|failure| failure.during(format!("renew the branch of {instance}"))))
            });
            let failures = loading.try_collect::<Vec<_>>().await?;
            let removed = DeploymentError::contained(claimed.remove_former_branches(&instances.iter().map(Instance::name).collect()).await)?;
            let branches = newest(&claimed.state()).into_iter().map(|(instance, branch)| (instance.clone(), branch.object.identity.id.clone())).collect();
            let unremoved = removed.err().map(|failure| failure.during("remove former branches of sanitized archives"));
            Ok(CreatedArchives { failures: failures.into_iter().flatten().chain(unremoved).collect(), branches, ..CreatedArchives::default() })
        });
        renewing.await.unwrap_or_else(|failure| failure.during("renew the branches of sanitized archives").into())
    }
}

impl Claimed<'_, Context<'_>> {
    async fn branched_server(&self, instance: &Name, offering: &HostedService, object: &ObjectReference) -> Result<ServerClient, DeploymentError> {
        let opening = self.run.bounded(async || Ok::<_, DeploymentError>(ServerClient::open(self.accounts.database_account(offering).await?, object).await?));
        opening.await?.ok_or_else(|| DeploymentError::refused(instance, format_args!("its branch {} is gone at the supplier. `backup create --sanitized` makes another", object.identity.id)))
    }

    async fn load_branch(&self, offering: &HostedService, repository: &Repository, instance: &Name, shares: &[&Share]) -> Result<(), DeploymentError> {
        let (run, state) = (self.run, &self.state());
        let selected = latest(self, repository, shares).await?;
        let archives = branched(&selected);
        if !archives.is_empty() && newest(state).get(instance).is_none_or(|branch| branch.copy.archives != archives) {
            let downloading = run.bounded(async || {
                let downloading = stream::iter(&selected).then(async |(owner, archive)| {
                    let file = repository.download(archive, NamedTempFile::new()?).await?.file;
                    let manifest = ArchivedDatabase::read(&mut File::from_std(file.reopen()?)).await?;
                    Ok::<_, DeploymentError>(((owner.clone(), file), manifest.major))
                });
                downloading.try_collect::<Vec<_>>().await
            });
            let (files, majors): (BTreeMap<_, _>, Vec<_>) = downloading.await?.into_iter().unzip();
            let major = majors.into_iter().max().and_then(NonZero::new).ok_or_else(|| DeploymentError::refused(instance, "has an archive that names no PostgreSQL version"))?;
            let docker = run.bounded(async || self.local_docker().await).await?;
            let (root, major) = self.converge_archive_server(offering, major).await?;
            let source = self.branched_server(instance, offering, &root).await?;
            let copy = run.bounded(async || Ok::<_, DeploymentError>(CopyOrder::prepare(&source, Point::Latest, None).await?)).await?;
            let resource = format!("archive-{instance}");
            let server = HostedServer { instance: instance.clone().into(), resource, provider: offering.clone(), major, consumers: BTreeSet::new(), origin: Origin::Create, .. };
            let order = ServerCopy { server, copy, archives };
            let loading = async |copied: &CopiedServer<'_>, step: &Step<'_, Infrastructure>| {
                let (image, archives) = (pinned(postgres_image(&Installation::default())), &copied.order.archives);
                let loading = async |server: Administration<'_>| {
                    for ((owner, BranchedArchive { database, .. }), file) in archives.iter().zip(files.values()) {
                        let loaded = server.administrator.load(&docker, &image, File::from_std(file.reopen()?), database, server.owner).await;
                        loaded.map_err(|failure| DeploymentError::from(failure).at(owner.clone()))?;
                    }
                    Ok(())
                };
                Box::pin(copied.client.administer(Some(step), loading)).await
            };
            Box::pin(self.copy_server(&new_branch()?, order, loading)).await?;
        }
        self.share_branch(repository, instance).await
    }

    async fn share_branch(&self, repository: &Repository, instance: &Name) -> Result<(), DeploymentError> {
        let state = self.state();
        let newest = newest(&state).remove(instance).and_then(|branch| Some((branch, branch.copy.archives.values().map(|archive| archive.captured).max()?)));
        let Some((ArchiveBranch { request: id, copy, object, .. }, captured)) = newest else { return Ok(()) };
        let file = NamedTempFile::new()?;
        serde_json::to_writer(file.reopen()?, &SharedBranch { copy: copy.clone(), object: object.clone() })?;
        let capture = Capture { subject: &entry(instance), id, captured, expiry: Expiry::Scheduled, description: &object.identity.id, file: file.path(), .. };
        self.run.bounded(async || Ok::<_, DeploymentError>(repository.save(capture).await?)).await.map(drop)
    }

    async fn settle_branches(&self) -> Result<(), DeploymentError> {
        let (state, address) = (self.state(), root());
        let settled = match state.open(&address).filter(|request| request.action != Action::Remove) {
            Some(request) if request.is_sent() => self.order_archive_server(request.resumed(address.clone())).await,
            Some(_) => Ok(self.claim.record(&address, |record| record.reject("the command ended before it ordered the server".to_owned())).await?),
            None => Ok(()),
        };
        self.forget_copy(&address, settled).await?;
        DeploymentError::in_turn(state.unfinished_copies().filter(|copy| address.contains(copy)).map(async |copy| self.settle_server_copy(&copy).await)).await
    }

    async fn remove_former_branches(&self, serving: &BTreeSet<&Name>) -> Result<(), DeploymentError> {
        let state = self.state();
        let current = newest(&state).into_iter().filter(|(instance, _)| serving.contains(instance)).map(|(_, branch)| branch.address).collect::<BTreeSet<_>>();
        let former = state.archive_branches().filter(|branch| !current.contains(branch.address)).collect::<Vec<_>>();
        let Some(ArchiveBranch { copy: ServerCopy { server, .. }, .. }) = former.first() else { return Ok(()) };
        let service = self.accounts.database_account(&server.provider).await?;
        let copied = self.run.bounded(async || {
            let parents = service.discover().try_filter_map(async |server| Ok(server.observed.parent));
            Ok::<_, DeploymentError>(pin!(parents).try_collect::<BTreeSet<_>>().await?)
        });
        let copied = copied.await?;
        let leaving = former.into_iter().filter(|branch| !copied.contains(&branch.object.identity.id));
        let removing = leaving.map(async |ArchiveBranch { address, object, .. }| {
            let removal = Change { within: Some(LONGEST), ..state.change(address.clone(), Action::Remove, Work::None) };
            let removing = Executor { claimed: *self, .. }.perform(removal, async |step| Box::pin(withdraw(step, &**service, object, false)).await.map(|()| Outputs::default()));
            self.forget_copy(address, removing.await.map(drop)).await
        });
        DeploymentError::in_turn(removing).await
    }

    async fn converge_archive_server(&self, offering: &HostedService, major: NonZero<u16>) -> Result<(ObjectReference, NonZero<u16>), DeploymentError> {
        let (state, address) = (self.state(), root());
        let recorded = state.record(&address).and_then(|record| record.live().find_map(|request| request.work_of::<ArchiveServer>()));
        let moved = recorded.filter(|server| !shares_storage(&server.offering, offering));
        moved.map_or(Ok(()), |server| {
            let reason = format!("is {}, and `branches` now names another region or organization. Leave `branches` out, run `destroy`, and state it again", server.offering);
            Err(DeploymentError::refused(&address, reason))
        })?;
        let major = recorded.map_or(major, |server| server.major);
        let work = ArchiveServer { resource: format!("copies-{}", self.name()), offering: offering.clone(), major };
        let action = if state.object(&address).is_some() { Action::Update } else { Action::Create };
        self.order_archive_server(state.change(address.clone(), action, work.into())).await?;
        Ok((self.state().object(&address).cloned().ok_or_else(|| DeploymentError::refused(&address, "recorded no server"))?, major))
    }

    async fn order_archive_server(&self, change: Change<Infrastructure>) -> Result<(), DeploymentError> {
        let state = self.state();
        let ordering = async |step: &mut Step<'_, Infrastructure>| {
            let order = step.work::<ArchiveServer>()?;
            let service = self.accounts.database_account(&order.offering).await?;
            let (servers, capacity, version) = (&**service, capacity(&order.offering), order.major.to_string());
            let sources = sources(&order.offering).await?;
            let origin = servers::Origin::Empty { engine: Engine::Postgres, version: Some(&version), administrator: None };
            let request = servers::Request { name: &order.resource, origin, capacity: &capacity, network: None, sources: sources.as_ref(), expires_at: None };
            let change = request.change();
            let create = async |step: &mut Step<'_, Infrastructure>| step.create(servers, request).await;
            let (object, _) = state.obtain(servers, &Origin::Create, step, create, |_| Ok(Some(change))).await?;
            Ok(acquired::<ArchiveServer, _>(step, object, &Origin::Create, ()))
        };
        Executor { claimed: *self, .. }.perform(change, async |step| Box::pin(ordering(step)).await).await.map(drop)
    }
}

async fn latest(context: &Context<'_>, repository: &Repository, shares: &[&Share]) -> Result<BTreeMap<Address, Archive>, DeploymentError> {
    let finding = context.run.bounded(async || {
        let found = stream::iter(shares).then(async |share| Ok::<_, DeploymentError>((share.owner.clone(), repository.find(&subject(&share.owner), &Selection::Latest).await?)));
        found.try_filter_map(async |(owner, archive)| Ok(archive.map(|archive| (owner, archive)))).try_collect().await
    });
    finding.await
}

fn branched(archives: &BTreeMap<Address, Archive>) -> BTreeMap<Address, BranchedArchive> {
    let named = |owner| resource_name(owner, ServiceKind::Resource(ResourceKind::Postgres));
    archives.iter().map(|(owner, Archive { id, captured, .. })| (owner.clone(), BranchedArchive { archive: id.uuid, captured: *captured, database: named(owner) })).collect()
}

async fn sources(offering: &HostedService) -> Result<Option<BTreeSet<Source>>, DeploymentError> {
    let Some(admits) = offering.terms().admits else { return Ok(None) };
    let runner = OptionFuture::from(admits.contains(&Admission::Runner).then(public_address)).await.transpose()?;
    let ranges = admits.iter().filter_map(Admission::try_as_range_ref).copied();
    Ok(Some(ranges.chain(runner).map(Source::Network).collect()))
}
