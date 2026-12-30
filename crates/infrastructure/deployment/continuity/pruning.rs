use core::pin::{Pin, pin};
use core::{fmt, future::ready};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::io::ErrorKind;

use futures::{Stream, StreamExt, TryStreamExt, future::OptionFuture, stream};
use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::Serialize;
use serde_with::serde_as;
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::provider::Store;
use zirbana::quantities::Duration;
use zirbana::reference::{Address, Kind, Segment};
use zirbana_backup::{Listing, Need, Policy, RemainingPoint, Repository, RepositoryError, RestorePoint, Subject, Versions};
use zirbana_placement::services::{Instance, ServicePlacement};

use super::archiving::{Expiry, PrunedServer};
use super::data;
use super::{Archives, Selector, branches, lost_machine, recoverability, recovery, removal, sanitized, server_copies};
use crate::DeploymentError;
use crate::accounts::requirements::Scope;
use crate::definition::disclosure::Withheld;
use crate::errors::ErrorReport;
use crate::host::{Host, Run};
use crate::state::work::continuity::{Data, Database};
use crate::state::work::duties::{ArchiveFolder, Retention};
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Serialize, JsonSchema)]
pub struct Pruned {
    pub applied: bool,
    pub subjects: Vec<PrunedSubject>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub servers: Vec<PrunedServer>,
    pub unreached: Vec<UnreachedSubject>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub forgotten: Vec<Withheld<Store>>,
    #[serde_as(serialize_as = "Vec<ErrorReport>")]
    #[schemars(with = "Vec<String>")]
    pub failures: Vec<DeploymentError>,
}

#[serde_as]
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PrunedSubject {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub former_store: Option<Withheld<Store>>,
    #[schemars(with = "String")]
    pub folder: ArchiveFolder,
    pub subject: Subject,
    pub expired: Vec<RestorePoint>,
    pub remaining: Vec<RemainingPoint<Need>>,
    #[schemars(with = "Option<String>")]
    pub restorable_since: Option<Timestamp>,
    #[serde_as(serialize_as = "Vec<ErrorReport>")]
    #[schemars(with = "Vec<String>")]
    pub findings: Vec<DeploymentError>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct UnreachedSubject {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub former_store: Option<Withheld<Store>>,
    #[schemars(with = "String")]
    pub folder: ArchiveFolder,
    pub subject: Subject,
}

pub(super) struct Expiring {
    pub(super) former_store: Option<Withheld<Store>>,
    pub(super) folder: ArchiveFolder,
    pub(super) repository: Repository,
    pub(super) retention: Retention,
}

impl Pruned {
    const fn new(applied: bool) -> Self { Self { applied, subjects: Vec::new(), servers: Vec::new(), unreached: Vec::new(), forgotten: Vec::new(), failures: Vec::new() } }

    async fn collect<'kept>(&mut self, mut pruning: Pin<&mut impl Stream<Item = (&'kept Expiring, &'kept Subject, Result<zirbana_backup::Pruned<Need, RepositoryError>, RepositoryError>)>>) {
        while let Some((Expiring { former_store, folder, .. }, subject, pruned)) = pruning.next().await {
            let (former_store, folder) = (former_store.clone(), *folder);
            match pruned {
                Ok(zirbana_backup::Pruned { expired, remaining, restorable_since, findings }) => {
                    let findings = findings.into_iter().map(DeploymentError::from).collect();
                    self.subjects.push(PrunedSubject { former_store, folder, subject: subject.clone(), expired, remaining, restorable_since, findings });
                }
                Err(RepositoryError::Unreached { subject, .. }) => self.unreached.push(UnreachedSubject { former_store, folder, subject }),
                Err(failure) => self.failures.push(DeploymentError::from(failure).during(format!("prune the {folder} of {subject}"))),
            }
        }
    }

    pub(super) fn with_servers(self, pruned: Vec<Result<PrunedServer, DeploymentError>>) -> Self {
        let (servers, failures): (Vec<_>, Vec<_>) = pruned.into_iter().partition_result();
        Self { servers, failures: self.failures.into_iter().chain(failures).collect(), ..self }
    }

    pub(crate) fn failures(self) -> impl Iterator<Item = DeploymentError> { self.subjects.into_iter().flat_map(|subject| subject.findings).chain(self.failures) }
}

impl fmt::Display for Pruned {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let verb = if self.applied { "Deleted" } else { "Delete" };
        self.subjects.iter().try_for_each(|PrunedSubject { former_store, subject, expired, remaining, findings, .. }| {
            let place = fmt::from_fn(|out| former_store.iter().try_for_each(|store| write!(out, " in {store}")));
            expired.iter().try_for_each(|point| writeln!(out, "{verb} {} of {subject}{place}", point.name))?;
            let overdue = remaining.iter().filter(|remaining| !matches!(remaining.need, Need::Recent | Need::Until(_) | Need::Requested));
            overdue.into_iter().try_for_each(|RemainingPoint { point, need }| writeln!(out, "Keep {} of {subject}{place}, as {need}", point.name))?;
            findings.iter().try_for_each(|finding| writeln!(out, "{}", Report::new(finding)))
        })?;
        self.servers.iter().try_for_each(|PrunedServer { former_store, instance, is_removed, expired, .. }| {
            let place = fmt::from_fn(|out| former_store.iter().try_for_each(|store| write!(out, " in {store}")));
            expired.iter().try_for_each(|label| writeln!(out, "{verb} base backup {label} of {instance}{place}"))?;
            if *is_removed { writeln!(out, "{verb} the whole continuous archive of {instance}{place}, as nothing archives there and all of it is past `keep`") } else { Ok(()) }
        })?;
        self.failures.iter().try_for_each(|failure| writeln!(out, "{}", Report::new(failure)))?;
        if let unreached @ [_, ..] = self.unreached.as_slice() {
            writeln!(out, "Left for the next run: {}", unreached.iter().format_with(", ", |UnreachedSubject { folder, subject, .. }, each| each(&format_args!("{folder} of {subject}"))))?;
        }
        self.forgotten.iter().try_for_each(|store| writeln!(out, "{store}, which the environment left, holds no archive of it any more"))?;
        let is_idle =
            self.failures.is_empty() && self.forgotten.is_empty() && self.subjects.iter().all(|subject| subject.expired.is_empty()) && self.servers.iter().all(|server| server.expired.is_empty());
        if is_idle { out.write_str("No archive is past its retention\n") } else { Ok(()) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn kept(document: &Document, instances: &[Instance<impl ServicePlacement>], named: &Environment, state: &Snapshot, pending: &BTreeSet<Address>) -> BTreeMap<ArchiveFolder, Retention> {
    let policy = named.backup.as_ref();
    let archives = policy.and_then(|policy| policy.schedule).map(|schedule| (ArchiveFolder::Backups, Retention { schedule, subjects: subjects(instances, named, state, pending) }));
    let sanitized = policy
        .and_then(|policy| policy.sanitized)
        .map(|schedule| (ArchiveFolder::Sanitized, Retention { schedule, subjects: sanitized::subjects(document, named).into_iter().chain(branches::entries(named, instances)).collect() }));
    archives.into_iter().chain(sanitized).collect()
}

fn subjects(instances: &[Instance<impl ServicePlacement>], named: &Environment, state: &Snapshot, pending: &BTreeSet<Address>) -> BTreeSet<Subject> {
    let sources = data::sources(data::declared(instances, super::volumes(named)));
    let kept = |data: &Data| match Selector::from(data) {
        Selector::Database(Database { instance, name }) => removal::protection(state, &instance, &name),
        Selector::Resource(owner) => removal::resource_protection(state, &owner),
    };
    let expiring = sources.into_iter().filter(|(data, owners)| owners.is_disjoint(pending) && data.covered(state) && kept(data).is_none());
    expiring.map(|(data, _)| data.subject(state)).collect()
}

impl Archives<'_> {
    async fn expiring(&self, document: &Document, instances: &[Instance<impl ServicePlacement>], state: &Snapshot, pending: &BTreeSet<Address>) -> Result<Vec<Expiring>, DeploymentError> {
        let (former_store, needed) = (self.is_former().then(|| Withheld::from(self.policy.store.clone())), needed(state, pending));
        let kept = if former_store.is_none() { kept(document, instances, self.named, state, pending) } else { scheduled(&self.policy) };
        let opening = stream::iter(kept).then(async |(folder, retention)| {
            let repository = self.deletion(folder).await?;
            let subjects = if former_store.is_some() { found(&repository, |subject| folder != ArchiveFolder::Backups || !needed(subject)).await? } else { retention.subjects };
            Ok::<_, DeploymentError>(Expiring { former_store: former_store.clone(), folder, repository, retention: Retention { subjects, ..retention } })
        });
        opening.try_collect().await
    }
}

pub(crate) fn scheduled(policy: &zirbana::backups::Backups) -> BTreeMap<ArchiveFolder, Retention> {
    let folders = [(ArchiveFolder::Backups, policy.schedule), (ArchiveFolder::Sanitized, policy.sanitized)];
    folders.into_iter().filter_map(|(folder, schedule)| Some((folder, Retention { schedule: schedule?, subjects: BTreeSet::new() }))).collect()
}

pub(super) async fn found(repository: &Repository, is_expiring: impl Fn(&Subject) -> bool) -> Result<BTreeSet<Subject>, DeploymentError> {
    let Listing { archives, unread } = match repository.list(None, Versions::Current).await {
        Err(RepositoryError::Storage(gone)) if gone.kind() == ErrorKind::NotFound => return Ok(BTreeSet::new()),
        listed => listed?,
    };
    let subjects = archives.into_iter().map(|archive| archive.subject).chain(unread.into_iter().map(|unread| unread.subject));
    Ok(subjects.filter(is_expiring).collect())
}

pub(crate) fn protected(state: &Snapshot) -> BTreeSet<Subject> {
    let resources = state.records.keys().filter(|owner| matches!(owner.kind(), Kind::Bucket | Kind::Volume)).map(|owner| data::archived_subject(state, owner));
    let databases = state.services.instances.iter().flat_map(|(instance, held)| {
        let shares = held.ownership.iter().flat_map(|ownership| ownership.shares.keys()).map(|name| Database { instance: instance.clone(), name: name.clone() });
        shares.chain([Database::key_value(instance.clone())]).map(|database| database.subject())
    });
    resources.chain(databases).filter(needed(state, &BTreeSet::new())).collect()
}

fn needed(state: &Snapshot, pending: &BTreeSet<Address>) -> impl Fn(&Subject) -> bool {
    let is_needed = |owner: &&Address| matches!(owner.kind(), Kind::Bucket | Kind::Volume) && (pending.contains(*owner) || removal::resource_protection(state, owner).is_some());
    let resources = state.records.keys().chain(pending).filter(is_needed).map(|owner| data::archived_subject(state, owner)).collect::<BTreeSet<_>>();
    let restoring = pending.iter().filter_map(|owner| state.services.home(owner)).map(|(instance, _)| instance.to_string()).collect::<BTreeSet<_>>();
    let is_protected = |subject: &Subject| subject.service.parse::<Name>().is_ok_and(|instance| removal::protection(state, &instance, &subject.name).is_some());
    move |subject| resources.contains(subject) || restoring.contains(&subject.service) || is_protected(subject)
}

// --- [RUNS]

pub(crate) async fn prune(run: &Run, document: &Document, environment: &Name, host: &Host, apply: bool) -> Result<Pruned, DeploymentError> {
    let settled = OptionFuture::from(apply.then(|| server_copies::settle(run, document, environment, host))).await.transpose();
    let stores = Archives::every(run, document, environment, host, &Scope::Prune).await?;
    let [Archives { operator, named, .. }, ..] = stores.as_slice() else { return Ok(Pruned::new(apply)) };
    let is_kept_by_time = |archives: &Archives<'_>| archives.is_former() || archives.policy.continuous.is_some() || archives.policy.schedule.or(archives.policy.sanitized).is_some();
    stores.iter().any(is_kept_by_time).ok_or_else(|| zirbana::errors::Site::from(&named.id).key("backup").refuse("nothing here expires. State `schedule`, `sanitized` or `continuous` with `keep`"))?;
    let opened = async |state: &Snapshot| {
        let instances = crate::definition::target::placement(document, named, &state.native())?.resources.instances;
        let open = recovery::Open::of(state);
        let pending = open.iter().flat_map(recovery::Open::owners).chain(lost_machine::Awaited::of(state).addresses(state)).collect();
        let opening = stream::iter(&stores).then(async |archives| {
            let expiring = run.bounded(async || archives.expiring(document, &instances, state, &pending).await).await;
            if archives.is_former() {
                DeploymentError::contained(expiring).map(|found| found.map_err(|error| error.during(format!("prune {}, which the environment left", archives.policy.store))))
            } else {
                expiring.map(Ok)
            }
        });
        let (expiring, failures): (Vec<_>, Vec<_>) = opening.try_collect::<Vec<_>>().await?.into_iter().partition_result();
        Ok::<_, DeploymentError>((expiring.into_iter().flatten().collect::<Vec<_>>(), failures))
    };
    if apply {
        let scope = zirbana_state::Scope::write([Address::from(Segment::Backup)]).reading([""]);
        let prune = async |claim: &Claim| {
            let state = claim.state();
            let restores = recovery::Open::of(&state).map(|open| open.request).into_iter().chain(lost_machine::reservations(&state)).collect::<BTreeSet<_>>();
            let admit = async || Ok::<_, DeploymentError>(claim.admit().await?);
            let (expiring, unopened) = opened(&state).await?;
            let mut report = expire(run, &expiring, state.declared.is_some().then_some(&restores), &admit).await;
            report.failures.extend(unopened);
            Ok(report.with_servers(servers(run, &stores, &state, async |expiry| expiry.expire(run, &admit).await).await))
        };
        let mut report = operator.claimed(run, scope, format_args!("backup prune {environment}"), prune).await?;
        report.failures.extend(settled.err());
        let branched = Box::pin(branches::prune(run, document, named, host)).await;
        report.failures.extend(branched.err().map(|error| error.during("remove former branches of sanitized archives".to_owned())));
        for archives in stores.iter().filter(|archives| archives.is_former()) {
            match archives.forget_empty(run, format_args!("backup prune {environment}")).await {
                Ok(forgotten) => report.forgotten.extend(forgotten),
                Err(DeploymentError::Ended { .. }) if !report.failures.is_empty() => {}
                Err(error) => report.failures.push(error.during(format!("look for archives left in {}", archives.policy.store))),
            }
        }
        recoverability::follow(run, document, named, host).await;
        Ok(report)
    } else {
        let state = run.bounded(async || operator.state().await).await?;
        let (expiring, unopened) = opened(&state).await?;
        let previewing = pin!(
            stream::iter(&expiring)
                .flat_map(|expiring| expiring.repository.preview(&expiring.retention.subjects, expiring.retention.schedule.keep.into()).map(move |(subject, pruned)| (expiring, subject, pruned)))
        );
        let mut report = Pruned::new(false);
        let ended = run.bounded(async || {
            report.collect(previewing).await;
            Ok::<_, DeploymentError>(())
        });
        let ended = ended.await.err();
        report.failures.extend(unopened.into_iter().chain(ended));
        Ok(report.with_servers(servers(run, &stores, &state, async |expiry| expiry.preview(run).await).await))
    }
}

async fn servers(run: &Run, stores: &[Archives<'_>], state: &Snapshot, work: impl AsyncFn(Expiry) -> Vec<Result<PrunedServer, DeploymentError>>) -> Vec<Result<PrunedServer, DeploymentError>> {
    let pruning = stream::iter(stores).then(async |archives| match run.bounded(async || archives.expiry(state).await).await {
        Ok(Some(expiry)) => work(expiry).await,
        Ok(None) => Vec::new(),
        Err(failure) => vec![Err(failure.during(format!("open the continuous archives in {}", archives.policy.store)))],
    });
    pruning.flat_map(stream::iter).collect().await
}

pub(super) async fn expire(run: &Run, expiring: &[Expiring], running: Option<&BTreeSet<Uuid>>, admit: &impl AsyncFn() -> Result<(), DeploymentError>) -> Pruned {
    let (mut report, refusal) = (Pruned::new(true), OnceCell::new());
    let ended = {
        let admit = async || refusal.get().is_none() && run.bounded(admit).await.map_err(|reason| drop(refusal.set(reason))).is_ok();
        let has_ended = async |request| running.is_some_and(|running| !running.contains(&request));
        let mut pruning = pin!(stream::iter(expiring).flat_map(|expiring| {
            let Expiring { repository, retention: Retention { schedule, subjects }, .. } = expiring;
            let policy = Policy { keep: schedule.keep.into(), idle: Duration::from(schedule.every).into() };
            repository.prune(subjects, policy, &admit, &has_ended).map(move |(subject, pruned)| (expiring, subject, pruned))
        }));
        let ended = run.bounded(async || {
            report.collect(pruning.as_mut()).await;
            Ok::<_, DeploymentError>(())
        });
        let ended = ended.await.err();
        run.settling(ready(()), report.collect(pruning)).await;
        ended
    };
    report.failures.extend(refusal.into_inner().or(ended));
    report
}
