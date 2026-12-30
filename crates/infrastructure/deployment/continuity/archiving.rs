use core::{num::NonZero, time::Duration};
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
use zirbana::app::process::Ready;
use zirbana::backups::{self, Continuous};
use zirbana::daemon::HostDuty;
use zirbana::environment::Environment;
use zirbana::names::{Name, VariableName};
use zirbana::provider::Store;
use zirbana::quantities;
use zirbana::reference::{Id, Kind};
use zirbana_backup::{RepositoryError, Subject, Terms, Versions};
use zirbana_docker::client::hosts::SYSTEM_SOCKET;
use zirbana_docker::{Docker, Host};
use zirbana_placement::catalog::{ServiceEngine, postgres_image};
use zirbana_placement::services::{Instance, ServicePlacement};
use zirbana_postgres::PostgresError;
use zirbana_postgres::docker::{self, ArchiveClient, IsolatedServer, RecoveryEnd, Restoration};
use zirbana_postgres::installation::{ADMINISTRATOR, Installation};
use zirbana_postgres::pgbackrest::{Archive, Archiving, BaseBackup, Cluster, Interval, Policy, Problem, Recovery, Repository, Stanza, StanzaLock, Target, Unrecoverable, Writer};
use zirbana_service_manager::supervision::{Period, Stop};
use zirbana_service_manager::{Schedule, Service, Timing, Trigger};

use super::{Archives, Failure, accounts, refused, repository_as, schedule};
use crate::accounts::Accounts;
use crate::accounts::credentials::Secret;
use crate::containers::pinned;
use crate::definition::disclosure::Withheld;
use crate::definition::target::placement;
use crate::errors::Surrounding;
use crate::host::Run;
use crate::host::duty::{Duty, Output};
use crate::host::ownership::{NAMESPACE, project};
use crate::host::paths::EngineHome;
use crate::machines::bootstrap::{DOCKER, engine_path};
use crate::machines::daemons::unit_place;
use crate::operator::Operator;
use crate::services::{RecordSource, ServiceTarget};
use crate::state::Snapshot;
use crate::state::record::Record;
use crate::state::work::duties::ArchiveFolder;
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const REVIEWS: &str = "monitoring-continuous-archives";

const REVIEWED_EVERY: Period = Period::from_mins(60).unwrap();

const ARCHIVED_WITHIN: Duration = Duration::from_mins(1);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DUTIES]

#[derive(Deserialize, Serialize)]
pub(crate) struct BaseBackups {
    backend: Name,
    environment: Name,
    store: Store,
    continuous: Continuous,
    pub(crate) record: Record,
    credentials: Option<BTreeMap<String, String>>,
}

impl Duty for BaseBackups {
    const NAME: &'static str = HostDuty::BaseBackup.into_str();

    async fn perform(self, run: &Run, output: &mut Output<'_>) -> Result<(), DeploymentError> {
        let Self { backend, environment, store, continuous, record, credentials } = self;
        let (accounts, project) = (accounts(credentials), &project(&backend, &environment));
        let opening = async || {
            let docker = Host::socket(SYSTEM_SOCKET.as_ref()).answer(Ready::within().into()).await?;
            let leases = repository_as(&backend, &environment, ArchiveFolder::Continuous, &store, store.credential_scope(), &accounts).await?;
            let archiving = settings((&backend, &environment), (&store, store.credential_scope(), &continuous), &accounts).await?;
            let archived =
                record.instances.keys().map(|instance| -> &Name { instance }).map(|instance| Ok((instance.clone(), archiving(instance)?))).collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
            Ok::<_, DeploymentError>((docker, leases, archived))
        };
        let (docker, leases, archived) = &run.bounded(opening).await?;
        let copying = stream::iter(archived).then(async |(instance, archiving)| {
            let taken = async {
                let target = ServiceTarget { docker, project, stored: record.only(instance)?, bound: NonZero::<usize>::MIN };
                back_up(run, docker, target, leases, archiving).await
            };
            (instance, taken.await)
        });
        let taken = copying.collect::<Vec<_>>().await;
        let printed = taken.iter().filter_map(|(instance, taken)| Some((instance, taken.as_ref().ok()?.as_ref()?)));
        let printed = printed.map(|(instance, BaseBackup { label, kind, .. })| output(&format_args!("Took {kind} base backup {label} of {instance}"))).collect::<Vec<_>>();
        let failures = taken.into_iter().filter_map(|(instance, taken)| Some(taken.err()?.during(format!("take a base backup of {instance}"))));
        DeploymentError::all(failures.chain(printed.into_iter().filter_map(Result::err))).map_err(|error| error.within(Some(Surrounding::declared(&environment))))
    }
}

// --- [REPORTS]

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ServerArchive {
    pub instance: Name,
    pub intervals: Vec<RecoverableInterval>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub problems: Vec<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RecoverableInterval {
    pub timeline: u32,
    #[schemars(with = "String")]
    pub from: Timestamp,
    #[schemars(with = "String")]
    pub until: Timestamp,
    pub is_current: bool,
    pub base_backups: Vec<String>,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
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

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PrunedServer {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub former_store: Option<Withheld<Store>>,
    pub instance: Name,
    pub is_removed: bool,
    pub expired: Vec<String>,
    pub remaining: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub recoverable_since: Option<Timestamp>,
}

impl PrunedServer {
    fn of((former_store, instance, is_served): (Option<&Withheld<Store>>, &Name, bool), archive: Archive, policy: &Policy) -> Self {
        let (now, ended) = (Timestamp::now(), archive.intervals().map(|interval| *interval.instants.end()).max());
        let is_removed = !is_served && ended.is_some_and(|ended| ended < now.saturating_sub(policy.keep).unwrap_or(Timestamp::MIN));
        let backups = archive.clusters.iter().flat_map(|cluster| &cluster.backups).filter(|_| is_removed);
        let expired = backups.chain(archive.expiring(policy, now).filter(|_| !is_removed)).map(|backup| backup.label.clone()).collect::<Vec<_>>();
        let is_left = |backup: &BaseBackup| !expired.contains(&backup.label);
        let clusters = archive.clusters.into_iter().map(|cluster| Cluster { backups: cluster.backups.into_iter().filter(is_left).collect(), ..cluster });
        let left = Archive { clusters: clusters.collect(), writer: archive.writer };
        let remaining = left.clusters.iter().flat_map(|cluster| &cluster.backups).map(|backup| backup.label.clone()).collect();
        Self { former_store: former_store.cloned(), instance: instance.clone(), is_removed, expired, remaining, recoverable_since: recoverable_since(&left) }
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

    fn report(self, now: Timestamp) -> Result<ServerArchive, Failure> {
        match &self.archive {
            Ok(archive) => {
                let problems = self.findings(archive, now).iter().map(Finding::to_string).collect();
                Ok(ServerArchive { instance: self.instance, intervals: archive.intervals().map(RecoverableInterval::from).collect(), problems })
            }
            Err(failure) => Err(Failure { subject: subject(self.instance.as_ref()), reason: std::error::Report::new(failure).to_string() }),
        }
    }
}

// --- [EXPIRY]

pub(super) struct Expiry {
    docker: Docker,
    leases: zirbana_backup::Repository,
    servers: BTreeMap<Name, Archiving>,
    served: BTreeSet<Name>,
    former_store: Option<Withheld<Store>>,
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

pub(crate) async fn servers(backend: &Name, named: &Environment, instances: &[Instance<impl ServicePlacement>], accounts: &Accounts) -> Result<BTreeMap<Name, Archiving>, DeploymentError> {
    let mut archived = archived(instances).map(Instance::name).peekable();
    match declared(named).filter(|_| archived.peek().is_some()) {
        Some((store, continuous)) => {
            let archiving = settings((backend, named.id.name()), (store, store.credential_scope(), continuous), accounts).await?;
            archived.map(|instance| Ok((instance.clone(), archiving(instance)?))).collect()
        }
        None => Ok(BTreeMap::new()),
    }
}

pub(crate) async fn admitted(backend: &Name, named: &Environment, instances: &[Instance<impl ServicePlacement>], accounts: &Accounts) -> Result<BTreeMap<Name, Archiving>, DeploymentError> {
    let servers = servers(backend, named, instances, accounts).await?;
    let deletion = named.backup.as_ref().and_then(|backup| backup.deletion.as_ref()).filter(|_| !servers.is_empty());
    if let Some((deletion, (store, continuous))) = deletion.zip(declared(named)) {
        let admitting = settings((backend, named.id.name()), (store, Some(&deletion.credential), continuous), accounts).await;
        admitting.map(drop).map_err(|failure| failure.during("read the login that expires continuous archives"))?;
    }
    Ok(servers)
}

async fn settings(
    (backend, environment): (&Name, &Name),
    (store, credential, Continuous { keep, recovery_point_objective, base_backups: backups::BaseBackups { every, full } }): (&Store, Option<&VariableName>, &Continuous),
    accounts: &Accounts,
) -> Result<impl Fn(&Name) -> Result<Archiving, DeploymentError> + use<>, DeploymentError> {
    let path = format!("{backend}/{environment}/{}", ArchiveFolder::Continuous);
    let repository = Repository { store: accounts.pgbackrest_store(store, credential).await?, path, authority: None, passphrase: None };
    let policy = Policy { objective: (*recovery_point_objective).into(), every: quantities::Duration::from(*every).into(), full: (*full).into(), keep: quantities::Duration::from(*keep).into() };
    Ok(move |instance: &Name| Ok::<_, DeploymentError>(Archiving { stanza: Stanza::try_from(instance.to_string())?, repository: repository.clone(), policy, .. }))
}

fn declared(named: &Environment) -> Option<(&Store, &Continuous)> { named.backup.as_ref().and_then(|backup| Some((&backup.store, backup.continuous.as_ref()?))) }

pub(crate) fn archived<P: ServicePlacement>(instances: &[Instance<P>]) -> impl Iterator<Item = &Instance<P>> {
    instances.iter().filter(|instance| instance.hosting.engine() == Some(ServiceEngine::Postgres))
}

pub(crate) async fn prepare<'served>(operator: &Operator<'_>, named: &Environment, servers: impl IntoIterator<Item = (ServiceTarget<'served>, &'served Archiving)>) -> Result<(), DeploymentError> {
    let servers = servers.into_iter().collect::<Vec<_>>();
    let Some(store) = named.backup.as_ref().map(|backup| &backup.store).filter(|_| !servers.is_empty()) else { return Ok(()) };
    let leases = repository_as(&operator.document.backend, named.id.name(), ArchiveFolder::Continuous, store, store.credential_scope(), &operator.accounts).await?;
    let preparing = servers.into_iter().map(async |(target, Archiving { stanza, .. })| {
        let creating = async |turn: Turn| Ok::<_, DeploymentError>(target.postgres()?.prepare_archive(&turn).await?);
        let prepared = in_turn(&leases, stanza, Duration::ZERO, creating).await;
        prepared.err().map(|failure| failure.during("prepare its archive").at(target.stored.instance.address(target.stored.name)))
    });
    DeploymentError::all(join_all(preparing).await.into_iter().flatten())
}

// --- [BASE_BACKUPS]

pub(crate) fn service(operator: &Operator<'_>, named: &Environment, instances: &[Instance], machine: &Id<{ Kind::Machine }>, state: &Snapshot) -> Result<Option<Service>, DeploymentError> {
    let member = |instance: &Name| state.services.member(instance, Some(machine.name()));
    let is_started = |instance: &&Name| member(instance).is_ok_and(|server| server.instance.cluster().is_some_and(|cluster| cluster.system.is_some()));
    let archived = archived(instances).map(Instance::name).filter(is_started).collect::<Vec<_>>();
    let Some((store, continuous)) = declared(named).filter(|_| !archived.is_empty()) else { return Ok(None) };
    let duty = BaseBackups {
        backend: operator.document.backend.clone(),
        environment: named.id.name().clone(),
        store: store.clone(),
        continuous: *continuous,
        record: schedule::servers(archived, member)?,
        credentials: Secret::from(store).supplied(&operator.accounts.credentials),
    };
    let every = continuous.base_backups.every;
    let schedule = Schedule { timing: Timing::Interval(every.0.min(REVIEWED_EVERY)), within: quantities::Duration::from(every).into() };
    let unit = duty.unit(unit_place(&operator.project, HostDuty::BaseBackup), &engine_path(EngineHome::System))?;
    Ok(Some(Service { trigger: Trigger::Schedule { schedule, .. }, after: [DOCKER.to_owned()].into(), stop: Stop { signal: None, within: Duration::from_secs(90) }, ..unit }))
}

async fn back_up(run: &Run, docker: &Docker, target: ServiceTarget<'_>, leases: &zirbana_backup::Repository, archiving: &Archiving) -> Result<Option<BaseBackup>, DeploymentError> {
    let server = target.postgres()?;
    let copying = async |turn: Turn| {
        let taking = run.bounded(async || Ok::<_, DeploymentError>(server.back_up(archiving, &turn, None).await?));
        run.settling(taking, docker.finished()).await
    };
    let taken = run.settling(in_turn(leases, &archiving.stanza, Terms { .. }.term, copying), docker.finished()).await?;
    Ok(taken.flatten())
}

// --- [EXAMINATION]

pub(super) async fn listed(run: &Run, operator: &Operator<'_>, named: &Environment, selects: impl Fn(&Name) -> bool) -> Result<(Vec<ServerArchive>, Vec<Failure>), DeploymentError> {
    Ok(examined(run, operator, named, selects).await?.into_iter().map(|examined| examined.report(Timestamp::now())).partition_result())
}

pub(super) async fn examined(run: &Run, operator: &Operator<'_>, named: &Environment, selects: impl Fn(&Name) -> bool) -> Result<Vec<Examined>, DeploymentError> {
    if declared(named).is_none() {
        return Ok(Vec::new());
    }
    let (state, reviews) = run
        .bounded(async || {
            let records = operator.store().await?.environment(named.id.name()).child(REVIEWS);
            Ok::<_, DeploymentError>((operator.state().await?, records.read::<String, ArchiveReview>(&zirbana_state::Scope::everything()).await?))
        })
        .await?;
    examine(run, operator, named, &state, selects, |instance| reviews.get(&instance.to_string())).await
}

pub(crate) async fn examine<'review>(
    run: &Run,
    operator: &Operator<'_>,
    named: &Environment,
    state: &Snapshot,
    selects: impl Fn(&Name) -> bool,
    known: impl Fn(&Name) -> Option<&'review ArchiveReview>,
) -> Result<Vec<Examined>, DeploymentError> {
    let instances = placement(operator.document, named, &state.native())?.resources.instances;
    let servers = run.bounded(async || servers(&operator.document.backend, named, &instances, &operator.accounts).await).await?;
    let is_expiring = named.backup.as_ref().is_some_and(|backup| backup.deletion.is_some());
    let examining = servers.into_iter().filter(|(instance, _)| selects(instance)).map(async |(instance, archiving)| {
        let unread = Archive::default();
        let archive = read(run, operator, state, (&instance, &archiving), known(&instance).map_or(&unread, |review| &review.archive)).await;
        Examined { instance, archive, policy: archiving.policy, is_expiring }
    });
    Ok(stream::iter(examining).buffered(run.parallel.get()).collect().await)
}

async fn read(run: &Run, operator: &Operator<'_>, state: &Snapshot, (instance, archiving): (&Name, &Archiving), known: &Archive) -> Result<Archive, DeploymentError> {
    let serving = operator.serve(run, RecordSource::Plan(state), instance, async |target| Ok(target.postgres()?.archive(&archiving.stanza, known).await?));
    match serving.await {
        Ok(archive) => Ok(archive),
        Err(silent) => {
            let reading = run.bounded(async || {
                let (docker, image) = (operator.docker(None, state).await?, pinned(postgres_image(&Installation::default())));
                Ok::<_, DeploymentError>(ArchiveClient { docker: &docker, namespace: &NAMESPACE, image: &image, archiving, network_mode: Some("host") }.archive(known).await?)
            });
            reading.await.map_err(|unread| DeploymentError::Failed(nev![silent, unread.during("read it from this computer instead")]))
        }
    }
}

pub(super) fn recoverable_since(archive: &Archive) -> Option<Timestamp> { archive.intervals().map(|interval| *interval.instants.start()).min() }

// --- [EXPIRY]

impl Archives<'_> {
    pub(super) async fn expiry(&self, state: &Snapshot) -> Result<Option<Expiry>, DeploymentError> {
        let Self { operator, named, policy, .. } = self;
        let Some(continuous) = policy.continuous.as_ref() else { return Ok(None) };
        let instances = placement(operator.document, named, &state.native())?.resources.instances;
        let (served, former_store) = if self.is_former() { (BTreeSet::new(), Some(policy.store.clone().into())) } else { (archived(&instances).map(Instance::name).cloned().collect(), None) };
        let (leases, credential) = (self.deletion(ArchiveFolder::Continuous).await?, policy.deletion.as_ref().map(|deletion| &deletion.credential));
        let archived = ((&operator.document.backend, named.id.name()), (&policy.store, credential, continuous), &operator.accounts);
        Expiry::open((operator.docker(None, state).await?, leases), archived, served, former_store).await.map(Some)
    }

    pub(super) async fn is_unarchived(&self) -> Result<bool, DeploymentError> { Ok(self.expiry(&self.operator.state().await?).await?.is_none_or(|expiry| expiry.servers.is_empty())) }
}

impl Expiry {
    pub(super) async fn open(
        (docker, leases): (Docker, zirbana_backup::Repository),
        (place, store, accounts): ((&Name, &Name), (&Store, Option<&VariableName>, &Continuous), &Accounts),
        served: BTreeSet<Name>,
        former_store: Option<Withheld<Store>>,
    ) -> Result<Self, DeploymentError> {
        let listed = leases.list(Some(&subject(place.0.as_ref())), Versions::Current).await;
        if matches!(&listed, Err(RepositoryError::Storage(gone)) if gone.kind() == ErrorKind::NotFound) {
            return Ok(Self { docker, leases, servers: BTreeMap::new(), served, former_store });
        }
        let (archiving, image) = (settings(place, store, accounts).await?, pinned(postgres_image(&Installation::default())));
        let stanzas = ArchiveClient { docker: &docker, namespace: &NAMESPACE, image: &image, archiving: &archiving(place.0)?, network_mode: Some("host") }.stanzas().await?;
        let servers = stanzas.iter().filter_map(|stanza| stanza.to_string().parse::<Name>().ok()).map(|instance| Ok((instance.clone(), archiving(&instance)?)));
        let servers = servers.collect::<Result<_, DeploymentError>>()?;
        Ok(Self { docker, leases, servers, served, former_store })
    }

    pub(super) async fn preview(&self, run: &Run) -> Vec<Result<PrunedServer, DeploymentError>> { self.each(async |instance, client| self.due(run, instance, client).await).await }

    pub(super) async fn expire(&self, run: &Run, admit: &impl AsyncFn() -> Result<(), DeploymentError>) -> Vec<Result<PrunedServer, DeploymentError>> {
        let expiring = async |instance: &Name, client: ArchiveClient<'_>| {
            self.clear_turns(run, client.archiving, admit).await;
            let due = self.due(run, instance, client).await?;
            if due.expired.is_empty() {
                return Ok(due);
            }
            run.bounded(admit).await?;
            let expiring = async |turn: Turn| {
                let deleting = async || {
                    if due.is_removed {
                        return Ok::<_, DeploymentError>(client.remove(&turn).await.map(|()| due.expired.clone())?);
                    }
                    Ok(client.expire(&turn).await?.into_iter().map(|backup| backup.label).collect())
                };
                run.bounded(deleting).await
            };
            let expired = run.settling(in_turn(&self.leases, &client.archiving.stanza, Terms { .. }.term, expiring), self.docker.finished()).await?;
            let expired = expired.ok_or_else(|| refused(instance, "has its archive changed by a base backup or a recovery. The next run expires what is due"))?;
            Ok::<_, DeploymentError>(PrunedServer { expired, ..due })
        };
        self.each(expiring).await
    }

    async fn due(&self, run: &Run, instance: &Name, client: ArchiveClient<'_>) -> Result<PrunedServer, DeploymentError> {
        let archive = run.bounded(async || Ok::<_, DeploymentError>(client.archive(&Archive::default()).await?)).await?;
        Ok(PrunedServer::of((self.former_store.as_ref(), instance, self.served.contains(instance)), archive, &client.archiving.policy))
    }

    async fn clear_turns(&self, run: &Run, Archiving { stanza, policy, .. }: &Archiving, admit: &impl AsyncFn() -> Result<(), DeploymentError>) {
        let (subjects, policy) = ([subject(&stanza.to_string())], zirbana_backup::Policy { keep: policy.keep, idle: policy.every });
        let (admit, has_ended) = (async || run.bounded(admit).await.is_ok(), async |_: Uuid| false);
        let failures = self.leases.prune(&subjects, policy, &admit, &has_ended).filter_map(async |(_, cleared)| cleared.err()).collect::<Vec<_>>().await;
        failures.into_iter().for_each(|failure| tracing::warn!(error = %std::error::Report::new(failure), %stanza, "could not clear the entries of ended turns, which the next prune tries again"));
    }

    async fn each(&self, work: impl AsyncFn(&Name, ArchiveClient<'_>) -> Result<PrunedServer, DeploymentError>) -> Vec<Result<PrunedServer, DeploymentError>> {
        let image = pinned(postgres_image(&Installation::default()));
        let pruning = stream::iter(&self.servers).then(async |(instance, archiving)| {
            let client = ArchiveClient { docker: &self.docker, namespace: &NAMESPACE, image: &image, archiving, network_mode: Some("host") };
            work(instance, client).await.map_err(|failure| failure.during(format!("expire base backups of {instance}")))
        });
        pruning.collect().await
    }
}

// --- [RECOVERY]

pub(super) async fn recovery(run: &Run, operator: &Operator<'_>, named: &Environment, state: &Snapshot, instance: &Name, target: Target) -> Result<(Archiving, Recovery), DeploymentError> {
    let archiving = archiving(run, operator, named, instance).await?;
    let archive = read(run, operator, state, (instance, &archiving), &Archive::default()).await?;
    let unarchived = match (target, archive.writer) {
        (Target::Instant { at, .. }, Some(Writer { archived_through: Some(through), .. })) if through < at && at <= Timestamp::now() => Some(at),
        _ => None,
    };
    let archive = match unarchived {
        Some(at) => {
            operator.serve(run, RecordSource::Plan(state), instance, async |server| Ok(server.postgres()?.archive_through(at, ARCHIVED_WITHIN).await?)).await?;
            read(run, operator, state, (instance, &archiving), &archive).await?
        }
        None => archive,
    };
    let recovery = target.resolve(&archive).map_err(|unreached| refused(instance, format_args!("cannot return there, as {unreached}")))?;
    Ok((archiving, recovery))
}

pub(super) async fn newest(
    run: &Run,
    operator: &Operator<'_>,
    named: &Environment,
    state: &Snapshot,
    selects: impl Fn(&Name) -> bool,
) -> Result<BTreeMap<Name, (Recovery, Timestamp)>, DeploymentError> {
    let recovering = examine(run, operator, named, state, selects, |_| None).await?.into_iter().map(|Examined { instance, archive, .. }| {
        let archive = archive.map_err(|failure| failure.during(format!("read the continuous archive of {instance}")))?;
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

pub(super) async fn stage(run: &Run, operator: &Operator<'_>, named: &Environment, (server, restoration): (ServiceTarget<'_>, &Restoration), recovery: &Recovery) -> Result<(), DeploymentError> {
    let instance: &Name = server.stored.name;
    let (archiving, postgres) = (archiving(run, operator, named, instance).await?, server.postgres()?);
    let staging = async |recovery: &Recovery| Ok::<_, DeploymentError>(Box::pin(restoration.stage_recovered(&postgres, &archiving, recovery, None)).await.map(drop)?);
    let staging = async |_: Turn| following(&postgres, &archiving, recovery, staging).await;
    run.settling(taking_turns(operator, named, instance, staging), server.docker.finished()).await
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

pub(super) async fn rehearse(
    run: &Run,
    operator: &Operator<'_>,
    named: &Environment,
    (server, database): (ServiceTarget<'_>, Option<&str>),
    (archiving, recovery): (&Archiving, &Recovery),
) -> Result<RecoveryEnd, DeploymentError> {
    const DATABASES: &str = "SELECT to_jsonb(datname::text) FROM pg_database WHERE datallowconn ORDER BY datname";
    let postgres = server.postgres()?;
    let checking = async |isolated: IsolatedServer<'_>, end: RecoveryEnd| -> Result<RecoveryEnd, PostgresError> {
        let databases = match database {
            Some(database) => vec![database.to_owned()],
            None => isolated.read::<String>(ADMINISTRATOR, DATABASES).await?,
        };
        for database in &databases {
            isolated.verify(database).await?;
        }
        Ok(end)
    };
    let rehearsing = async |_: Turn| run.bounded(async || Ok::<_, DeploymentError>(Box::pin(postgres.container().with_recovered(archiving, recovery, database, checking)).await?)).await;
    run.settling(taking_turns(operator, named, server.stored.name, rehearsing), server.docker.finished()).await
}

async fn archiving(run: &Run, operator: &Operator<'_>, named: &Environment, instance: &Name) -> Result<Archiving, DeploymentError> {
    let (store, continuous) = required(named, instance)?;
    let archived = (store, store.credential_scope(), continuous);
    run.bounded(async || settings((&operator.document.backend, named.id.name()), archived, &operator.accounts).await?(instance)).await
}

fn required<'named>(named: &'named Environment, instance: &Name) -> Result<(&'named Store, &'named Continuous), DeploymentError> {
    declared(named).ok_or_else(|| refused(instance, "has no continuous archive to return from. State `continuous` in `backups(…)` and run `apply`, which begins one"))
}

pub(super) async fn taking_turns<T, Work: Future<Output = Result<T, DeploymentError>>>(
    operator: &Operator<'_>,
    named: &Environment,
    instance: &Name,
    work: impl FnOnce(Turn) -> Work,
) -> Result<T, DeploymentError> {
    let (store, _) = required(named, instance)?;
    let leases = repository_as(&operator.document.backend, named.id.name(), ArchiveFolder::Continuous, store, store.credential_scope(), &operator.accounts).await?;
    let done = in_turn(&leases, &Stanza::try_from(instance.to_string())?, Terms { .. }.term, work).await?;
    let occupied = || DeploymentError::reported(FailureClass::Retry, format!("{instance} has its archive changed by another base backup, expiry or recovery. Repeat this once that ended"));
    done.ok_or_else(occupied)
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
