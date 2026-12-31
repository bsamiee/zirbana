use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::{fs, io};

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use tokio::fs::File;
use uuid::Uuid;
use zirbana::reference::{Address, Segment};
use zirbana_jobs::postgres::schema::{Discarded, History, Schema};
use zirbana_placement::services::{Hosting, Instance};
use zirbana_postgres::docker::{self, Preparation, Prepared, Restoration, RestoredCopy};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::{Action, Change};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::Next;
use zirbana_provisioning::record::{Record, Request};
use zirbana_valkey::Changes;

use super::data::{Captured, Opened, bucket_error};
use super::refused;
use crate::DeploymentError;
use crate::changes::execution::Executor;
use crate::operator::{Claimed, Context};
use crate::plan::Original;
use crate::services::{object_storage, valkey};
use crate::state::copies::{CopiedResource, DataCopy, PublishedCopy};
use crate::state::work::Infrastructure;
use crate::state::work::continuity::{Cleared, Load, LoadStage, Omission, Resource};
use crate::state::{Snapshot, environment_scope};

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
    claimed: Claimed<'held, Context<'held>>,
    captured: BTreeMap<Address, Captured>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENTRY]

impl Context<'_> {
    pub(super) async fn finish_copy(&self) -> Result<(), DeploymentError> {
        if unfinished(&self.state().await?).is_none() {
            return Ok(());
        }
        self.claimed(environment_scope(), "finish an interrupted copy", async |claimed| claimed.settle_copy().await).await
    }
}

impl Claimed<'_, Context<'_>> {
    pub(crate) async fn load_copy(&self, copies: Vec<(Resource, Captured)>, published: PublishedCopy) -> Result<PublishedCopy, DeploymentError> {
        self.settle_copy().await?;
        let planning = stream::iter(copies).then(async |(resource, captured)| {
            let planning = self.with_resource(&resource, async |opened| match &opened {
                Opened::Postgres { target, name } => Ok(Some(Restoration::of(&target.postgres()?, name).await?)),
                Opened::KeyValue { .. } | Opened::Keys { .. } | Opened::Bucket { .. } | Opened::Volume { .. } | Opened::Claim(_) => Ok(None),
            });
            let restoration = planning.await?;
            Ok::<_, DeploymentError>(((resource.owner.clone(), captured), Resource { restoration, ..resource }))
        });
        let (captured, resources) = self.run.bounded(async || planning.try_collect::<Vec<_>>().await).await?.into_iter().unzip();
        let (load, address) = (Load { resources, published }, Address::from(Segment::Backup).child(Segment::Order(Uuid::now_v7())));
        let performed = Loading { claimed: *self, captured }.perform(self.state().change(address.clone(), Action::Run, load.clone().into())).await;
        let state = self.state();
        let ended = state.record(&address).and_then(Record::last).filter(|request| request.outcome.is_some());
        match (performed, ended.and_then(|request| request.receipt_of::<Load>())) {
            (Ok(()), Some(LoadStage::Forgetting { cleared, .. })) => Ok(load.published(cleared)),
            (Ok(()), _) => Err(refused(address, "recorded no published copy")),
            (Err(error), Some(&LoadStage::Undoing { overwritten: overwritten @ 1.., .. })) => {
                let emptied = load.overwritten().take(overwritten).map(|resource| &resource.owner).format(", ").to_string();
                Err(error.during(format!("load the copy. What it had begun to write is empty now: {emptied}")))
            }
            (Err(error), _) => Err(error),
        }
    }

    pub(crate) async fn settle_copy(&self) -> Result<(), DeploymentError> {
        let state = self.state();
        let Some((address, request, _)) = unfinished(&state) else { return Ok(()) };
        let settled = Loading { claimed: *self, captured: BTreeMap::new() }.perform(request.resumed(address.clone())).await;
        if unfinished(&self.state()).is_some() { settled } else { Ok(()) }
    }

    async fn with_resource<T>(&self, resource: &Resource, work: impl AsyncFnOnce(Opened<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let state = self.state();
        let working = async {
            let docker = self.claim.fenced(resource.data.docker(self, &state).await?);
            self.claim.admit().await?;
            work(resource.data.open(&docker, self.home(), &state).await?).await
        };
        working.await.map_err(|error: DeploymentError| error.at(resource.owner.clone()))
    }

    async fn with_database<T>(&self, resource: &Resource, work: impl AsyncFnOnce(&docker::Instance<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let working = self.with_resource(resource, async |opened| match &opened {
            Opened::Postgres { target, .. } => work(&target.postgres()?).await,
            Opened::KeyValue { .. } | Opened::Keys { .. } | Opened::Bucket { .. } | Opened::Volume { .. } | Opened::Claim(_) => Err(refused(&opened, "holds no database")),
        });
        Box::pin(working).await
    }
}

fn unfinished(state: &Snapshot) -> Option<(&Address, &Request<Infrastructure>, &Load)> {
    state.records.iter().find_map(|(address, record)| {
        let request = record.open()?;
        Some((address, request, request.work_of::<Load>()?))
    })
}

pub(crate) fn interrupted(state: &Snapshot) -> impl Iterator<Item = Address> { unfinished(state).into_iter().flat_map(|(.., load)| &load.resources).map(|resource| resource.owner.clone()) }

impl Loading<'_> {
    async fn perform(&self, load: Change<Infrastructure>) -> Result<(), DeploymentError> {
        let performing = async |step: &mut Step<'_, Infrastructure, DeploymentError>| {
            let load = step.request.work_of::<Load>().cloned().ok_or_else(|| refused(&step.change.address, "loads no copy"))?;
            step.proceed(LoadStage::Loading { overwritten: 0 }, async |step, stage| step.bounded(self.advance(&load, stage)).await?, LoadStage::undo).await?;
            Ok(Outputs::of::<Load>(()))
        };
        let executor = Executor { claimed: self.claimed, .. };
        executor.perform(Change { within: None, ..load }, async |step| Box::pin(performing(step)).await).await.map(drop)
    }

    async fn advance(&self, load: &Load, stage: LoadStage) -> Result<Next<LoadStage, ()>, DeploymentError> {
        let (claimed, databases) = (&self.claimed, stream::iter(load.databases()));
        let contents = |resource: &Resource| {
            let captured = self.captured.get(&resource.owner).ok_or_else(|| refused(&resource.owner, "an interruption ended the copy before all of it was loaded"));
            captured.map(|captured| &captured.file)
        };
        match stage {
            LoadStage::Loading { overwritten } => {
                match overwritten.checked_sub(1).and_then(|last| load.overwritten().nth(last)) {
                    Some(resource) => {
                        let contents = contents(resource)?;
                        claimed.with_resource(resource, async |opened| opened.replace(contents).await).await?;
                    }
                    None => {
                        let staging = databases.then(async |(resource, restoration)| {
                            let preparation = Preparation {
                                omit: resource.omission.as_ref().map_or_default(Omission::tables),
                                statements: vec![Schema::default().fork_statement(History::Keep)],
                                ..Preparation::default()
                            };
                            let contents = File::from_std(contents(resource)?.reopen()?);
                            claimed.with_database(resource, async |server| Ok(Box::pin(restoration.stage(server, contents, Some(&preparation))).await.map(drop)?)).await
                        });
                        staging.try_collect::<()>().await?;
                    }
                }
                Ok(Next::Stage(load.overwritten().nth(overwritten).map_or(LoadStage::Exchanging, |_| LoadStage::Loading { overwritten: overwritten + 1 })))
            }
            LoadStage::Exchanging => {
                let exchanging = databases.then(async |(resource, restoration)| {
                    let exchanging = claimed.with_database(resource, async |server| {
                        let installed = restoration.staged(server).await?.install(server).await?;
                        installed.reopen(server).await?;
                        Ok(installed)
                    });
                    Ok::<_, DeploymentError>((resource.owner.clone(), exchanging.await?))
                });
                let databases = exchanging.try_collect::<BTreeMap<_, _>>().await?;
                let cleared = databases.iter().map(|(owner, installed)| Ok::<_, DeploymentError>((owner.clone(), Cleared::of(&installed.stage.copy)?)));
                let cleared = cleared.filter_ok(|(_, cleared)| *cleared != Cleared::default()).collect::<Result<_, _>>()?;
                Ok(Next::Stage(LoadStage::Forgetting { databases, cleared }))
            }
            LoadStage::Forgetting { databases: installed, .. } => {
                let forgetting = databases.then(async |(resource, _)| {
                    let installed = installed.get(&resource.owner).ok_or_else(|| refused(&resource.owner, "recorded no exchange"))?;
                    claimed.with_database(resource, async |server| Ok(installed.forget(server).await?)).await
                });
                forgetting.try_collect().await.map(Next::Complete)
            }
            LoadStage::Undoing { overwritten, reason } => {
                let undoing = databases.then(async |(resource, restoration)| claimed.with_database(resource, async |server| Ok(restoration.undo(server).await?)).await);
                let emptying = stream::iter(load.overwritten().take(overwritten)).then(async |resource| Box::pin(claimed.with_resource(resource, async |opened| opened.empty().await)).await);
                DeploymentError::all(undoing.chain(emptying).collect::<Vec<_>>().await.into_iter().filter_map(Result::err))?;
                Ok(Next::Undone { reason })
            }
        }
    }
}

// --- [PREVIEWS]

impl Claimed<'_> {
    pub(crate) async fn await_copy(&self, original: Option<Original<'_>>, copies: &BTreeMap<Address, CopiedResource>) -> Result<(), DeploymentError> {
        let switching = self.claim.update(|state| {
            if let (Some(DataCopy::Published(published)), Some(Original { schedules, .. })) = (&mut state.copy, original) {
                published.schedules = schedules.then(|| published.schedules.unwrap_or_else(Timestamp::now));
            }
            Ok::<_, DeploymentError>(())
        });
        switching.await?;
        self.context().await_data(copies.keys().cloned().collect()).await
    }

    pub(crate) async fn fill_preview(
        &self,
        original: Option<Original<'_>>,
        instances: &[Instance<Hosting>],
        step: &Step<'_, Infrastructure, DeploymentError>,
        create: impl AsyncFnOnce(&BTreeSet<Address>) -> Result<(), DeploymentError>,
    ) -> Result<(), DeploymentError> {
        self.context().settle_copy().await?;
        let awaited = self.state().awaited().clone();
        if awaited.is_empty() {
            return Ok(());
        }
        let original = original.ok_or(DeploymentError::Unresolved("environment whose data this preview starts from"))?;
        let branched = self.state().branched_copies().into_iter().filter(|(owner, _)| awaited.contains(owner)).collect::<BTreeMap<_, _>>();
        let loaded = awaited.into_iter().filter(|owner| !branched.contains_key(owner)).collect::<BTreeSet<_>>();
        step.admit().await?;
        let loading = (!loaded.is_empty()).then(async || {
            create(&loaded).await?;
            original.operator(self)?.download_sanitized(&loaded).await
        });
        let archives = OptionFuture::from(loading).await.transpose()?.unwrap_or_default();
        self.context().await_data(branched.keys().chain(archives.iter().map(|(owner, ..)| owner)).cloned().collect()).await?;
        let resources = archives.iter().map(|(owner, archive, Captured { at, .. })| (owner.clone(), original.copied(*archive, *at))).chain(branched).collect();
        let published = PublishedCopy { resources, schedules: original.schedules.then(Timestamp::now), expires: None };
        let mut declared = self.copied_resources(instances, []);
        let copied = archives.into_iter().filter_map(|(owner, _, captured)| Some((declared.remove(&owner)?, captured))).collect();
        step.admit().await?;
        Box::pin(self.context().load_copy(copied, published)).await.map(drop)
    }
}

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
                    let plan = store.stage_bucket(name, file.path(), target.docker.concurrency).await.map_err(bucket_error)?;
                    store.install_bucket(file.path(), &plan, target.docker.concurrency).await.map(drop).map_err(bucket_error)
                });
                writing.await
            }
            Self::Volume { docker, observed, subpath, .. } => Ok(docker.extract_volume(&observed, subpath.as_deref(), file.reopen()?).await?),
            Self::Claim(_) => Err(refused(self, "no copy fills a claim in a cluster yet")),
        }
    }

    async fn empty(self) -> Result<(), DeploymentError> {
        match self {
            Self::Postgres { .. } | Self::KeyValue { .. } | Self::Claim(_) => Ok(()),
            Self::Keys { target, namespace } => valkey::change(target, &Changes { erased_namespaces: [namespace].into(), .. }).await,
            Self::Bucket { target, name } => object_storage::connected(target, async |server| Ok(server.storage().empty(name).await?)).await,
            Self::Volume { docker, observed, subpath, .. } => Ok(docker.extract_volume(&observed, subpath.as_deref(), empty_archive()?).await?),
        }
    }
}

fn empty_archive() -> io::Result<fs::File> {
    const END: u64 = 1024;
    let archive = tempfile::tempfile()?;
    archive.set_len(END)?;
    Ok(archive)
}
