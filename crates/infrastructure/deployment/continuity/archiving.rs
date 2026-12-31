use core::{future::ready, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;

use futures::future::join_all;
use futures::{StreamExt, stream};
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
use zirbana_backup::{RepositoryError, Subject, Terms, Versions};
use zirbana_docker::ProjectClient;
use zirbana_placement::catalog::{ServiceEngine, postgres_image};
use zirbana_placement::services::{Instance, ServicePlacement};
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker::{self, ArchiveClient, IsolatedServer, RecoveryEnd, Restoration};
use zirbana_postgres::installation::Installation;
use zirbana_postgres::pgbackrest::{self, Archive, Archiving, BaseBackup, Cluster, Interval, Policy, Problem, Recovery, Repository, Stanza, StanzaLock, Target, Unrecoverable, Writer};
use zirbana_state::Scope;

use super::{ArchiveAccess, refused};
use crate::accounts::Accounts;
use crate::containers::pinned;
use crate::definition::disclosure::Withheld;
use crate::definition::target::placement;
use crate::host::Run;
use crate::operator::Operator;
use crate::services::{RecordSource, ServiceTarget};
use crate::state::Snapshot;
use crate::state::record::Record;
use crate::state::work::duties::{ArchiveFolder, RetentionPolicy};
use crate::{DeploymentError, FailureClass};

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

#[derive(Debug, Clone, Copy, PartialEq, derive_more::Display)]
enum Finding<'archive> {
    #[display("The server archives nothing, as `archive_mode` is off there. The next `apply` turns it on")]
    SwitchedOff,
    #[display("{_0}")]
    Archive(Problem<'archive>),
}

impl<'archive> Finding<'archive> {
    fn all(archive: &'archive Archive, policy: &Policy, now: Timestamp) -> impl Iterator<Item = Self> {
        let is_off = archive.writer.is_some_and(|writer| writer.archived_through.is_none());
        is_off.then_some(Self::SwitchedOff).into_iter().chain(archive.problems(policy, now).map(Self::Archive))
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PrunedServer {
    pub store: Withheld<Store>,
    pub instance: Name,
    pub is_removed: bool,
    pub expired: Vec<String>,
    pub remaining: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub recoverable_since: Option<Timestamp>,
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
    fn findings<'archive>(&self, archive: &'archive Archive, now: Timestamp) -> Vec<Finding<'archive>> {
        Finding::all(archive, &self.policy, now).filter(|finding| self.is_expiring || !matches!(finding, Finding::Archive(Problem::Unexpired(_)))).collect()
    }

    pub(crate) fn reviewed(&self, prior: Option<&ArchiveReview>, now: Timestamp) -> Option<(ArchiveReview, Vec<String>)> {
        let Self { archive, policy, .. } = self;
        let archive = archive.as_ref().ok()?;
        let began = prior.map_or(now, |review| review.began);
        let awaits_first = Duration::try_from(now.duration_since(began)).is_ok_and(|age| age < policy.every);
        let before = prior.map_or_default(|review| self.findings(&review.archive, now));
        let standing = self.findings(archive, now).into_iter().filter(|finding| before.contains(finding) && !(awaits_first && *finding == Finding::Archive(Problem::NoBaseBackup)));
        Some((ArchiveReview { began, archive: archive.clone() }, standing.map(|finding| finding.to_string()).collect()))
    }

    fn report(self, now: Timestamp) -> Result<ServerArchive, DeploymentError> {
        let problems = self.archive.as_ref().map_or_default(|archive| self.findings(archive, now).iter().map(Finding::to_string).collect());
        let Self { instance, archive, .. } = self;
        let intervals = archive?.intervals().map(RecoverableInterval::from).collect();
        Ok(ServerArchive { instance, intervals, problems })
    }
}

// --- [EXPIRY]

pub(super) struct Expiry<'run> {
    run: &'run Run,
    docker: ProjectClient,
    policy: &'run RetentionPolicy<ArchiveAccess<Accounts>>,
    leases: zirbana_backup::Repository,
    servers: BTreeMap<Name, Archiving>,
}

// --- [TURNS]

pub(super) struct Turn(Stanza);

impl StanzaLock for Turn {
    fn stanza(&self) -> &Stanza { &self.0 }
}

enum Unfinished {
    Occupied,
    Failed(DeploymentError),
}

impl From<RepositoryError> for Unfinished {
    fn from(error: RepositoryError) -> Self { if let RepositoryError::Leased { .. } = error { Self::Occupied } else { Self::Failed(error.into()) } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SERVERS]

impl ArchiveAccess<Accounts> {
    async fn archiving(&self, policy: Policy) -> Result<impl Fn(&Name) -> Result<Archiving, DeploymentError> + use<>, DeploymentError> {
        let store = <pgbackrest::Store>::try_from(&self.logins.bucket(&self.store, self.credential.as_ref()).await?)?;
        let repository = Repository { store, path: self.path(ArchiveFolder::Continuous), authority: None, passphrase: None };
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
                admitting.map(drop).map_err(|failure| failure.during("read the login that expires continuous archives"))?;
            }
            Ok(servers)
        };
        self.run.bounded(admitting).await
    }

    pub(crate) async fn prepare_archives<'served>(&self, servers: impl IntoIterator<Item = (ServiceTarget<'served>, &'served Archiving)>) -> Result<(), DeploymentError> {
        let servers = servers.into_iter().collect::<Vec<_>>();
        let Some(store) = self.environment.backup.as_ref().map(|backup| &backup.store).filter(|_| !servers.is_empty()) else { return Ok(()) };
        let leases = self.archive_folder(ArchiveFolder::Continuous, store).await?;
        let preparing = servers.into_iter().map(async |(target, Archiving { stanza, .. })| {
            let creating = async |turn: Turn| Ok::<_, DeploymentError>(target.postgres()?.prepare_archive(&turn).await?);
            let prepared = in_turn(&leases, stanza, Duration::ZERO, creating).await;
            prepared.err().map(|failure| failure.during("prepare its archive").at(target.stored.instance.address(target.stored.name)))
        });
        DeploymentError::all(join_all(preparing).await.into_iter().flatten())
    }
}

fn policy(Continuous { keep, recovery_point_objective, base_backups: BaseBackups { every, full } }: &Continuous) -> Policy {
    Policy { objective: (*recovery_point_objective).into(), every: quantities::Duration::from(*every).into(), full: (*full).into(), keep: quantities::Duration::from(*keep).into() }
}

pub(super) fn declared(named: &Environment) -> Option<(&Store, &Continuous)> { named.backup.as_ref().and_then(|backup| Some((&backup.store, backup.continuous.as_ref()?))) }

pub(crate) fn archived<P: ServicePlacement>(instances: &[Instance<P>]) -> impl Iterator<Item = &Instance<P>> {
    instances.iter().filter(|instance| instance.hosting.engine() == Some(ServiceEngine::Postgres))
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
            let (archiving, server) = (archiving(instance)?, ServiceTarget { docker, stored: record.only(instance)? }.postgres()?);
            let copying = async |turn: Turn| {
                let taking = run.bounded(async || Ok::<_, DeploymentError>(server.back_up(&archiving, &turn, None).await?));
                run.settling(taking, docker.finished()).await
            };
            run.settling(in_turn(leases, &archiving.stanza, Terms { .. }.term, copying), docker.finished()).await.map(Option::flatten)
        };
        let taken = taking.await.map_err(|failure: DeploymentError| failure.during(format!("take a base backup of {instance}")));
        taken.map(|taken| Some((instance.0.clone(), taken?))).transpose()
    });
    Ok(copying.filter_map(ready).collect::<Vec<_>>().await.into_iter().partition_result())
}

// --- [EXAMINATION]

impl Operator<'_> {
    pub(super) async fn continuous_archives(&self, selects: impl Fn(&Name) -> bool) -> Result<(Vec<ServerArchive>, Vec<DeploymentError>), DeploymentError> {
        Ok(self.examined(selects).await?.into_iter().map(|examined| examined.report(Timestamp::now())).partition_result())
    }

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
        let instances = placement(self.document, self.environment, &state.native())?.resources.instances;
        let servers = self.run.bounded(async || self.archived_servers(&instances).await).await?;
        let is_expiring = self.environment.backup.as_ref().is_some_and(|backup| backup.deletion.is_some());
        let examining = servers.into_iter().filter(|(instance, _)| selects(instance)).map(async |(instance, archiving)| {
            let unread = Archive::default();
            let archive = self.read_archive(state, &instance, &archiving, known(&instance).map_or(&unread, |review| &review.archive)).await;
            let archive = archive.map_err(|failure| failure.during(format!("read the continuous archive of {instance}")));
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
                reading.await.map_err(|unread| DeploymentError::Failed(nev![silent, unread.during("read it from this computer instead")]))
            }
        }
    }
}

pub(super) fn recoverable_since(archive: &Archive) -> Option<Timestamp> { archive.intervals().map(|interval| *interval.instants.start()).min() }

// --- [EXPIRY]

impl<'run> Expiry<'run> {
    pub(super) const fn is_empty(&self) -> bool { self.servers.is_empty() }

    pub(super) async fn open(run: &'run Run, docker: ProjectClient, policy: &'run RetentionPolicy<ArchiveAccess<Accounts>>) -> Result<Self, DeploymentError> {
        let RetentionPolicy { store: access, schedule, .. } = policy;
        let leases = access.folder(ArchiveFolder::Continuous).await?;
        let listed = leases.list(Some(&subject(access.backend.as_ref())), Versions::Current).await;
        let is_gone = matches!(&listed, Err(RepositoryError::Storage(gone)) if gone.kind() == ErrorKind::NotFound);
        let servers = if is_gone {
            BTreeMap::new()
        } else {
            let archiving = access.archiving(Policy { every: quantities::Duration::from(schedule.every).into(), keep: schedule.keep.into(), .. }).await?;
            let (own, image) = (archiving(&access.backend)?, pinned(postgres_image(&Installation::default())));
            let stanzas = ArchiveClient { docker: &docker, image: &image, archiving: &own, network_mode: Some("host") }.stanzas().await?;
            let servers = stanzas.iter().filter_map(|stanza| stanza.to_string().parse::<Name>().ok()).map(|instance| Ok((instance.clone(), archiving(&instance)?)));
            servers.collect::<Result<_, DeploymentError>>()?
        };
        Ok(Self { run, docker, policy, leases, servers })
    }

    pub(super) async fn preview(&self) -> Vec<Result<PrunedServer, DeploymentError>> { self.each(async |instance, client| self.due(instance, client).await).await }

    pub(super) async fn expire(&self, admit: &impl AsyncFn() -> Result<(), DeploymentError>) -> Vec<Result<PrunedServer, DeploymentError>> {
        let expiring = async |instance: &Name, client: ArchiveClient<'_>| {
            self.clear_turns(client.archiving, admit).await;
            let due = self.due(instance, client).await?;
            if due.expired.is_empty() {
                return Ok(due);
            }
            self.run.bounded(admit).await?;
            let expiring = async |turn: Turn| {
                let deleting = async || {
                    if due.is_removed {
                        return Ok::<_, DeploymentError>(client.remove(&turn).await.map(|()| due.expired.clone())?);
                    }
                    Ok(client.expire(&turn).await?.into_iter().map(|backup| backup.label).collect())
                };
                self.run.bounded(deleting).await
            };
            let expired = self.run.settling(in_turn(&self.leases, &client.archiving.stanza, Terms { .. }.term, expiring), self.docker.finished()).await?;
            let expired = expired.ok_or_else(|| refused(instance, "has its archive changed by a base backup or a recovery. The next run expires what is due"))?;
            Ok::<_, DeploymentError>(PrunedServer { expired, ..due })
        };
        self.each(expiring).await
    }

    async fn due(&self, instance: &Name, client: ArchiveClient<'_>) -> Result<PrunedServer, DeploymentError> {
        let archive = self.run.bounded(async || Ok::<_, DeploymentError>(client.archive(&Archive::default()).await?)).await?;
        let (policy, now, ended) = (&client.archiving.policy, Timestamp::now(), archive.intervals().map(|interval| *interval.instants.end()).max());
        let is_declared = self.policy.declared.as_ref().is_some_and(|declared| declared.contains(&subject(instance.as_ref())));
        let is_removed = !is_declared && ended.is_some_and(|ended| ended < now.saturating_sub(policy.keep).unwrap_or(Timestamp::MIN));
        let backups = archive.clusters.iter().flat_map(|cluster| &cluster.backups).filter(|_| is_removed);
        let expired = backups.chain(archive.expiring(policy, now).filter(|_| !is_removed)).map(|backup| backup.label.clone()).collect::<Vec<_>>();
        let is_left = |backup: &BaseBackup| !expired.contains(&backup.label);
        let clusters = archive.clusters.into_iter().map(|cluster| Cluster { backups: cluster.backups.into_iter().filter(is_left).collect(), ..cluster });
        let left = Archive { clusters: clusters.collect(), writer: archive.writer };
        let remaining = left.clusters.iter().flat_map(|cluster| &cluster.backups).map(|backup| backup.label.clone()).collect();
        Ok(PrunedServer { store: self.policy.store.store.clone().into(), instance: instance.clone(), is_removed, expired, remaining, recoverable_since: recoverable_since(&left) })
    }

    async fn clear_turns(&self, Archiving { stanza, policy, .. }: &Archiving, admit: &impl AsyncFn() -> Result<(), DeploymentError>) {
        let (subjects, policy) = ([subject(&stanza.to_string())], zirbana_backup::Policy { keep: policy.keep, idle: policy.every });
        let (admit, has_ended) = (async || self.run.bounded(admit).await.is_ok(), async |_: Uuid| false);
        let failures = self.leases.prune(&subjects, policy, &admit, &has_ended).filter_map(async |(_, cleared)| cleared.err()).collect::<Vec<_>>().await;
        failures.into_iter().for_each(|failure| tracing::warn!(error = %std::error::Report::new(failure), %stanza, "could not clear the entries of ended turns, which the next prune tries again"));
    }

    async fn each(&self, work: impl AsyncFn(&Name, ArchiveClient<'_>) -> Result<PrunedServer, DeploymentError>) -> Vec<Result<PrunedServer, DeploymentError>> {
        let image = pinned(postgres_image(&Installation::default()));
        let pruning = stream::iter(&self.servers).then(async |(instance, archiving)| {
            let client = ArchiveClient { docker: &self.docker, image: &image, archiving, network_mode: Some("host") };
            work(instance, client).await.map_err(|failure| failure.during(format!("expire base backups of {instance}")))
        });
        pruning.collect().await
    }
}

// --- [RECOVERY]

impl Operator<'_> {
    pub(super) async fn recovery(&self, state: &Snapshot, instance: &Name, target: Target) -> Result<(Archiving, Recovery), DeploymentError> {
        let archiving = self.archiving(instance).await?;
        let archive = self.read_archive(state, instance, &archiving, &Archive::default()).await?;
        let unarchived = match (target, archive.writer) {
            (Target::Instant { at, .. }, Some(Writer { archived_through: Some(through), .. })) if through < at && at <= Timestamp::now() => Some(at),
            _ => None,
        };
        let archive = match unarchived {
            Some(at) => {
                self.serve(RecordSource::Plan(state), instance, async |server| Ok(server.postgres()?.archive_through(at, ARCHIVED_WITHIN).await?)).await?;
                self.read_archive(state, instance, &archiving, &archive).await?
            }
            None => archive,
        };
        let recovery = target.resolve(&archive).map_err(|unreached| refused(instance, format_args!("cannot return there, as {unreached}")))?;
        Ok((archiving, recovery))
    }

    pub(super) async fn newest_recoveries(&self, state: &Snapshot, selects: impl Fn(&Name) -> bool) -> Result<BTreeMap<Name, (Recovery, Timestamp)>, DeploymentError> {
        let recovering = self.examine_archives(state, selects, |_| None).await?.into_iter().map(|Examined { instance, archive, .. }| {
            let archive = archive?;
            let recovery = match Target::Newest.resolve(&archive) {
                Ok(recovery) => recovery,
                Err(Unrecoverable::Empty) => return Ok(None),
                Err(unreached) => return Err(refused(&instance, unreached)),
            };
            let leading = archive.intervals().filter(|interval| (interval.followed, *interval.positions.end()) == (recovery.timeline(), recovery.reaches()));
            let until = leading.map(|interval| *interval.instants.end()).max().unwrap_or(recovery.backup().completed);
            Ok(Some((instance, (recovery, until))))
        });
        recovering.filter_map(Result::transpose).collect()
    }

    pub(super) async fn stage_recovered(&self, server: ServiceTarget<'_>, restoration: &Restoration, recovery: &Recovery) -> Result<(), DeploymentError> {
        let instance: &Name = server.stored.name;
        let (archiving, postgres) = (self.archiving(instance).await?, server.postgres()?);
        let staging = async |recovery: &Recovery| Ok::<_, DeploymentError>(Box::pin(restoration.stage_recovered(&postgres, &archiving, recovery, None)).await.map(drop)?);
        let staging = async |_: Turn| following(&postgres, &archiving, recovery, staging).await;
        self.run.settling(self.taking_turns(instance, staging), server.docker.finished()).await
    }

    pub(super) async fn replay(&self, server: ServiceTarget<'_>, database: Option<&str>, archiving: &Archiving, recovery: &Recovery) -> Result<RecoveryEnd, DeploymentError> {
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
        let rehearsing = async |_: Turn| self.run.bounded(async || Ok::<_, DeploymentError>(Box::pin(postgres.container().with_recovered(archiving, recovery, database, checking)).await?)).await;
        self.run.settling(self.taking_turns(server.stored.name, rehearsing), server.docker.finished()).await
    }

    async fn archiving(&self, instance: &Name) -> Result<Archiving, DeploymentError> {
        let (store, continuous) = required(self.environment, instance)?;
        self.run.bounded(async || self.archive_access(store, None).archiving(policy(continuous)).await?(instance)).await
    }

    pub(super) async fn taking_turns<T, Work: Future<Output = Result<T, DeploymentError>>>(&self, instance: &Name, work: impl FnOnce(Turn) -> Work) -> Result<T, DeploymentError> {
        let (store, _) = required(self.environment, instance)?;
        let leases = self.archive_folder(ArchiveFolder::Continuous, store).await?;
        let done = in_turn(&leases, &Stanza::try_from(instance.to_string())?, Terms { .. }.term, work).await?;
        let occupied = || DeploymentError::reported(FailureClass::Retry, format!("{instance} has its archive changed by another base backup, expiry or recovery. Repeat this once that ended"));
        done.ok_or_else(occupied)
    }
}

pub(super) async fn following<T>(server: &docker::Instance<'_>, archiving: &Archiving, planned: &Recovery, stage: impl AsyncFn(&Recovery) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let (stanza, BaseBackup { label, position, .. }) = (&archiving.stanza, planned.backup());
    let failure = match stage(planned).await {
        Ok(staged) => return Ok(staged),
        Err(failure) => failure,
    };
    let Ok(archive) = server.archive(stanza, &Archive::default()).await else { return Err(failure) };
    if archive.clusters.iter().flat_map(|cluster| &cluster.backups).any(|backup| backup.label == *label) {
        return Err(failure);
    }
    let missing = |unreached| refused(stanza, format_args!("no longer has base backup {label}, from which the plan returns, and {unreached}"));
    let other = planned.target().resolve(&archive).map_err(missing)?;
    let is_same_line = (other.timeline(), other.backup().position.system) == (planned.timeline(), position.system);
    is_same_line.ok_or_else(|| {
        refused(stanza, format_args!("no longer has base backup {label}, and another one leads to {} along timeline {} alone. Plan the restore again", planned.target(), other.timeline()))
    })?;
    stage(&other).await
}

fn required<'named>(named: &'named Environment, instance: &Name) -> Result<(&'named Store, &'named Continuous), DeploymentError> {
    declared(named).ok_or_else(|| refused(instance, "has no continuous archive to return from. State `continuous` in `backups(…)` and run `apply`, which begins one"))
}

// --- [TURNS]

pub(super) fn subject(stanza: &str) -> Subject { Subject { service: ServiceEngine::Postgres.to_string(), name: stanza.to_owned() } }

async fn in_turn<T, Work: Future<Output = Result<T, DeploymentError>>>(
    leases: &zirbana_backup::Repository,
    stanza: &Stanza,
    patience: Duration,
    work: impl FnOnce(Turn) -> Work,
) -> Result<Option<T>, DeploymentError> {
    match leases.leased(&subject(&stanza.to_string()), Terms { patience, .. }, async || work(Turn(stanza.clone())).await.map_err(Unfinished::Failed)).await {
        Ok(done) => Ok(Some(done)),
        Err(Unfinished::Occupied) => Ok(None),
        Err(Unfinished::Failed(failure)) => Err(failure),
    }
}
