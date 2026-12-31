use core::fmt;
use core::time::Duration;
use std::error::Report;
use std::sync::{Arc, OnceLock};

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;
use tokio::fs::File;
use tokio::io::AsyncWriteExt;
use zirbana::reference::{Address, Origin, Segment};
use zirbana_accounts::{Condition, Owner, ProviderError, Supplier};
use zirbana_costs::Gap;
use zirbana_managed_databases::copies::{CopyOrder, Cutoff};
use zirbana_managed_databases::servers::{Copying, Point, Server};
use zirbana_managed_databases::{Administrator, DatabaseService};
use zirbana_postgres::connection::Connection;
use zirbana_postgres::docker;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::{Action, Change};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::Next;
use zirbana_state::{Scope, StateFailure};

use super::data::{Captured, Contents};
use super::sources::{ArchiveSource, Archiver};
use super::{CreatedArchives, refused};
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::changes::execution::Executor;
use crate::host::progress::Progress;
use crate::operator::{Claimed, Context, Operator};
use crate::services::Administration;
use crate::services::hosted::HostedClient;
use crate::state::Snapshot;
use crate::state::work::continuity::Data;
use crate::state::work::servers::{CopyStage, HostedServer, ServerCopy};
use crate::state::work::{Infrastructure, Supplied};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const LONGEST: Duration = Duration::from_hours(24);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORT]

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RemovedCopy {
    pub server: Address,
    pub source: String,
    pub copy: String,
    pub copying: Copying,
    pub data: Cutoff,
}

impl fmt::Display for RemovedCopy {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { server, source, copy, copying, data: Cutoff { earliest, latest } } = self;
        write!(out, "{server} was sanitized on {copy}, a copy of {source} with its data from between {earliest} and {latest}. The copy is removed")?;
        copying.recoverable.iter().try_for_each(|window| write!(out, ", and its supplier can bring it back for {window:#}"))
    }
}

// --- [COPIES]

pub(super) struct CopiedServer<'run> {
    pub(super) order: &'run ServerCopy,
    pub(super) client: HostedClient<'run>,
    pub(super) administrator: Administrator,
    cutoff: Cutoff,
}

pub(super) struct Copier<'run> {
    pub(super) claimed: Claimed<'run, Context<'run>>,
    pub(super) accounts: Accounts,
}

impl<'run> Copier<'run> {
    pub(super) fn new(claimed: &Claimed<'run>) -> Self { Self { claimed: claimed.context(), accounts: claimed.accounts.clone() } }

    pub(super) async fn copy<T: Send + Sync>(
        &self,
        address: &Address,
        order: ServerCopy,
        work: impl AsyncFn(&CopiedServer<'_>, &Step<'_, Infrastructure, DeploymentError>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let (state, made) = (self.claimed.state(), OnceLock::new());
        let copying = if order.archives.is_empty() {
            state.change(address.clone(), Action::Run, order.into())
        } else {
            let source = address.parent().filter(|source| state.record(source).is_some());
            Change { references: source.into_iter().collect(), ..state.change(address.clone(), Action::Create, order.into()) }
        };
        let using = async |copied: &CopiedServer<'_>, step: &Step<'_, Infrastructure, DeploymentError>| {
            drop(made.set(work(copied, step).await?));
            Ok::<_, DeploymentError>(())
        };
        let copied = self.perform(copying, using).await;
        self.forget(address, copied).await?;
        made.into_inner().ok_or_else(|| refused(address, "recorded no copy"))
    }

    pub(super) async fn settle(&self, address: &Address) -> Result<(), DeploymentError> {
        let open = || self.claimed.state().record(address)?.open().filter(|open| open.work_of::<ServerCopy>().is_some()).cloned();
        let Some(request) = open() else { return Ok(()) };
        let reason = "the command that ordered it ended before it was through with it".to_owned();
        let withdrawing = self.claimed.claim.record(address, |record| record.withdraw(reason, CopyStage::undo::<DeploymentError>));
        withdrawing.await?.map_err(|fault| refused(address, format_args!("cannot be removed, as {fault}")))?;
        let removing = open().map(async |_| self.perform(request.resumed(address.clone()), async |_, _| Err(refused(address, "was copied by a command that has ended"))).await);
        let removed = OptionFuture::from(removing).await.unwrap_or(Ok(()));
        self.forget(address, if open().is_some() { removed } else { Ok(()) }).await
    }

    pub(super) async fn forget(&self, address: &Address, ended: Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let forgetting = self.claimed.claim.update(|state| {
            state.forget_ended(address);
            Ok::<_, StateFailure>(())
        });
        DeploymentError::cleaned(ended, forgetting.await.map_err(DeploymentError::from))
    }

    async fn perform(
        &self,
        change: Change<Infrastructure>,
        work: impl AsyncFn(&CopiedServer<'_>, &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError>,
    ) -> Result<(), DeploymentError> {
        let executor = Executor { claimed: self.claimed, .. };
        executor.perform(Change { within: Some(LONGEST), ..change }, async |step| Box::pin(self.proceed(step, &work)).await).await.map(drop)
    }

    async fn proceed(
        &self,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
        work: &impl AsyncFn(&CopiedServer<'_>, &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError>,
    ) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (address, state) = (step.change.address.clone(), self.claimed.state());
        let order = step.request.work_of::<ServerCopy>().cloned().ok_or_else(|| refused(&address, "orders no copy"))?;
        let service: Arc<dyn DatabaseService> = self.accounts.database_account(&address, &order.offering).await?;
        let (servers, name): (&dyn Supplier<Server>, _) = (&*service, Owner::name(&order.resource, step.request.id));
        let performing = async |step: &mut Step<'_, Infrastructure, DeploymentError>, stage| match stage {
            CopyStage::Ordering => Ok(Next::Stage(CopyStage::Copying(step.create(servers, order.copy.request(&name)).await?.0))),
            CopyStage::Copying(server) => {
                let client = order.open(&self.claimed, Arc::clone(&service), &server).await?;
                let (client, administrator, cutoff) = Box::pin(client.complete_copy(&address, &order.copy, &state, step)).await?;
                work(&CopiedServer { order: &order, client, administrator, cutoff }, step).await?;
                Ok(if order.archives.is_empty() { Next::Stage(CopyStage::Removing { server: Some(server), failure: None }) } else { Next::Complete(Some(server)) })
            }
            CopyStage::Removing { server, failure } => {
                let left = match server {
                    Some(server) => vec![server],
                    None => step.abandoned(servers).await?.into_iter().map(|(server, _)| server).collect(),
                };
                for server in &left {
                    let found = step.bounded(servers.recorded(server)).await??;
                    if found.is_some_and(|found| found.condition != Condition::Leaving) {
                        let owner = server.owner.ok_or_else(|| refused(&address, format_args!("has a copy {} that nobody marked as ours", server.identity.id)))?;
                        step.bounded(order.copy.discard(servers, &name, owner, step.request.id, step.remaining()?)).await??;
                    }
                    step.remove(servers, server).await?;
                }
                Ok(failure.map_or(Next::Complete(None), |reason| Next::Undone { reason }))
            }
        };
        let server = step.proceed(CopyStage::Ordering, performing, CopyStage::undo).await?;
        Ok(server.map_or_default(|object| Outputs::of::<ServerCopy>(Supplied { object, origin: Origin::Create, details: () })))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(super) async fn sanitize_server_copy(&self, state: &Snapshot, databases: &[ArchiveSource], archiver: &Archiver) -> CreatedArchives {
        let Some(server) = databases.first().and_then(|database| database.data.server(state)) else { return CreatedArchives::default() };
        let (server, address, sanitized) = (&server, &server.operation(), OnceLock::new());
        let copying = self.claimed(Scope::write([address]), format!("backup create {} --sanitized", self.name()), async |claimed| {
            let copier = Copier::new(claimed);
            copier.settle(address).await?;
            let state = &claimed.state();
            let preparing = self.run.bounded(async || {
                let docker = self.local_docker().await?;
                for image in databases.iter().filter_map(|database| database.image.as_ref()) {
                    docker.acquire(image, None).await?;
                }
                Ok::<_, DeploymentError>((docker, self.ordered_copy(state, server).await?))
            });
            let (docker, order) = preparing.await?;
            let sanitizing = async |CopiedServer { order: ServerCopy { copy: order, .. }, client, cutoff, .. }: &CopiedServer<'_>, step: &Step<'_, Infrastructure, DeploymentError>| {
                let archiving = async |server: Administration<'_>| {
                    let making = async |source: &ArchiveSource| {
                        let (Data::Database(database), Some(image)) = (&source.data, &source.image) else { return Err(refused(&source.data, "is no database at a supplier")) };
                        let copy = docker::ServerCopy { connection: Connection { database: &database.name, ..server.administrator }, captured: cutoff.earliest };
                        let file = NamedTempFile::new()?;
                        let mut output = File::from_std(file.reopen()?);
                        let (snapshot, prepared) = Box::pin(copy.sanitize(&docker, image, &source.preparation(), &mut output)).await?;
                        output.flush().await?;
                        let captured = Captured { at: snapshot.captured, contents: Contents::Postgres(snapshot), file };
                        Ok((archiver.save(&source.subject, &captured).await?, prepared.cleared))
                    };
                    drop(sanitized.set(Box::pin(archiver.each(self.run, databases, making)).await?));
                    Ok(())
                };
                Box::pin(client.administer(state, Some(step), archiving)).await?;
                Ok(RemovedCopy { server: server.clone(), source: order.source.identity.id.clone(), copy: client.reference.identity.id.clone(), copying: order.copying, data: *cutoff })
            };
            let copied = copier.copy(address, order, sanitizing).await;
            copied.map_err(|error| match claimed.state().record(address) {
                Some(_) => error.during(format!("delete the copy of {server}, which its supplier bills until the next `backup create --sanitized`, `backup prune --apply` or `destroy` deletes it")),
                None => error,
            })
        });
        let (copies, failures) = match (copying.await, sanitized.get()) {
            (Ok(copy), _) => (vec![copy], Vec::new()),
            (Err(failure), Some(_)) => (Vec::new(), vec![failure]),
            (Err(failure), None) => (Vec::new(), vec![failure.during(format!("archive {}", databases.iter().flat_map(|database| &database.owners).format(" and ")))]),
        };
        sanitized.into_inner().unwrap_or_default().beside(CreatedArchives { failures, copies, ..CreatedArchives::default() })
    }

    pub(crate) async fn settle_server_copies(&self) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        let left = state.unfinished_copies().filter(|address| matches!(address.segments(), [Segment::Operation, ..]));
        let settling = stream::iter(left).then(async |address| {
            let command = format!("remove the copy of {}", address.subject());
            self.claimed(Scope::write([&address]), command, async |claimed| Copier::new(claimed).settle(&address).await).await
        });
        DeploymentError::all(settling.collect::<Vec<_>>().await.into_iter().filter_map(Result::err))
    }

    async fn ordered_copy(&self, state: &Snapshot, server: &Address) -> Result<ServerCopy, DeploymentError> {
        let runtime = server.child(Segment::Runtime);
        let client = self.hosted_client(state, &runtime).await?;
        let HostedServer { instance, provider: offering, major, .. } = client.configuration.clone();
        let copy = limited(client.order_copy(&runtime, Point::Latest, state).await?, &*client.service, Some(Timestamp::now() + LONGEST))?;
        let price = match self.accounts.database_offer(&offering, Some(major), Timestamp::now()).await {
            Ok(offer) => offer.map_or_default(|offer| offer.estimate),
            Err(unread) => Gap::Unread(Report::new(unread).to_string()).into(),
        };
        self.run.progressed(Progress::ServerCopy { address: server.clone(), source: copy.source.identity.id.clone(), copying: copy.copying, price: price.to_string() });
        Ok(ServerCopy { resource: "copy".to_owned(), instance, offering, major, copy, .. })
    }
}

pub(super) fn limited(order: CopyOrder, service: &dyn DatabaseService, expires: Option<Timestamp>) -> Result<CopyOrder, ProviderError> {
    let longest = order.copying.lifetime.map(|longest| Timestamp::now() + longest);
    match expires.into_iter().chain(longest).min() {
        Some(until) => order.temporary(service, until),
        None => Ok(order),
    }
}
