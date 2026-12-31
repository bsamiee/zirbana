use core::{fmt, future::ready, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;

use futures::future::join_all;
use futures::{Stream, StreamExt, TryFutureExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::nev;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::backups::{BaseBackups, Continuous};
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::provider::Store;
use zirbana::quantities;
use zirbana_backup::{Need, RepositoryError, Subject, Terms, Versions};
use zirbana_docker::ProjectClient;
use zirbana_placement::catalog::{ServiceEngine, postgres_image};
use zirbana_placement::services::{Instance, ServicePlacement};
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker::{ArchiveClient, IsolatedServer, RecoveryEnd};
use zirbana_postgres::installation::Installation;
use zirbana_postgres::pgbackrest::{Archive, Archiving, BaseBackup, Interval, Policy, Problem, Recovery, Repository, Stanza, StanzaLock, Target, Unrecoverable, Writer};
use zirbana_registry::PinnedImage;
use zirbana_state::Scope;

use super::pruning::{Admission, PrunedSubject, RetainedCopy, StoredCopy};
use super::{ArchiveAccess, Archives};
use crate::accounts::Accounts;
use crate::containers::pinned;
use crate::host::Run;
use crate::operator::Operator;
use crate::services::{RecordSource, ServiceTarget};
use crate::state::Snapshot;
use crate::state::record::Record;
use crate::state::work::duties::{ArchiveFolder, RetentionPolicy};
use crate::{DeploymentError, FailureClass, during};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const REVIEWS: &str = "monitoring-continuous-archives";

const ARCHIVED_WITHIN: Duration = Duration::from_mins(1);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORTS]

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ServerArchive {
    pub instance: Name,
    pub intervals: Vec<RecoverableInterval>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<String>,
}

impl fmt::Display for ServerArchive {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { instance, intervals, problems } = self;
        intervals.iter().try_for_each(|RecoverableInterval { timeline, from, until, is_current, base_backups, .. }| {
            let end = if *is_current { ", and it goes on" } else { "" };
            writeln!(out, "{instance}  any moment from {from} until {until}{end}  timeline {timeline}  {} base backups", base_backups.len())
        })?;
        problems.iter().try_for_each(|problem| writeln!(out, "{instance}: {problem}"))
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RecoverableInterval {
    pub timeline: u32,
    #[schemars(with = "String")]
    pub from: Timestamp,
    #[schemars(with = "String")]
    pub until: Timestamp,
    pub is_current: bool,
    pub base_backups: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub images: BTreeSet<String>,
}

impl From<Interval<'_>> for RecoverableInterval {
    fn from(Interval { timeline, instants, is_current, backups, .. }: Interval<'_>) -> Self {
        let (from, until) = instants.into_inner();
        let images = backups.iter().filter_map(|backup| backup.image.clone()).collect();
        Self { timeline, from, until, is_current, base_backups: backups.into_iter().map(|backup| backup.label.clone()).collect(), images }
    }
}

// --- [REVIEWS]

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ArchiveReview {
    began: Timestamp,
    archive: Archive,
}

pub(crate) struct Examined {
    pub(crate) instance: Name,
    pub(crate) archive: Result<Archive, DeploymentError>,
    policy: Policy,
    is_expiring: bool,
}

impl Examined {
    fn problems<'archive>(&self, archive: &'archive Archive, now: Timestamp) -> Vec<Problem<'archive>> {
        archive.problems(&self.policy, now).filter(|problem| self.is_expiring || !matches!(problem, Problem::Unexpired(_))).collect()
    }

    pub(crate) fn reviewed(&self, prior: Option<&ArchiveReview>, now: Timestamp) -> Option<(ArchiveReview, Vec<String>)> {
        let Self { archive, policy, .. } = self;
        let archive = archive.as_ref().ok()?;
        let began = prior.map_or(now, |review| review.began);
        let awaits_first = Duration::try_from(now.duration_since(began)).is_ok_and(|age| age < policy.every);
        let before = prior.map_or_default(|review| self.problems(&review.archive, now));
        let standing = self.problems(archive, now).into_iter().filter(|problem| before.contains(problem) && !(awaits_first && *problem == Problem::NoBaseBackup));
        Some((ArchiveReview { began, archive: archive.clone() }, standing.map(|problem| problem.to_string()).collect()))
    }

    pub(super) fn report(self, now: Timestamp) -> Result<ServerArchive, DeploymentError> {
        let problems = self.archive.as_ref().map_or_default(|archive| self.problems(archive, now).iter().map(Problem::to_string).collect());
        let Self { instance, archive, .. } = self;
        let intervals = archive?.intervals().map(RecoverableInterval::from).collect();
        Ok(ServerArchive { instance, intervals, problems })
    }
}

// --- [EXPIRY]

pub(super) struct ExpiringServers<'policy> {
    docker: ProjectClient,
    image: PinnedImage,
    policy: &'policy RetentionPolicy<ArchiveAccess<Accounts>>,
    leases: zirbana_backup::Repository,
    servers: BTreeMap<Name, Archiving>,
}

// --- [TURNS]

pub(super) struct Turn {
    pub(super) archiving: Archiving,
}

impl StanzaLock for Turn {
    fn stanza(&self) -> &Stanza { &self.archiving.stanza }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SERVERS]

impl ArchiveAccess<Accounts> {
    async fn archiving(&self, policy: Policy) -> Result<impl Fn(&Name) -> Result<Archiving, DeploymentError> + use<>, DeploymentError> {
        let repository = Repository::in_bucket(&self.logins.bucket(&self.store, self.credential.as_ref()).await?, self.path(ArchiveFolder::Continuous))?;
        Ok(move |instance: &Name| Ok::<_, DeploymentError>(Archiving { stanza: Stanza::try_from(instance.to_string())?, repository: repository.clone(), policy, .. }))
    }
}

impl Operator<'_> {
    pub(crate) async fn archived_servers(&self, instances: &[Instance<impl ServicePlacement>]) -> Result<BTreeMap<Name, Archiving>, DeploymentError> {
        let mut archived = archived(instances).map(Instance::name).peekable();
        match declared(self.environment).filter(|_| archived.peek().is_some()) {
            Some((store, continuous)) => {
                let archiving = self.archive_access(store, None).archiving(policy(continuous)).await?;
                archived.map(|instance| Ok((instance.clone(), archiving(instance)?))).collect()
            }
            None => Ok(BTreeMap::new()),
        }
    }

    pub(crate) async fn admitted_servers(&self, instances: &[Instance<impl ServicePlacement>]) -> Result<BTreeMap<Name, Archiving>, DeploymentError> {
        let admitting = async || {
            let servers = self.archived_servers(instances).await?;
            let expiring = self.environment.backup.as_ref().and_then(|backup| Some((&backup.store, &backup.deletion.as_ref()?.credential, backup.continuous.as_ref()?)));
            if let Some((store, credential, continuous)) = expiring.filter(|_| !servers.is_empty()) {
                let admitting = self.archive_access(store, Some(credential)).archiving(policy(continuous)).await;
                admitting.map(drop).map_err(during("read the login that expires continuous archives"))?;
            }
            Ok(servers)
        };
        self.run.bounded(admitting).await
    }

    pub(crate) async fn prepare_archives<'served>(&self, servers: impl IntoIterator<Item = (ServiceTarget<'served>, &'served Archiving)>) -> Result<(), DeploymentError> {
        let servers = servers.into_iter().collect::<Vec<_>>();
        if servers.is_empty() {
            return Ok(());
        }
        let leases = Archives::open(self)?.folder(ArchiveFolder::Continuous).await?;
        let preparing = servers.into_iter().map(async |(target, archiving)| {
            let creating = async |turn: Turn| Ok::<_, DeploymentError>(target.postgres()?.prepare_archive(&turn).await?);
            let prepared = in_turn(&leases, archiving, Duration::ZERO, creating).await;
            prepared.err().map(|failure| failure.during("prepare its archive").at(target.stored.instance.address(target.stored.name)))
        });
        DeploymentError::all(join_all(preparing).await.into_iter().flatten())
    }
}

fn policy(Continuous { keep, recovery_point_objective, base_backups: BaseBackups { every, full } }: &Continuous) -> Policy {
    Policy { objective: (*recovery_point_objective).into(), every: quantities::Duration::from(*every).into(), full: (*full).into(), keep: quantities::Duration::from(*keep).into() }
}

pub(super) fn declared(named: &Environment) -> Option<(&Store, &Continuous)> { named.backup.as_ref().and_then(|backup| Some((&backup.store, backup.continuous.as_ref()?))) }

pub(crate) fn archived<'placed, P: ServicePlacement + 'placed>(instances: impl IntoIterator<Item = &'placed Instance<P>>) -> impl Iterator<Item = &'placed Instance<P>> {
    instances.into_iter().filter(|instance| instance.hosting.engine() == Some(ServiceEngine::Postgres))
}

// --- [BASE_BACKUPS]

pub(super) async fn take_base_backups(
    run: &Run,
    docker: &ProjectClient,
    access: &ArchiveAccess<Accounts>,
    continuous: &Continuous,
    record: &Record,
) -> Result<(Vec<(Name, BaseBackup)>, Vec<DeploymentError>), DeploymentError> {
    let opening = async || Ok::<_, DeploymentError>((access.folder(ArchiveFolder::Continuous).await?, access.archiving(policy(continuous)).await?));
    let (leases, archiving) = &run.bounded(opening).await?;
    let copying = stream::iter(record.instances.keys()).then(async |instance| {
        let taking = async {
            let server = ServiceTarget { docker, stored: record.only(instance)? }.postgres()?;
            let copying = async |turn: Turn| {
                let taking = run.bounded(async || Ok::<_, DeploymentError>(server.back_up(&turn.archiving, &turn, None).await?));
                run.settling(taking, docker.finished()).await
            };
            run.settling(in_turn(leases, &archiving(instance)?, Terms { .. }.term, copying), docker.finished()).await.map(Option::flatten)
        };
        let taken = taking.await.map_err(|failure: DeploymentError| failure.during(format!("take a base backup of {instance}")));
        taken.map(|taken| Some((instance.0.clone(), taken?))).transpose()
    });
    Ok(copying.filter_map(ready).collect::<Vec<_>>().await.into_iter().partition_result())
}

// --- [EXAMINATION]

impl Operator<'_> {
    pub(super) async fn examined(&self, selects: impl Fn(&Name) -> bool) -> Result<Vec<Examined>, DeploymentError> {
        if declared(self.environment).is_none() {
            return Ok(Vec::new());
        }
        let reading = async || Ok::<_, DeploymentError>(self.partition().await?.child(REVIEWS).read::<String, ArchiveReview>(&Scope::everything()).await?);
        let (state, reviews) = (self.state().await?, self.run.bounded(reading).await?);
        self.examine_archives(&state, selects, |instance| reviews.get(&instance.to_string())).await
    }

    pub(crate) async fn examine_archives<'review>(
        &self,
        state: &Snapshot,
        selects: impl Fn(&Name) -> bool,
        known: impl Fn(&Name) -> Option<&'review ArchiveReview>,
    ) -> Result<Vec<Examined>, DeploymentError> {
        let instances = state.intent(self)?.resources.instances;
        let servers = self.run.bounded(async || self.archived_servers(&instances).await).await?;
        let is_expiring = self.environment.backup.as_ref().is_some_and(|backup| backup.deletion.is_some());
        let examining = servers.into_iter().filter(|(instance, _)| selects(instance)).map(async |(instance, archiving)| {
            let unread = Archive::default();
            let archive = self.read_archive(state, &instance, &archiving, known(&instance).map_or(&unread, |review| &review.archive)).await;
            let archive = archive.map_err(during(format_args!("read the continuous archive of {instance}")));
            Examined { instance, archive, policy: archiving.policy, is_expiring }
        });
        Ok(stream::iter(examining).buffered(self.run.parallel.get()).collect().await)
    }

    async fn read_archive(&self, state: &Snapshot, instance: &Name, archiving: &Archiving, known: &Archive) -> Result<Archive, DeploymentError> {
        let serving = self.serve(RecordSource::Plan(state), instance, async |target| Ok(target.postgres()?.archive(&archiving.stanza, known).await?));
        match serving.await {
            Ok(archive) => Ok(archive),
            Err(silent) => {
                let reading = self.run.bounded(async || {
                    let (docker, image) = (self.local_docker().await?, pinned(postgres_image(&Installation::default())));
                    Ok::<_, DeploymentError>(ArchiveClient { docker: &docker, image: &image, archiving, network_mode: Some("host") }.archive(known).await?)
                });
                reading.await.map_err(|unread| nev![silent, unread.during("read it from this computer instead")].into())
            }
        }
    }
}

pub(super) fn recoverable_since(archive: &Archive) -> Option<Timestamp> { archive.intervals().map(|interval| *interval.instants.start()).min() }

// --- [EXPIRY]

impl<'policy> ExpiringServers<'policy> {
    pub(super) async fn open(docker: ProjectClient, policy: &'policy RetentionPolicy<ArchiveAccess<Accounts>>) -> Result<Self, DeploymentError> {
        let RetentionPolicy { store: access, schedule, .. } = policy;
        let (leases, image) = (access.folder(ArchiveFolder::Continuous).await?, pinned(postgres_image(&Installation::default())));
        let listed = leases.list(Some(&subject(access.backend.as_ref())), Versions::Current).await;
        let is_gone = matches!(&listed, Err(RepositoryError::Storage(gone)) if gone.kind() == ErrorKind::NotFound);
        let servers = if is_gone {
            BTreeMap::new()
        } else {
            let archiving = access.archiving(Policy { every: quantities::Duration::from(schedule.every).into(), keep: schedule.keep.into(), .. }).await?;
            let own = archiving(&access.backend)?;
            let stanzas = ArchiveClient { docker: &docker, image: &image, archiving: &own, network_mode: Some("host") }.stanzas().await?;
            let servers = stanzas.iter().filter_map(|stanza| stanza.to_string().parse::<Name>().ok()).map(|instance| Ok((instance.clone(), archiving(&instance)?)));
            servers.collect::<Result<_, DeploymentError>>()?
        };
        Ok(Self { docker, image, policy, leases, servers })
    }

    pub(super) const fn is_empty(&self) -> bool { self.servers.is_empty() }

    pub(super) fn prune<'run>(&'run self, run: &'run Run, admission: Admission<'run>) -> impl Stream<Item = Result<PrunedSubject, DeploymentError>> {
        stream::iter(&self.servers).then(move |(instance, archiving)| self.expire(run, admission, instance, archiving).map_err(during(format!("expire base backups of {instance}"))))
    }

    async fn expire(&self, run: &Run, admission: Admission<'_>, instance: &Name, archiving: &Archiving) -> Result<PrunedSubject, DeploymentError> {
        let client = ArchiveClient { docker: &self.docker, image: &self.image, archiving, network_mode: Some("host") };
        if admission.applies() {
            self.clear_turns(run, admission, archiving).await;
        }
        let archive = run.bounded(async || Ok::<_, DeploymentError>(client.archive(&Archive::default()).await?)).await?;
        let due = self.due(instance, &archiving.policy, archive);
        if !admission.applies() || due.expired.is_empty() {
            return Ok(due);
        }
        admission.admit(run).await?;
        let expiring = async |turn: Turn| {
            let deleting = async || {
                if due.remaining.is_empty() {
                    return Ok::<_, DeploymentError>(client.remove(&turn).await.map(|()| due.expired.clone())?);
                }
                Ok(client.expire(&turn).await?.into_iter().map(StoredCopy::BaseBackup).collect())
            };
            run.bounded(deleting).await
        };
        let expired = run.settling(in_turn(&self.leases, archiving, Terms { .. }.term, expiring), self.docker.finished()).await?;
        let expired = expired.ok_or_else(|| DeploymentError::refused(instance, "has its archive changed by a base backup or a recovery. The next run expires what is due"))?;
        Ok(PrunedSubject { expired, ..due })
    }

    fn due(&self, instance: &Name, policy: &Policy, mut archive: Archive) -> PrunedSubject {
        let (subject, now) = (subject(instance.as_ref()), Timestamp::now());
        let is_declared = self.policy.declared.as_ref().is_some_and(|declared| declared.contains(&subject));
        let ended = archive.intervals().map(|interval| *interval.instants.end()).max();
        let is_over = !is_declared && ended.is_some_and(|ended| ended < now.saturating_sub(policy.keep).unwrap_or(Timestamp::MIN));
        let expiring = archive.expiring(policy, now).map(|backup| backup.label.clone()).collect::<BTreeSet<_>>();
        let is_due = |backup: &mut BaseBackup| is_over || expiring.contains(&backup.label);
        let expired = archive.clusters.iter_mut().flat_map(|cluster| cluster.backups.extract_if(.., is_due)).map(StoredCopy::BaseBackup).collect();
        let remaining = archive.clusters.iter().flat_map(|cluster| &cluster.backups).cloned().map(|backup| RetainedCopy { copy: StoredCopy::BaseBackup(backup), need: Need::Recent });
        let (store, remaining, restorable_since) = (self.policy.store.store.clone().into(), remaining.collect(), recoverable_since(&archive));
        PrunedSubject { store, folder: ArchiveFolder::Continuous, subject, restorable_since, expired, remaining, findings: Vec::new() }
    }

    async fn clear_turns(&self, run: &Run, admission: Admission<'_>, Archiving { stanza, policy, .. }: &Archiving) {
        let (subject, policy) = (subject(&stanza.to_string()), zirbana_backup::Policy { keep: policy.keep, idle: policy.every });
        if let Err(failure) = self.leases.prune(&subject, policy, async || admission.admit(run).await.is_ok(), async |_: Uuid| false).await {
            tracing::warn!(error = %std::error::Report::new(failure), %stanza, "could not clear the entries of ended turns, which the next prune tries again");
        }
    }
}

// --- [RECOVERY]

impl Operator<'_> {
    pub(super) async fn recovery(&self, state: &Snapshot, instance: &Name, target: Target) -> Result<Recovery, DeploymentError> {
        let archiving = self.archiving(instance).await?;
        let archive = self.read_archive(state, instance, &archiving, &Archive::default()).await?;
        let archive = match (target, archive.writer) {
            (Target::Instant { at, .. }, Some(Writer { archived_through: Some(through), .. })) if through < at && at <= Timestamp::now() => {
                self.serve(RecordSource::Plan(state), instance, async |server| Ok(server.postgres()?.archive_through(at, ARCHIVED_WITHIN).await?)).await?;
                self.read_archive(state, instance, &archiving, &archive).await?
            }
            _ => archive,
        };
        target.resolve(&archive).map_err(|unreached| DeploymentError::refused(instance, format_args!("cannot return there, as {unreached}")))
    }

    pub(super) async fn newest_recoveries(&self, state: &Snapshot, selects: impl Fn(&Name) -> bool) -> Result<BTreeMap<Name, (Recovery, Timestamp)>, DeploymentError> {
        let recovering = self.examine_archives(state, selects, |_| None).await?.into_iter().map(|Examined { instance, archive, .. }| {
            let archive = archive?;
            let recovery = match Target::Newest.resolve(&archive) {
                Ok(recovery) => recovery,
                Err(Unrecoverable::Empty) => return Ok(None),
                Err(unreached) => return Err(DeploymentError::refused(&instance, unreached)),
            };
            let leading = archive.intervals().filter(|interval| (interval.followed, *interval.positions.end()) == (recovery.timeline(), recovery.reaches()));
            let until = leading.map(|interval| *interval.instants.end()).max().unwrap_or(recovery.backup().completed);
            Ok(Some((instance, (recovery, until))))
        });
        recovering.filter_map(Result::transpose).collect()
    }

    pub(super) async fn replay(&self, server: ServiceTarget<'_>, database: Option<&str>, recovery: &Recovery) -> Result<RecoveryEnd, DeploymentError> {
        let postgres = server.postgres()?;
        let checking = async |isolated: IsolatedServer<'_>, end: RecoveryEnd| -> Result<RecoveryEnd, PostgresError> {
            let databases = match database {
                Some(database) => vec![database.to_owned()],
                None => isolated.databases().await?,
            };
            for database in &databases {
                isolated.verify(database).await?;
            }
            Ok(end)
        };
        let rehearsing = async |Turn { archiving }: Turn| {
            let replaying = async || Ok::<_, DeploymentError>(Box::pin(postgres.container().with_recovered(&archiving, recovery, database.as_slice(), checking)).await?);
            self.run.bounded(replaying).await
        };
        self.run.settling(self.taking_turns(server.stored.name, rehearsing), server.docker.finished()).await
    }

    pub(super) async fn archiving(&self, instance: &Name) -> Result<Archiving, DeploymentError> {
        let (store, continuous) = required(self.environment, instance)?;
        self.run.bounded(async || self.archive_access(store, None).archiving(policy(continuous)).await?(instance)).await
    }

    pub(super) async fn taking_turns<T, Work: Future<Output = Result<T, DeploymentError>>>(&self, instance: &Name, work: impl FnOnce(Turn) -> Work) -> Result<T, DeploymentError> {
        let (archiving, leases) = (self.archiving(instance).await?, Archives::open(self)?.folder(ArchiveFolder::Continuous).await?);
        let done = in_turn(&leases, &archiving, Terms { .. }.term, work).await?;
        let occupied = || DeploymentError::reported(FailureClass::Retry, format!("{instance} has its archive changed by another base backup, expiry or recovery. Repeat this once that ended"));
        done.ok_or_else(occupied)
    }
}

fn required<'named>(named: &'named Environment, instance: &Name) -> Result<(&'named Store, &'named Continuous), DeploymentError> {
    declared(named).ok_or_else(|| DeploymentError::refused(instance, "has no continuous archive to return from. State `continuous` in `backups(…)` and run `apply`, which begins one"))
}

// --- [TURNS]

pub(super) fn subject(stanza: &str) -> Subject { Subject { service: ServiceEngine::Postgres.to_string(), name: stanza.to_owned() } }

async fn in_turn<T, Work: Future<Output = Result<T, DeploymentError>>>(
    leases: &zirbana_backup::Repository,
    archiving: &Archiving,
    patience: Duration,
    work: impl FnOnce(Turn) -> Work,
) -> Result<Option<T>, DeploymentError> {
    match leases.leased(&subject(&archiving.stanza.to_string()), Terms { patience, .. }, || work(Turn { archiving: archiving.clone() })).await {
        Ok(done) => done.map(Some),
        Err(RepositoryError::Leased { .. }) => Ok(None),
        Err(refused) => Err(refused.into()),
    }
}
