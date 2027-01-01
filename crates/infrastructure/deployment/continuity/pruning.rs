use core::fmt;
use std::collections::BTreeSet;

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
use zirbana_backup::{Archive, Need, Policy, Repository, RepositoryError, RetainedArchive, Subject, Versions};
use zirbana_docker::ProjectClient;
use zirbana_placement::services::{Instance, ServicePlacement};
use zirbana_postgres::pgbackrest::BaseBackup;
use zirbana_state::Scope;

use super::archiving::{self, ExpiringServers, archived};
use super::recovery::Open;
use super::{ArchiveAccess, Archives, branches, data, lost_machine, named, removal, sanitized, volumes};
use crate::accounts::Accounts;
use crate::definition::disclosure::Withheld;
use crate::host::Run;
use crate::operator::Operator;
use crate::state::work::continuity::{Restoration, Selector};
use crate::state::work::duties::{ArchiveFolder, ProtectedArchives, RetentionPolicy, StoreRetention};
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, during};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORTS]

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct Pruned {
    pub applied: bool,
    pub subjects: Vec<PrunedSubject>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forgotten: Vec<Withheld<Store>>,
    pub failures: Vec<DeploymentError>,
}

impl Pruned {
    pub(crate) fn failures(self) -> impl Iterator<Item = DeploymentError> { self.subjects.into_iter().flat_map(|subject| subject.findings).chain(self.failures) }
}

impl fmt::Display for Pruned {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let verb = if self.applied { "Deleted" } else { "Delete" };
        self.subjects.iter().try_for_each(|PrunedSubject { store, folder, subject, expired, remaining, findings, .. }| {
            let subject = named(subject);
            expired.iter().try_for_each(|copy| writeln!(out, "{verb} {copy} of {subject} in {store}"))?;
            let mut overdue = remaining.iter().filter(|remaining| !matches!(remaining.need, Need::Recent | Need::Until(_) | Need::Requested));
            overdue.try_for_each(|RetainedCopy { copy, need }| writeln!(out, "Keep {copy} of {subject} in {store}, as {need}"))?;
            if *folder == ArchiveFolder::Continuous && remaining.is_empty() && !expired.is_empty() {
                writeln!(out, "{verb} the whole continuous archive of {subject} in {store}, as nothing archives there and all of it is past `keep`")?;
            }
            findings.iter().try_for_each(|finding| writeln!(out, "{finding}"))
        })?;
        self.failures.iter().try_for_each(|failure| writeln!(out, "{failure}"))?;
        self.forgotten.iter().try_for_each(|store| writeln!(out, "{store}, which the environment left, holds no archive of it any more"))?;
        let is_idle = self.failures.is_empty() && self.forgotten.is_empty() && self.subjects.iter().all(|subject| subject.expired.is_empty() && subject.findings.is_empty());
        if is_idle { out.write_str("No archive is past its retention\n") } else { Ok(()) }
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PrunedSubject {
    pub store: Withheld<Store>,
    #[schemars(with = "String")]
    pub folder: ArchiveFolder,
    pub subject: Subject,
    #[schemars(with = "Option<String>")]
    pub restorable_since: Option<Timestamp>,
    pub expired: Vec<StoredCopy>,
    pub remaining: Vec<RetainedCopy>,
    pub findings: Vec<DeploymentError>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(untagged)]
pub enum StoredCopy {
    #[display("{}", _0.id)]
    Archive(Archive),
    #[display("base backup {}", _0.label)]
    BaseBackup(BaseBackup),
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct RetainedCopy {
    #[serde(flatten)]
    pub copy: StoredCopy,
    pub need: Need,
}

// --- [RUNS]

#[derive(Clone, Copy)]
pub(super) enum Admission<'claim> {
    Preview,
    Unattended,
    Claim(&'claim Claim),
}

impl Admission<'_> {
    pub(super) const fn applies(self) -> bool { !matches!(self, Self::Preview) }

    pub(super) async fn admit(self, run: &Run) -> Result<(), DeploymentError> {
        let admitting = async || {
            if let Self::Claim(claim) = self {
                claim.admit().await?;
            }
            Ok(())
        };
        run.bounded(admitting).await
    }
}

enum Expiring<'policy> {
    Copies { policy: &'policy RetentionPolicy<ArchiveAccess<Accounts>>, repository: Repository, subjects: BTreeSet<Subject> },
    Servers(Box<ExpiringServers<'policy>>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RUNS]

impl<Access> StoreRetention<Access> {
    pub(super) async fn try_map<Next>(self, change: impl AsyncFn(Access) -> Result<Next, DeploymentError>) -> Result<StoreRetention<Next>, DeploymentError> {
        let changing = stream::iter(self.policies).then(async |policy| Ok::<_, DeploymentError>(RetentionPolicy { store: change(policy.store).await?, ..policy }));
        Ok(StoreRetention { policies: changing.try_collect().await?, ..self })
    }
}

impl StoreRetention<ArchiveAccess<Accounts>> {
    pub(super) async fn prune(
        &self,
        run: &Run,
        docker: impl AsyncFn() -> Result<ProjectClient, DeploymentError>,
        restores: Option<&BTreeSet<Uuid>>,
        admission: Admission<'_>,
    ) -> Result<Pruned, DeploymentError> {
        let opening = stream::iter(&self.policies).then(async |policy| {
            let opened = DeploymentError::contained(run.bounded(async || policy.open(&docker, &self.protected).await).await)?;
            Ok::<_, DeploymentError>(opened.map_err(during(format_args!("prune the {} in {}", policy.folder, policy.store.store))))
        });
        let (opened, unopened): (Vec<_>, Vec<_>) = opening.try_collect::<Vec<_>>().await?.into_iter().partition_result();

        let refusal = OnceCell::new();
        let admit = async || refusal.get().is_none() && admission.admit(run).await.map_err(|reason| drop(refusal.set(reason))).is_ok();
        let has_ended = async |request| restores.is_some_and(|restores| !restores.contains(&request));
        let pruning = stream::iter(&opened).flat_map(|expiring| match expiring {
            Expiring::Servers(servers) => servers.prune(run, admission).left_stream(),
            Expiring::Copies { policy, repository, subjects } => {
                let pruning = subjects.iter().map(async |subject| {
                    let keep = policy.schedule.keep.into();
                    let pruned = if admission.applies() {
                        repository.prune(subject, Policy { keep, idle: Duration::from(policy.schedule.every).into() }, &admit, &has_ended).await
                    } else {
                        repository.preview(subject, keep, &has_ended).await
                    };
                    policy.pruned(subject, pruned)
                });
                stream::iter(pruning).buffered(run.parallel.get()).right_stream()
            }
        });
        let stopped = async {
            run.interrupted().await;
            if admission.applies() {
                run.signalled().await;
            }
        };
        let (subjects, unexamined): (Vec<_>, Vec<_>) = pruning.take_until(stopped).collect::<Vec<_>>().await.into_iter().partition_result();
        let ended = run.bounded(async || Ok::<_, DeploymentError>(())).await.err();
        Ok(Pruned { applied: admission.applies(), subjects, forgotten: Vec::new(), failures: chain!(refusal.into_inner().or(ended), unopened, unexamined).collect() })
    }
}

impl RetentionPolicy<ArchiveAccess<Accounts>> {
    async fn open(&self, docker: &impl AsyncFn() -> Result<ProjectClient, DeploymentError>, protected: &ProtectedArchives) -> Result<Expiring<'_>, DeploymentError> {
        if self.folder == ArchiveFolder::Continuous {
            return ExpiringServers::open(docker().await?, self).await.map(|servers| Expiring::Servers(Box::new(servers)));
        }
        let repository = self.store.folder(self.folder).await?;
        let subjects = match &self.declared {
            Some(declared) => declared.clone(),
            None => repository.subjects(Versions::Current).await?,
        };
        let is_expiring = |subject: &Subject| self.folder != ArchiveFolder::Backups || !protected.contains(subject);
        Ok(Expiring::Copies { policy: self, repository, subjects: subjects.into_iter().filter(is_expiring).collect() })
    }

    fn pruned(&self, subject: &Subject, pruned: Result<zirbana_backup::Pruned, RepositoryError>) -> Result<PrunedSubject, DeploymentError> {
        let pruned = pruned.map_err(during(format_args!("prune the {} of {}", self.folder, named(subject))))?;
        Ok(PrunedSubject {
            store: self.store.store.clone().into(),
            folder: self.folder,
            subject: subject.clone(),
            restorable_since: pruned.restorable_since(),
            expired: pruned.expired.into_iter().map(StoredCopy::Archive).collect(),
            remaining: pruned.remaining.into_iter().map(|RetainedArchive { archive, need }| RetainedCopy { copy: StoredCopy::Archive(archive), need }).collect(),
            findings: pruned.findings.into_iter().map(DeploymentError::from).collect(),
        })
    }
}

// --- [SELECTION]

impl Operator<'_> {
    pub(crate) fn unattended_retention(&self, instances: &[Instance<impl ServicePlacement>], state: &Snapshot) -> Result<Option<StoreRetention<ArchiveAccess<Accounts>>>, DeploymentError> {
        let stores = Archives::all(self, state).filter(|archives| archives.policy.deletion.is_some()).collect::<Vec<_>>();
        let policies = stores.iter().map(|archives| archives.retained(instances, state)).flatten_ok().collect::<Result<Vec<_>, DeploymentError>>()?;
        Ok((!policies.is_empty()).then(|| StoreRetention { policies, protected: protected(state, &BTreeSet::new()) }))
    }

    pub(crate) async fn recorded_retention(&self, instances: &[Instance<impl ServicePlacement>], state: &Snapshot, key: &SecretString) -> Result<Option<StoreRetention>, DeploymentError> {
        let recording = self.unattended_retention(instances, state)?.map(async |retention| retention.try_map(async |access| access.recorded(key).await).await);
        OptionFuture::from(recording).await.transpose()
    }

    pub(crate) async fn prune_archives(&self, apply: bool) -> Result<Pruned, DeploymentError> {
        let settled = OptionFuture::from(apply.then(|| self.settle_server_copies())).await.transpose();
        let state = self.state().await?;
        let stores = Archives::every(self, &state)?;
        let is_expiring = stores.iter().any(|archives| archives.is_former() || ArchiveFolder::schedules(&archives.policy).next().is_some());
        is_expiring.ok_or_else(|| Site::from(&self.environment.id).key("backup").refuse("nothing here expires. State `schedule`, `sanitized` or `continuous` with `keep`"))?;
        if !apply {
            return self.prune(&stores, &state, Admission::Preview).await;
        }
        let command = format!("backup prune {}", self.name());
        let scope = Scope::write([Address::from(Segment::Backup)]).reading([""]);
        let pruning = self.claimed(scope, &command, async |claimed| self.prune(&stores, &claimed.state(), Admission::Claim(claimed.claim)).await);
        let mut pruned = pruning.await?;
        let branched = Box::pin(self.prune_branches()).await.map_err(during("remove former branches of sanitized archives"));
        pruned.failures.extend(settled.err().into_iter().chain(branched.err()));
        for archives in &stores {
            match archives.forget_empty(&command).await {
                Ok(forgotten) => pruned.forgotten.extend(forgotten),
                Err(error) if error.cancel().is_some() && !pruned.failures.is_empty() => {}
                Err(error) => pruned.failures.push(error.during(format!("look for archives left in {}", archives.policy.store))),
            }
        }
        self.follow_recoverability().await;
        Ok(pruned)
    }

    async fn prune(&self, stores: &[Archives<'_>], state: &Snapshot, admission: Admission<'_>) -> Result<Pruned, DeploymentError> {
        let (instances, open) = (state.intent(self)?.resources.instances, Open::<Restoration>::of(state));
        let restored = open.iter().flat_map(|open| &open.work.entries).flat_map(|entry| &entry.owners).cloned();
        let pending = restored.chain(lost_machine::Awaited::of(state).addresses(state)).collect();
        let restores = state.declared.is_some().then(|| open.iter().map(|open| open.request.id).chain(lost_machine::reservations(state)).collect::<BTreeSet<_>>());
        let retained = stream::iter(stores).then(async |archives| {
            let retained = archives.require_separate_deletion().await.and_then(|()| Ok(archives.retained(&instances, state)?.collect::<Vec<_>>()));
            retained.map_err(during(format_args!("prune {}", archives.policy.store)))
        });
        let (policies, refused): (Vec<_>, Vec<_>) = retained.collect::<Vec<_>>().await.into_iter().partition_result();
        let retention = StoreRetention { policies: policies.into_iter().flatten().collect(), protected: protected(state, &pending) };
        let pruned = retention.prune(self.run, async || self.local_docker().await, restores.as_ref(), admission).await?;
        Ok(Pruned { failures: chain!(pruned.failures, refused).collect(), ..pruned })
    }
}

impl Archives<'_> {
    fn retained(&self, instances: &[Instance<impl ServicePlacement>], state: &Snapshot) -> Result<impl Iterator<Item = RetentionPolicy<ArchiveAccess<Accounts>>>, DeploymentError> {
        let (environment, store) = (self.operator.environment, self.deleting()?);
        let declared = move |folder| match folder {
            ArchiveFolder::Backups => {
                let covered = data::declared(instances, volumes(environment)).filter(|declared| declared.data.covered(state));
                covered.map(|declared| declared.data.subject(state)).collect()
            }
            ArchiveFolder::Sanitized => sanitized::subjects(&self.operator).into_iter().chain(branches::entries(environment, instances)).collect(),
            ArchiveFolder::Continuous => archived(instances).map(|instance| archiving::subject(instance.name().as_ref())).collect(),
        };
        let policies = ArchiveFolder::schedules(&self.policy);
        Ok(policies.map(move |(folder, schedule)| RetentionPolicy { store: store.clone(), folder, schedule, declared: (!self.is_former()).then(|| declared(folder)) }))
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
