use core::pin::pin;
use core::{fmt, future::ready};
use std::collections::BTreeSet;
use std::error::Report;

use futures::{StreamExt, TryStreamExt, future::OptionFuture, stream};
use itertools::{Itertools, chain};
use jiff::Timestamp;
use schemars::JsonSchema;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana::errors::Site;
use zirbana::names::Name;
use zirbana::provider::Store;
use zirbana::quantities::Duration;
use zirbana::reference::{Address, Kind, Segment};
use zirbana_backup::{Archive, ArchiveId, Need, Policy, Repository, RepositoryError, RetainedArchive, Subject, Versions};
use zirbana_docker::ProjectClient;
use zirbana_placement::services::{Instance, ServicePlacement};
use zirbana_state::Scope;

use super::archiving::{self, Expiry, PrunedServer, archived};
use super::recovery::Open;
use super::{ArchiveAccess, Archives, branches, data, lost_machine, named, removal, sanitized, volumes};
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::definition::disclosure::Withheld;
use crate::definition::target::placement;
use crate::host::Run;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::work::continuity::{Restoration, Selector};
use crate::state::work::duties::{ArchiveFolder, ProtectedArchives, RetentionPolicy, StoreRetention};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Pruned {
    pub applied: bool,
    pub subjects: Vec<PrunedSubject>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub servers: Vec<PrunedServer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forgotten: Vec<Withheld<Store>>,
    pub failures: Vec<DeploymentError>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PrunedSubject {
    pub store: Withheld<Store>,
    #[schemars(with = "String")]
    pub folder: ArchiveFolder,
    pub subject: Subject,
    pub expired: Vec<Archive>,
    pub remaining: Vec<RetainedArchive>,
    #[schemars(with = "Option<String>")]
    pub restorable_since: Option<Timestamp>,
    pub findings: Vec<DeploymentError>,
}

struct Expiring<'store> {
    policy: &'store RetentionPolicy<ArchiveAccess<Accounts>>,
    repository: Repository,
    subjects: BTreeSet<Subject>,
}

impl Expiring<'_> {
    fn pruned(&self, subject: &Subject, pruned: Result<zirbana_backup::Pruned, RepositoryError>) -> Result<PrunedSubject, DeploymentError> {
        let RetentionPolicy { store, folder, .. } = self.policy;
        let zirbana_backup::Pruned { expired, remaining, restorable_since, findings } =
            pruned.map_err(|failure| DeploymentError::from(failure).during(format!("prune the {folder} of {}", named(subject))))?;
        let findings = findings.into_iter().map(DeploymentError::from).collect();
        Ok(PrunedSubject { store: store.store.clone().into(), folder: *folder, subject: subject.clone(), expired, remaining, restorable_since, findings })
    }
}

impl Pruned {
    fn new(applied: bool, subjects: Vec<Result<PrunedSubject, DeploymentError>>, servers: Vec<Result<PrunedServer, DeploymentError>>, failures: impl IntoIterator<Item = DeploymentError>) -> Self {
        let (subjects, unexamined): (Vec<_>, Vec<_>) = subjects.into_iter().partition_result();
        let (servers, unread): (Vec<_>, Vec<_>) = servers.into_iter().partition_result();
        Self { applied, subjects, servers, forgotten: Vec::new(), failures: chain!(failures, unexamined, unread).collect() }
    }

    pub(crate) fn failures(self) -> impl Iterator<Item = DeploymentError> { self.subjects.into_iter().flat_map(|subject| subject.findings).chain(self.failures) }
}

impl fmt::Display for Pruned {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let verb = if self.applied { "Deleted" } else { "Delete" };
        self.subjects.iter().try_for_each(|PrunedSubject { store, subject, expired, remaining, findings, .. }| {
            let subject = named(subject);
            expired.iter().try_for_each(|archive| writeln!(out, "{verb} {} of {subject} in {store}", ArchiveId::from(archive)))?;
            let mut overdue = remaining.iter().filter(|remaining| !matches!(remaining.need, Need::Recent | Need::Until(_) | Need::Requested));
            overdue.try_for_each(|RetainedArchive { archive, need }| writeln!(out, "Keep {} of {subject} in {store}, as {need}", ArchiveId::from(archive)))?;
            findings.iter().try_for_each(|finding| writeln!(out, "{}", Report::new(finding)))
        })?;
        self.servers.iter().try_for_each(|PrunedServer { store, instance, is_removed, expired, .. }| {
            expired.iter().try_for_each(|label| writeln!(out, "{verb} base backup {label} of {instance} in {store}"))?;
            if *is_removed { writeln!(out, "{verb} the whole continuous archive of {instance} in {store}, as nothing archives there and all of it is past `keep`") } else { Ok(()) }
        })?;
        self.failures.iter().try_for_each(|failure| writeln!(out, "{}", Report::new(failure)))?;
        self.forgotten.iter().try_for_each(|store| writeln!(out, "{store}, which the environment left, holds no archive of it any more"))?;
        let is_idle = self.failures.is_empty()
            && self.forgotten.is_empty()
            && self.subjects.iter().all(|subject| subject.expired.is_empty() && subject.findings.is_empty())
            && self.servers.iter().all(|server| server.expired.is_empty());
        if is_idle { out.write_str("No archive is past its retention\n") } else { Ok(()) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RUNS]

impl<Access> StoreRetention<Access> {
    pub(super) async fn try_map<Next>(self, change: impl AsyncFn(Access) -> Result<Next, DeploymentError>) -> Result<StoreRetention<Next>, DeploymentError> {
        let changing = stream::iter(self.policies).then(async |policy| Ok::<_, DeploymentError>(RetentionPolicy { store: change(policy.store).await?, ..policy }));
        Ok(StoreRetention { policies: changing.try_collect().await?, ..self })
    }
}

impl RetentionPolicy<ArchiveAccess<Accounts>> {
    async fn open(&self, protected: &ProtectedArchives) -> Result<Expiring<'_>, DeploymentError> {
        let repository = self.store.folder(self.folder).await?;
        let subjects = match &self.declared {
            Some(declared) => declared.clone(),
            None => repository.subjects(Versions::Current).await?,
        };
        let is_expiring = |subject: &Subject| self.folder != ArchiveFolder::Backups || !protected.contains(subject);
        Ok(Expiring { policy: self, repository, subjects: subjects.into_iter().filter(is_expiring).collect() })
    }
}

impl StoreRetention<ArchiveAccess<Accounts>> {
    async fn preview(&self, run: &Run, docker: impl AsyncFn() -> Result<ProjectClient, DeploymentError>) -> Result<Pruned, DeploymentError> {
        let (expiring, unopened) = self.open(run).await?;
        let previewing = stream::iter(&expiring).flat_map(|expiring| {
            let Expiring { policy, repository, subjects } = expiring;
            repository.preview(subjects, policy.schedule.keep.into()).map(move |(subject, pruned)| expiring.pruned(subject, pruned))
        });
        let subjects = run.bounded(async || Ok::<_, DeploymentError>(previewing.collect().await)).await?;
        Ok(Pruned::new(false, subjects, self.each_archive(run, docker, async |expiry| expiry.preview().await).await, unopened))
    }

    pub(super) async fn expire(
        &self,
        run: &Run,
        docker: impl AsyncFn() -> Result<ProjectClient, DeploymentError>,
        restores: Option<&BTreeSet<Uuid>>,
        admit: &impl AsyncFn() -> Result<(), DeploymentError>,
    ) -> Result<Pruned, DeploymentError> {
        let ((expiring, unopened), refusal, mut subjects) = (self.open(run).await?, OnceCell::new(), Vec::new());
        let ended = {
            let admit = async || refusal.get().is_none() && run.bounded(admit).await.map_err(|reason| drop(refusal.set(reason))).is_ok();
            let has_ended = async |request| restores.is_some_and(|restores| !restores.contains(&request));
            let mut pruning = pin!(stream::iter(&expiring).flat_map(|expiring| {
                let Expiring { policy: RetentionPolicy { schedule, .. }, repository, subjects } = expiring;
                let policy = Policy { keep: schedule.keep.into(), idle: Duration::from(schedule.every).into() };
                repository.prune(subjects, policy, &admit, &has_ended).map(move |(subject, pruned)| expiring.pruned(subject, pruned))
            }));
            let mut record = |pruned| {
                subjects.push(pruned);
                ready(())
            };
            let recording = async || {
                pruning.as_mut().for_each(&mut record).await;
                Ok::<_, DeploymentError>(())
            };
            let ended = run.bounded(recording).await.err();
            run.settling(ready(()), pruning.for_each(record)).await;
            ended
        };
        let servers = self.each_archive(run, docker, async |expiry| expiry.expire(admit).await).await;
        Ok(Pruned::new(true, subjects, servers, refusal.into_inner().or(ended).into_iter().chain(unopened)))
    }

    async fn open(&self, run: &Run) -> Result<(Vec<Expiring<'_>>, Vec<DeploymentError>), DeploymentError> {
        let opening = stream::iter(self.policies.iter().filter(|policy| policy.folder != ArchiveFolder::Continuous)).then(async |policy| {
            let opened = DeploymentError::contained(run.bounded(async || policy.open(&self.protected).await).await)?;
            Ok::<_, DeploymentError>(opened.map_err(|failure| failure.during(format!("prune the {} in {}", policy.folder, policy.store.store))))
        });
        Ok(opening.try_collect::<Vec<_>>().await?.into_iter().partition_result())
    }

    async fn each_archive(
        &self,
        run: &Run,
        docker: impl AsyncFn() -> Result<ProjectClient, DeploymentError>,
        work: impl AsyncFn(Expiry<'_>) -> Vec<Result<PrunedServer, DeploymentError>>,
    ) -> Vec<Result<PrunedServer, DeploymentError>> {
        let pruning = stream::iter(self.policies.iter().filter(|policy| policy.folder == ArchiveFolder::Continuous)).then(async |policy| {
            match run.bounded(async || Expiry::open(run, docker().await?, policy).await).await {
                Ok(expiry) => work(expiry).await,
                Err(failure) => vec![Err(failure.during(format!("open the continuous archives in {}", policy.store.store)))],
            }
        });
        pruning.flat_map(stream::iter).collect().await
    }
}

// --- [SELECTION]

impl Archives<'_> {
    fn retained(&self, instances: &[Instance<impl ServicePlacement>], state: &Snapshot) -> Result<impl Iterator<Item = RetentionPolicy<ArchiveAccess<Accounts>>>, DeploymentError> {
        let (environment, store) = (self.operator.environment, self.deleting()?);
        let declared = move |folder| match folder {
            ArchiveFolder::Backups => {
                let covered = data::sources(data::declared(instances, volumes(environment))).into_keys().filter(|data| data.covered(state));
                covered.map(|data| data.subject(state)).collect()
            }
            ArchiveFolder::Sanitized => sanitized::subjects(&self.operator).into_iter().chain(branches::entries(environment, instances)).collect(),
            ArchiveFolder::Continuous => archived(instances).map(|instance| archiving::subject(instance.name().as_ref())).collect(),
        };
        let policies = ArchiveFolder::schedules(&self.policy);
        Ok(policies.map(move |(folder, schedule)| RetentionPolicy { store: store.clone(), folder, schedule, declared: (!self.is_former).then(|| declared(folder)) }))
    }
}

fn protected(state: &Snapshot, pending: &BTreeSet<Address>) -> ProtectedArchives {
    let restoring = pending.iter().filter_map(|owner| state.services.home(owner)).map(|(instance, _)| instance).collect::<BTreeSet<_>>();
    let is_whole = |instance: &Name| restoring.contains(instance) || removal::server_protection(state, instance).is_some();
    let (whole, partial): (Vec<_>, Vec<_>) = state.services.instances.keys().partition(|instance| is_whole(instance));
    let databases = partial.into_iter().flat_map(|instance| removal::databases(state, instance)).map(Selector::Database);
    let resources = state.records.keys().chain(pending).filter(|owner| matches!(owner.kind(), Kind::Bucket | Kind::Volume)).cloned().map(Selector::Resource);
    let is_pending = |selector: &Selector| matches!(selector, Selector::Resource(owner) if pending.contains(owner));
    let subjects = databases.chain(resources).filter(|selector| is_pending(selector) || selector.protection(state).is_some());
    ProtectedArchives { services: whole.into_iter().map(ToString::to_string).collect(), subjects: subjects.map(|selector| selector.subject(state)).collect() }
}

impl Operator<'_> {
    async fn retaining(
        &self,
        stores: &[Archives<'_>],
        state: &Snapshot,
        prune: impl AsyncFnOnce(StoreRetention<ArchiveAccess<Accounts>>) -> Result<Pruned, DeploymentError>,
    ) -> Result<Pruned, DeploymentError> {
        let instances = placement(self.document, self.environment, &state.native())?.resources.instances;
        let open = Open::<Restoration>::of(state);
        let pending = open.iter().flat_map(|open| &open.work.entries).flat_map(|entry| &entry.owners).cloned().chain(lost_machine::Awaited::of(state).addresses(state)).collect();
        let retained = stream::iter(stores).then(async |archives| {
            let retained = archives.require_separate_deletion().await.and_then(|()| Ok(archives.retained(&instances, state)?.collect::<Vec<_>>()));
            retained.map_err(|failure| failure.during(format!("prune {}", archives.policy.store)))
        });
        let (policies, refused): (Vec<_>, Vec<_>) = retained.collect::<Vec<_>>().await.into_iter().partition_result();
        let mut pruned = prune(StoreRetention { policies: policies.into_iter().flatten().collect(), protected: protected(state, &pending) }).await?;
        pruned.failures.extend(refused);
        Ok(pruned)
    }

    pub(crate) fn unattended_retention(&self, instances: &[Instance<impl ServicePlacement>], state: &Snapshot) -> Result<Option<StoreRetention<ArchiveAccess<Accounts>>>, DeploymentError> {
        let stores = Archives::all(self, state).filter(|archives| archives.policy.deletion.is_some()).collect::<Vec<_>>();
        let policies = stores.iter().map(|archives| archives.retained(instances, state)).flatten_ok().collect::<Result<Vec<_>, DeploymentError>>()?;
        Ok((!policies.is_empty()).then(|| StoreRetention { policies, protected: protected(state, &BTreeSet::new()) }))
    }

    pub(crate) async fn recorded_retention(&self, instances: &[Instance<impl ServicePlacement>], state: &Snapshot, key: &SecretString) -> Result<Option<StoreRetention>, DeploymentError> {
        let recording = self.unattended_retention(instances, state)?.map(async |retention| retention.try_map(async |access| access.recorded(key).await).await);
        OptionFuture::from(recording).await.transpose()
    }

    // --- [COMMAND]

    pub(crate) async fn prune_archives(&self, apply: bool) -> Result<Pruned, DeploymentError> {
        let settled = OptionFuture::from(apply.then(|| self.settle_server_copies())).await.transpose();
        let (run, state) = (self.run, self.state().await?);
        let stores = Archives::every(self, &state)?;
        let is_expiring = stores.iter().any(|archives| archives.is_former || ArchiveFolder::schedules(&archives.policy).next().is_some());
        is_expiring.ok_or_else(|| Site::from(&self.environment.id).key("backup").refuse("nothing here expires. State `schedule`, `sanitized` or `continuous` with `keep`"))?;
        let docker = async || self.local_docker().await;
        if !apply {
            return self.retaining(&stores, &state, async |retention| retention.preview(run, docker).await).await;
        }
        let command = format!("backup prune {}", self.name());
        let pruning = self.claimed(Scope::write([Address::from(Segment::Backup)]).reading([""]), &command, async |claimed| {
            let state = claimed.state();
            let restores = Open::<Restoration>::of(&state).map(|open| open.request.id).into_iter().chain(lost_machine::reservations(&state)).collect::<BTreeSet<_>>();
            let (ended, admit) = (state.declared.is_some().then_some(&restores), async || Ok::<_, DeploymentError>(claimed.claim.admit().await?));
            self.retaining(&stores, &state, async |retention| retention.expire(run, docker, ended, &admit).await).await
        });
        let mut pruned = pruning.await?;
        let branched = Box::pin(self.prune_branches()).await.map_err(|error| error.during("remove former branches of sanitized archives"));
        pruned.failures.extend(settled.err().into_iter().chain(branched.err()));
        for archives in &stores {
            match archives.forget_empty(&command).await {
                Ok(forgotten) => pruned.forgotten.extend(forgotten),
                Err(DeploymentError::Ended { .. }) if !pruned.failures.is_empty() => {}
                Err(error) => pruned.failures.push(error.during(format!("look for archives left in {}", archives.policy.store))),
            }
        }
        self.follow_recoverability().await;
        Ok(pruned)
    }
}
