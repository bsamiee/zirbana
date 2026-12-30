use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::{fs, io};

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use tokio::fs::File;
use uuid::Uuid;
use zirbana::reference::{Address, Segment};
use zirbana_jobs::postgres::schema::{Discarded, History, Schema};
use zirbana_postgres::docker::{Installed, Preparation, Prepared, Restoration, RestoredCopy};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::{Action, Change};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::Next;
use zirbana_provisioning::record::Request;
use zirbana_valkey::Changes;

use super::data::{Captured, Opened, bucket_error};
use super::refused;
use crate::DeploymentError;
use crate::changes::change;
use crate::changes::execution::Executor;
use crate::host::Run;
use crate::operator::Operator;
use crate::services::{object_storage, valkey};
use crate::state::copies::PublishedCopy;
use crate::state::work::continuity::{Cleared, Load, LoadStage, Resource};
use crate::state::work::{self, Infrastructure};
use crate::state::{Claim, Snapshot, environment_scope};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORT]

impl Cleared {
    fn of(RestoredCopy { verified, prepared, .. }: &RestoredCopy) -> Result<Self, DeploymentError> {
        let Prepared { cleared, replies } = prepared.clone().unwrap_or_default();
        let jobs = replies.iter().map(serde_path_to_error::deserialize::<_, BTreeMap<String, Discarded>>).process_results(|queues| queues.flatten().collect())?;
        Ok(Self { database: cleared, excluded: verified.excluded.clone(), jobs })
    }
}

impl fmt::Display for Cleared {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.database.iter().try_for_each(|cleared| writeln!(out, "    {cleared}"))?;
        self.excluded.iter().try_for_each(|extension| writeln!(out, "    came without {extension}"))?;
        self.jobs.iter().try_for_each(|(queue, Discarded { jobs, dead_letters, messages, records })| {
            let counts = [(jobs, "jobs"), (dead_letters, "dead letters"), (messages, "unsent messages"), (records, "records")];
            let dropped = counts.iter().filter(|(count, _)| **count > 0).format_with(", ", |(count, kind), write| write(&format_args!("{count} {kind}")));
            writeln!(out, "    dropped {dropped} of {queue}")
        })
    }
}

// --- [LOADING]

struct Loading<'held> {
    run: &'held Run,
    operator: &'held Operator<'held>,
    claim: &'held Claim,
    captured: Option<&'held [Captured]>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENTRY]

pub(crate) async fn load(run: &Run, operator: &Operator<'_>, claim: &Claim, copies: Vec<(Resource, Captured)>, published: PublishedCopy) -> Result<PublishedCopy, DeploymentError> {
    settle(run, operator, claim).await?;
    let (resources, captured): (Vec<_>, Vec<_>) = copies.into_iter().unzip();
    let loading = Loading { run, operator, claim, captured: Some(&captured) };
    let databases = run.bounded(async || loading.databases(&resources).await).await?;
    let load = Load { id: Uuid::now_v7(), resources, databases, published };
    let address = Address::from(Segment::Backup).child(Segment::Order(load.id));
    let performed = loading.perform(change(&claim.state(), address.clone(), Action::Run, load.clone().into())).await;
    let state = claim.state();
    let ended = state.record(&address).and_then(|record| record.last()).filter(|request| request.outcome.is_some());
    match (performed, ended.and_then(|request| <Load as work::Resource>::receipt(request.receipt.as_ref()?))) {
        (Ok(_), Some(LoadStage::Forgetting { cleared, .. })) => Ok(load.published(cleared)),
        (Ok(_), _) => Err(refused(load.id, "recorded no published copy")),
        (Err(error), Some(LoadStage::Undoing { written, .. })) if !written.is_empty() =>
            Err(error.during(format!("load the copy. What it had begun to write is empty now: {}", load.owners(written).iter().format(", ")))),
        (Err(error), _) => Err(error),
    }
}

pub(crate) async fn settle(run: &Run, operator: &Operator<'_>, claim: &Claim) -> Result<(), DeploymentError> {
    let state = claim.state();
    let Some((address, request, _)) = unfinished(&state) else { return Ok(()) };
    let settled = Loading { run, operator, claim, captured: None }.perform(request.resumed(address.clone())).await;
    if unfinished(&claim.state()).is_some() { settled.map(drop) } else { Ok(()) }
}

pub(super) async fn go_on(run: &Run, operator: &Operator<'_>) -> Result<(), DeploymentError> {
    let state = run.bounded(async || operator.state().await).await?;
    if unfinished(&state).is_none() {
        return Ok(());
    }
    operator.claimed(run, environment_scope(), "finish an interrupted copy", async |claim| settle(run, operator, claim).await).await
}

fn unfinished(state: &Snapshot) -> Option<(&Address, &Request<Infrastructure>, &Load)> {
    state.records.iter().find_map(|(address, record)| {
        let request = record.open()?;
        Some((address, request, <Load as work::Resource>::work(&request.work)?))
    })
}

pub(crate) fn interrupted(state: &Snapshot) -> impl Iterator<Item = Address> { unfinished(state).into_iter().flat_map(|(.., load)| &load.resources).map(|resource| resource.owner.clone()) }

impl Loading<'_> {
    async fn perform(&self, load: Change<Infrastructure>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let Self { run, claim, .. } = *self;
        Executor { run, claim, .. }.perform(Change { within: None, ..load }, async |step| Box::pin(self.proceed(step)).await).await
    }

    async fn proceed(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let load = <Load as work::Resource>::work(&step.request.work).cloned().ok_or_else(|| refused(&step.change.address, "loads no copy"))?;
        step.proceed(LoadStage::Loading { written: BTreeSet::new() }, async |step, stage| self.advance(step, &load, stage).await, LoadStage::undo).await?;
        Ok(<Load as work::Resource>::complete((), ()))
    }

    // --- [STAGES]

    async fn advance(&self, step: &Step<'_, Infrastructure, DeploymentError>, load: &Load, stage: LoadStage) -> Result<Next<LoadStage, ()>, DeploymentError> {
        match stage {
            LoadStage::Loading { written } => {
                let captured = self.captured.ok_or_else(|| refused(load.id, "an interruption ended the copy before all of it was loaded"))?;
                match written.last() {
                    None => step.bounded(self.stage(load, captured)).await??,
                    Some(&index) => step.bounded(self.replace(load, captured, index)).await??,
                }
                let next = (0..load.resources.len()).find(|index| !load.databases.contains_key(index) && written.last().is_none_or(|last| index > last));
                Ok(Next::Stage(next.map_or(LoadStage::Exchanging, |index| LoadStage::Loading { written: written.into_iter().chain([index]).collect() })))
            }
            LoadStage::Exchanging => {
                let databases = step.bounded(self.exchange(load)).await??;
                let cleared = databases.iter().filter_map(|(&index, installed)| {
                    let cleared = Cleared::of(&installed.stage.copy).map(|cleared| Some((load.resources.get(index)?.owner.clone(), cleared)));
                    cleared.transpose()
                });
                let cleared = cleared.filter_ok(|(_, cleared)| *cleared != Cleared::default()).collect::<Result<_, _>>()?;
                Ok(Next::Stage(LoadStage::Forgetting { databases, cleared }))
            }
            LoadStage::Forgetting { databases, .. } => step.bounded(self.forget(load, &databases)).await?.map(Next::Complete),
            LoadStage::Undoing { written, reason } => step.bounded(self.discard(load, &written)).await?.map(|()| Next::Undone { reason }),
        }
    }

    async fn stage(&self, load: &Load, captured: &[Captured]) -> Result<(), DeploymentError> {
        let staging = stream::iter(planned(load)).then(async |(index, resource, restoration)| {
            let contents = captured.get(index).ok_or_else(|| refused(&resource.owner, "was captured with no contents"))?;
            let preparation = Preparation { omit: resource.omitted_tables(), statements: vec![Schema::default().fork_statement(History::Keep)], ..Preparation::default() };
            let staging = self.open(resource, async |opened| {
                let (Opened::Postgres { target, .. }, file) = (&opened, contents.file.reopen()?) else { return Err(refused(&opened, "holds no database")) };
                Ok(Box::pin(restoration.stage(&target.postgres()?, File::from_std(file), Some(&preparation))).await.map(drop)?)
            });
            staging.await
        });
        staging.try_collect().await
    }

    async fn replace(&self, load: &Load, captured: &[Captured], index: usize) -> Result<(), DeploymentError> {
        let (resource, contents) = load.resources.get(index).zip(captured.get(index)).ok_or_else(|| refused(load.id, "names data it does not hold"))?;
        self.open(resource, async |opened| opened.replace(&contents.file).await).await
    }

    async fn exchange(&self, load: &Load) -> Result<BTreeMap<usize, Restoration<Installed>>, DeploymentError> {
        let exchanging = stream::iter(planned(load)).then(async |(index, resource, restoration)| {
            let exchanging = self.open(resource, async |opened| {
                let Opened::Postgres { target, .. } = &opened else { return Err(refused(&opened, "holds no database")) };
                let server = target.postgres()?;
                let installed = restoration.staged(&server).await?.install(&server).await?;
                installed.reopen(&server).await?;
                Ok((index, installed))
            });
            exchanging.await
        });
        exchanging.try_collect().await
    }

    async fn forget(&self, load: &Load, databases: &BTreeMap<usize, Restoration<Installed>>) -> Result<(), DeploymentError> {
        let installed = databases.iter().filter_map(|(&index, installed)| Some((load.resources.get(index)?, installed)));
        let forgetting = stream::iter(installed).then(async |(resource, installed)| {
            let forgetting = self.open(resource, async |opened| {
                let Opened::Postgres { target, .. } = &opened else { return Err(refused(&opened, "holds no database")) };
                Ok(installed.forget(&target.postgres()?).await?)
            });
            forgetting.await
        });
        forgetting.try_collect().await
    }

    async fn discard(&self, load: &Load, written: &BTreeSet<usize>) -> Result<(), DeploymentError> {
        let undoing = stream::iter(planned(load)).then(async |(_, resource, restoration)| {
            let undoing = self.open(resource, async |opened| {
                let Opened::Postgres { target, .. } = &opened else { return Err(refused(&opened, "holds no database")) };
                Ok(restoration.undo(&target.postgres()?).await?)
            });
            Box::pin(undoing).await
        });
        let emptying = stream::iter(written.iter().filter_map(|&index| load.resources.get(index))).then(async |resource| Box::pin(self.open(resource, async |opened| opened.empty().await)).await);
        DeploymentError::all(undoing.chain(emptying).collect::<Vec<_>>().await.into_iter().filter_map(Result::err))
    }

    // --- [SERVERS]

    async fn databases(&self, resources: &[Resource]) -> Result<BTreeMap<usize, Restoration>, DeploymentError> {
        let planning = stream::iter(resources.iter().enumerate()).then(async |(index, resource)| {
            let planning = self.open(resource, async |opened| {
                let Opened::Postgres { target, name } = &opened else { return Ok(None) };
                Ok(Some((index, Restoration::of(&target.postgres()?, name).await?)))
            });
            planning.await
        });
        planning.try_filter_map(async |planned| Ok(planned)).try_collect().await
    }

    async fn open<T>(&self, resource: &Resource, work: impl AsyncFnOnce(Opened<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let Self { run, operator, claim, .. } = self;
        let state = claim.state();
        let working = async {
            let docker = claim.fenced(resource.data.docker(operator, &state).await?);
            claim.admit().await?;
            work(resource.data.open((&docker, &operator.project, operator.home()), &state, run.parallel).await?).await
        };
        working.await.map_err(|error: DeploymentError| error.at(resource.owner.clone()))
    }
}

fn planned(load: &Load) -> impl Iterator<Item = (usize, &Resource, &Restoration)> { load.databases.iter().filter_map(|(&index, restoration)| Some((index, load.resources.get(index)?, restoration))) }

// --- [RESOURCES]

impl Opened<'_> {
    async fn replace(self, file: &tempfile::NamedTempFile) -> Result<(), DeploymentError> {
        match self {
            Self::Postgres { .. } | Self::KeyValue { .. } => Err(refused(self, "a copy loads it another way")),
            Self::Keys { target, namespace } => {
                let mut input = File::from_std(file.reopen()?);
                let importing = valkey::connected(target, async |server| {
                    server.reconcile(&Changes { erased_namespaces: [namespace].into(), .. }).await?;
                    Ok(server.import_keys(namespace, &mut input).await?)
                });
                importing.await.map(drop)
            }
            Self::Bucket { target, name } => {
                let writing = object_storage::connected(target, async |server| {
                    let store = server.storage();
                    let plan = store.stage_bucket(name, file.path(), target.bound).await.map_err(bucket_error)?;
                    store.install_bucket(file.path(), &plan, target.bound).await.map(drop).map_err(bucket_error)
                });
                writing.await
            }
            Self::Volume { docker, project, observed, subpath, .. } => Ok(docker.extract_volume(project, &observed, subpath.as_deref(), file.reopen()?).await?),
            Self::Claim(_) => Err(refused(self, "no copy fills a claim in a cluster yet")),
        }
    }

    async fn empty(self) -> Result<(), DeploymentError> {
        match self {
            Self::Postgres { .. } | Self::KeyValue { .. } | Self::Claim(_) => Ok(()),
            Self::Keys { target, namespace } => valkey::change(target, &Changes { erased_namespaces: [namespace].into(), .. }).await,
            Self::Bucket { target, name } => object_storage::connected(target, async |server| Ok(server.storage().empty(name).await?)).await,
            Self::Volume { docker, project, observed, subpath, .. } => Ok(docker.extract_volume(project, &observed, subpath.as_deref(), empty_archive()?).await?),
        }
    }
}

fn empty_archive() -> io::Result<fs::File> {
    const END: u64 = 1024;
    let archive = tempfile::tempfile()?;
    archive.set_len(END)?;
    Ok(archive)
}
