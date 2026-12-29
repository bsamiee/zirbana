use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::{fs, io};

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::fs::File;
use uuid::Uuid;
use zirbana::project::{Rename, Renames};
use zirbana::reference::{Address, Segment};
use zirbana_jobs::postgres::schema::{Discarded, History, Schema};
use zirbana_postgres::docker::{Cleared as ClearedDatabase, Identity, Preparation};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Request;
use zirbana_valkey::Changes;

use super::data::{Captured, Opened, Resource, bucket_error};
use super::refused;
use crate::DeploymentError;
use crate::host::Run;
use crate::operator::Operator;
use crate::services::{ServiceTarget, object_storage, valkey};
use crate::state::copies::{CopiedResource, PublishedCopy};
use crate::state::renames::rekey;
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORT]

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "ClearedCopy")]
pub struct Cleared {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub database: Vec<ClearedDatabase>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[schemars(with = "BTreeMap<String, BTreeMap<String, u64>>")]
    pub jobs: BTreeMap<String, Discarded>,
}

impl fmt::Display for Cleared {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.database.iter().try_for_each(|cleared| writeln!(out, "    {cleared}"))?;
        self.jobs.iter().try_for_each(|(queue, Discarded { jobs, dead_letters, messages, records })| {
            let counts = [(jobs, "jobs"), (dead_letters, "dead letters"), (messages, "unsent messages"), (records, "records")];
            let dropped = counts.iter().filter(|(count, _)| **count > 0).format_with(", ", |(count, kind), write| write(&format_args!("{count} {kind}")));
            writeln!(out, "    dropped {dropped} of {queue}")
        })
    }
}

// --- [PROGRESS]

#[derive(Serialize, Deserialize)]
pub(crate) struct Load {
    id: Uuid,
    resources: Vec<Resource>,
    published: PublishedCopy,
}

impl Load {
    pub(crate) fn renamed(self, renames: &Renames) -> Result<Self, zirbana_state::StateFailure> {
        let published = PublishedCopy { resources: rekey(self.published.resources, |owner| owner.renamed(renames))?, ..self.published };
        Ok(Self { resources: self.resources.into_iter().map(|resource| resource.renamed(renames)).collect(), published, ..self })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Stage {
    #[default]
    Loading,
    Exchanging,
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Progress {
    stage: Stage,
    databases: BTreeMap<usize, LoadedDatabase>,
    replaced: BTreeSet<usize>,
    cleared: BTreeMap<Address, Cleared>,
}

impl Progress {
    pub(crate) fn renamed(self, renames: &Renames) -> Result<Self, zirbana_state::StateFailure> { Ok(Self { cleared: rekey(self.cleared, |owner| owner.renamed(renames))?, ..self }) }
}

#[derive(Clone, Serialize, Deserialize)]
struct LoadedDatabase {
    system: u64,
    oid: u32,
    previous: u32,
    limit: i32,
    comment: Option<String>,
}

impl LoadedDatabase {
    const fn identity(&self) -> Identity { Identity { system: self.system, oid: self.oid } }
}

struct Loading<'held> {
    run: &'held Run,
    operator: &'held Operator<'held>,
    claim: &'held Claim,
    load: Load,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENTRY]

pub(crate) async fn load(run: &Run, operator: &Operator<'_>, claim: &Claim, copies: Vec<(Resource, Captured)>, published: PublishedCopy) -> Result<PublishedCopy, DeploymentError> {
    settle(run, operator, claim).await?;
    let (resources, captured): (Vec<_>, Vec<_>) = copies.into_iter().unzip();
    let loading = Loading { run, operator, claim, load: Load { id: Uuid::now_v7(), resources, published } };
    let mut progress = Progress::default();
    let (address, work, receipt) = (loading.address(), serde_json::to_value(&loading.load)?, serde_json::to_value(&progress)?);
    claim.record(&address, |record| record.intend(&address, Action::Run, work, receipt, None).map(drop)).await??;
    match run.bounded(async || loading.fill(&captured, &mut progress).await).await {
        Ok(()) => loading.publish(progress).await,
        Err(error) if matches!(error, DeploymentError::Ended { .. }) || error.is_superseded() => Err(error),
        Err(error) => {
            let undone = loading.undo(&progress, &error).await;
            DeploymentError::cleaned(Err(loading.lost(&progress, error)), undone)
        }
    }
}

pub(crate) async fn settle(run: &Run, operator: &Operator<'_>, claim: &Claim) -> Result<(), DeploymentError> {
    let state = claim.state();
    let Some(open) = unfinished(&state) else { return Ok(()) };
    let load = serde_path_to_error::deserialize(&open.work)?;
    let progress = serde_path_to_error::deserialize::<_, Progress>(open.receipt.as_ref().ok_or(DeploymentError::Unresolved("copy of data"))?)?;
    let loading = Loading { run, operator, claim, load };
    match progress.stage {
        Stage::Loading => loading.undo(&progress, &refused(loading.load.id, "an interruption ended the copy before all of it was loaded")).await,
        Stage::Exchanging => loading.publish(progress).await.map(drop),
    }
}

fn unfinished(state: &Snapshot) -> Option<&Request<Address>> {
    state.records.iter().find_map(|(address, record)| match address.segments() {
        [Segment::Backup, Segment::Order(_)] => record.open(),
        _ => None,
    })
}

pub(crate) fn interrupted(state: &Snapshot) -> Result<BTreeSet<Address>, DeploymentError> {
    let load = unfinished(state).map(|open| serde_path_to_error::deserialize::<_, Load>(&open.work)).transpose()?;
    Ok(load.into_iter().flat_map(|load| load.resources).map(|resource| resource.owner).collect())
}

pub(crate) fn start_schedules(state: &mut Snapshot, from: Timestamp) -> Result<(), DeploymentError> {
    state.start_schedules(from);
    let loads = state.records.iter_mut().filter(|(address, _)| matches!(address.segments(), [Segment::Backup, Segment::Order(_)]));
    let mut open = loads.filter_map(|(_, record)| record.latest.as_mut()).filter(|request| request.outcome.is_none());
    open.try_for_each(|request| {
        let load = serde_path_to_error::deserialize::<_, Load>(&request.work)?;
        let published = PublishedCopy { schedules: load.published.schedules.or(Some(from)), ..load.published };
        request.work = serde_json::to_value(Load { published, ..load })?;
        Ok(())
    })
}

impl Loading<'_> {
    fn address(&self) -> Address { Address::from(Segment::Backup).child(Segment::Order(self.load.id)) }

    fn candidate(&self, index: usize) -> String { format!("copy_{}_{index}", self.load.id.simple()) }

    fn former(&self, index: usize) -> String { format!("former_{}_{index}", self.load.id.simple()) }

    fn marker(&self, index: usize) -> String { format!("{} {index}", self.load.id) }

    async fn open<T>(&self, resource: &Resource, work: impl AsyncFnOnce(Opened<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let Self { run, operator, claim, .. } = self;
        let state = claim.state();
        let working = async {
            let docker = claim.fenced(resource.data.docker(operator, &state).await?);
            claim.admit().await?;
            work(resource.data.open(&docker, &operator.project, &state, run.parallel).await?).await
        };
        working.await.map_err(|error: DeploymentError| error.at(resource.owner.clone()))
    }

    async fn record(&self, progress: &Progress) -> Result<(), DeploymentError> {
        let (address, receipt) = (self.address(), serde_json::to_value(progress)?);
        let recording = self.claim.record(&address, |record| {
            record.latest.as_mut().filter(|request| request.outcome.is_none()).ok_or(DeploymentError::Unresolved("copy of data"))?.receipt = Some(receipt);
            Ok(())
        });
        recording.await?
    }

    // --- [LOADING]

    async fn fill(&self, captured: &[Captured], progress: &mut Progress) -> Result<(), DeploymentError> {
        for (index, (resource, captured)) in iter::zip(&self.load.resources, captured).enumerate() {
            let Some(database) = self.open(resource, async |opened| opened.awaited_database().await).await? else { continue };
            progress.databases.insert(index, database.clone());
            self.record(progress).await?;
            let cleared = self.open(resource, async |opened| match opened {
                Opened::Postgres { target, .. } => self.load_database(target, index, &database, (resource, captured)).await,
                Opened::KeyValue { .. } | Opened::Keys { .. } | Opened::Bucket { .. } | Opened::Volume { .. } => Ok(Cleared::default()),
            });
            let cleared = Some(cleared.await?).filter(|cleared| *cleared != Cleared::default());
            progress.cleared.extend(cleared.map(|cleared| (resource.owner.clone(), cleared)));
        }
        for (index, (resource, captured)) in iter::zip(&self.load.resources, captured).enumerate() {
            if !progress.databases.contains_key(&index) {
                progress.replaced.insert(index);
                self.record(progress).await?;
                self.open(resource, async |opened| opened.replace(&captured.file).await).await?;
            }
        }
        progress.stage = Stage::Exchanging;
        self.record(progress).await
    }

    async fn load_database(&self, target: ServiceTarget<'_>, index: usize, database: &LoadedDatabase, (resource, captured): (&Resource, &Captured)) -> Result<Cleared, DeploymentError> {
        let (server, candidate, marker, identity) = (target.postgres()?, self.candidate(index), self.marker(index), database.identity());
        Box::pin(server.stage_recovery(File::from_std(captured.file.reopen()?), &candidate, &marker, identity)).await?;
        let preparation = Preparation { omit: resource.omitted_tables(), statements: vec![Schema::default().fork_statement(History::Keep)], ..Preparation::default() };
        let prepared = server.prepare_recovery(&candidate, &marker, identity, &preparation).await?;
        let jobs = prepared.replies.into_iter().map(serde_path_to_error::deserialize::<_, BTreeMap<String, Discarded>>).process_results(|queues| queues.flatten().collect())?;
        Ok(Cleared { database: prepared.cleared, jobs })
    }

    // --- [PUBLICATION]

    async fn publish(self, mut progress: Progress) -> Result<PublishedCopy, DeploymentError> {
        self.run.bounded(async || self.exchange(&progress).await).await?;
        let address = self.address();
        let resources = self.load.published.resources.into_iter().map(|(owner, resource)| {
            let cleared = progress.cleared.remove(&owner);
            (owner, CopiedResource { cleared, ..resource })
        });
        let published = PublishedCopy { resources: resources.collect(), ..self.load.published };
        let publishing = self.claim.update(|state| {
            state.publish_copy(published.clone());
            state.records.entry(address).or_default().complete(Outputs::default());
            Ok::<_, DeploymentError>(())
        });
        publishing.await.map(|()| published)
    }

    async fn exchange(&self, progress: &Progress) -> Result<(), DeploymentError> {
        let loaded = progress.databases.iter().filter_map(|(&index, database)| Some((index, self.load.resources.get(index)?, database)));
        let exchanging = stream::iter(loaded).then(async |(index, resource, database)| {
            self.open(resource, async |opened| {
                let Opened::Postgres { target, name } = opened else { return Ok(()) };
                let (server, former) = (target.postgres()?, self.former(index));
                let (identity, previous) = (database.identity(), Identity { oid: database.previous, ..database.identity() });
                if server.database_copies(&[name]).await?.get(name).is_none_or(|copy| copy.identity != identity) {
                    Box::pin(server.replace((&self.candidate(index), database.oid), (name, previous), &former, database.comment.as_deref())).await?;
                }
                server.restore_connections(name, identity, database.limit).await?;
                Ok(server.discard_recovery(&former, previous).await?)
            })
            .await
        });
        exchanging.try_collect().await
    }

    // --- [CLEANUP]

    async fn undo(&self, progress: &Progress, error: &DeploymentError) -> Result<(), DeploymentError> {
        let discarding = stream::iter(self.load.resources.iter().enumerate()).then(async |(index, resource)| match progress.databases.get(&index) {
            Some(database) => {
                let discarding = self.open(resource, async |opened| match opened {
                    Opened::Postgres { target, .. } => Ok(target.postgres()?.discard_staged_recovery(&self.candidate(index), &self.marker(index), database.identity()).await?),
                    Opened::KeyValue { .. } | Opened::Keys { .. } | Opened::Bucket { .. } | Opened::Volume { .. } => Ok(()),
                });
                discarding.await
            }
            None if progress.replaced.contains(&index) => self.open(resource, async |opened| opened.empty().await).await,
            None => Ok(()),
        });
        DeploymentError::all(discarding.collect::<Vec<_>>().await.into_iter().filter_map(Result::err))?;
        let (address, reason, emptied) = (self.address(), error.to_string(), self.emptied(progress).cloned().collect());
        let recording = self.claim.update(|state: &mut Snapshot| {
            state.abandon_copy(&emptied);
            state.records.entry(address).or_default().reject(reason);
            Ok::<_, DeploymentError>(())
        });
        recording.await
    }

    fn emptied<'load>(&'load self, progress: &'load Progress) -> impl Iterator<Item = &'load Address> { progress.replaced.iter().filter_map(|&index| Some(&self.load.resources.get(index)?.owner)) }

    fn lost(&self, progress: &Progress, error: DeploymentError) -> DeploymentError {
        if progress.replaced.is_empty() { error } else { error.during(format!("load the copy. What it had begun to write is empty now: {}", self.emptied(progress).format(", "))) }
    }
}

// --- [RESOURCES]

impl Opened<'_> {
    async fn awaited_database(&self) -> Result<Option<LoadedDatabase>, DeploymentError> {
        let Self::Postgres { target, name } = self else { return Ok(None) };
        let server = target.postgres()?;
        let copies = server.database_copies(&[name]).await?;
        let current = copies.get(*name).ok_or_else(|| refused(name, "is not on its server yet. Start the servers before loading a copy"))?;
        let Identity { system, oid: previous } = current.identity;
        let Identity { oid, .. } = server.recovery_identity(system).await?;
        Ok(Some(LoadedDatabase { system, oid, previous, limit: current.limit, comment: current.comment.clone() }))
    }

    async fn replace(self, file: &tempfile::NamedTempFile) -> Result<(), DeploymentError> {
        match self {
            Self::Postgres { .. } | Self::KeyValue { .. } => Err(refused(self, "a copy loads it another way")),
            Self::Keys { target, namespace } => {
                let mut input = File::from_std(file.reopen()?);
                let importing = valkey::connected(target, async |server| {
                    server.reconcile(&Changes { erased_namespaces: vec![namespace], .. }).await?;
                    Ok(server.import_keys(namespace, &mut input).await?)
                });
                importing.await.map(drop)
            }
            Self::Bucket { target, name } => {
                let writing = object_storage::connected(target, async |server| {
                    let store = server.storage();
                    let plan = store.plan_bucket_restore(name, file.path(), target.bound).await.map_err(bucket_error)?;
                    store.restore_bucket(name, file.path(), &plan, target.bound).await.map(drop).map_err(bucket_error)
                });
                writing.await
            }
            Self::Volume { docker, project, observed, .. } => Ok(docker.extract_volume(project, &observed, file.reopen()?).await?),
        }
    }

    async fn empty(self) -> Result<(), DeploymentError> {
        match self {
            Self::Postgres { .. } | Self::KeyValue { .. } => Ok(()),
            Self::Keys { target, namespace } => valkey::change(target, &Changes { erased_namespaces: vec![namespace], .. }).await,
            Self::Bucket { target, name } => object_storage::connected(target, async |server| Ok(server.storage().empty(name).await?)).await,
            Self::Volume { docker, project, observed, .. } => Ok(docker.extract_volume(project, &observed, empty_archive()?).await?),
        }
    }
}

fn empty_archive() -> io::Result<fs::File> {
    const END: u64 = 1024;
    let archive = tempfile::tempfile()?;
    archive.set_len(END)?;
    Ok(archive)
}
