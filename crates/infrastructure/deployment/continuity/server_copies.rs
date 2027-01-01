use core::{ops::RangeInclusive, time::Duration};
use std::collections::BTreeSet;
use std::error::Report;
use std::sync::OnceLock;

use jiff::Timestamp;
use tempfile::NamedTempFile;
use tokio::fs::File;
use tokio::io::AsyncWriteExt;
use zirbana::reference::{Address, Origin, Segment};
use zirbana_accounts::Owner;
use zirbana_costs::Gap;
use zirbana_managed_databases::Access;
use zirbana_managed_databases::servers::{Copying, Point};
use zirbana_postgres::connection::Connection;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::{Action, Change};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::Next;
use zirbana_state::Scope;

use super::CreatedArchives;
use super::data::{Captured, Contents};
use super::sources::{ArchiveSource, Archiver};
use crate::DeploymentError;
use crate::changes::execution::Executor;
use crate::errors::failure::report;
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

#[report(derive_more::Display)]
#[display(
    "{server} was sanitized on {copy}, a copy of {source} with its data from between {} and {}. The copy is removed{}",
    data.start(),
    data.end(),
    copying.recoverable.map_or_default(|window| format!(", and its supplier can bring it back for {window:#}"))
)]
pub struct RemovedCopy {
    pub server: Address,
    pub source: String,
    pub copy: String,
    pub copying: Copying,
    #[schemars(with = "RangeInclusive<String>")]
    pub data: RangeInclusive<Timestamp>,
}

pub(super) struct CopiedServer<'run> {
    pub(super) order: &'run ServerCopy,
    pub(super) client: HostedClient<'run>,
    pub(super) administrator: Access,
    cutoff: RangeInclusive<Timestamp>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PROCEDURE]

impl Claimed<'_, Context<'_>> {
    pub(super) async fn copy_server<T: Send + Sync>(
        &self,
        address: &Address,
        order: ServerCopy,
        work: impl AsyncFn(&CopiedServer<'_>, &Step<'_, Infrastructure>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let state = self.state();
        let copying = if order.archives.is_empty() {
            state.change(address.clone(), Action::Run, order.into())
        } else {
            let source = address.parent().filter(|source| state.record(source).is_some());
            Change { references: source.into_iter().collect(), ..state.change(address.clone(), Action::Create, order.into()) }
        };
        let copied = self.perform_copy(copying, work).await;
        self.forget_copy(address, copied).await?.ok_or_else(|| DeploymentError::refused(address, "recorded no copy"))
    }

    pub(super) async fn settle_server_copy(&self, address: &Address) -> Result<(), DeploymentError> {
        let open = || self.state().open(address).filter(|open| open.work_of::<ServerCopy>().is_some()).cloned();
        let Some(request) = open() else { return Ok(()) };
        let reason = "the command that ordered it ended before it was through with it".to_owned();
        let withdrawing = self.claim.record(address, |record| record.withdraw::<CopyStage>(reason));
        withdrawing.await?.map_err(|fault| DeploymentError::refused(address, format_args!("cannot be removed, as {fault}")))?;
        let ended = async |_: &CopiedServer<'_>, _: &Step<'_, Infrastructure>| Err::<(), _>(DeploymentError::refused(address, "was copied by a command that has ended"));
        let removed = if open().is_some() { self.perform_copy(request.resumed(address.clone()), ended).await.map(drop) } else { Ok(()) };
        self.forget_copy(address, if open().is_some() { removed } else { Ok(()) }).await
    }

    pub(super) async fn forget_copy<T>(&self, address: &Address, ended: Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let forgetting = self.claim.update(|state| state.forget_ended(address));
        DeploymentError::cleaned(ended, forgetting.await.map_err(DeploymentError::from))
    }

    async fn perform_copy<T: Send + Sync>(
        &self,
        change: Change<Infrastructure>,
        work: impl AsyncFn(&CopiedServer<'_>, &Step<'_, Infrastructure>) -> Result<T, DeploymentError>,
    ) -> Result<Option<T>, DeploymentError> {
        let (executor, made) = (Executor { claimed: *self, .. }, OnceLock::new());
        executor.perform(Change { within: Some(LONGEST), ..change }, async |step| Box::pin(self.advance_copy(step, &work, &made)).await).await?;
        Ok(made.into_inner())
    }

    async fn advance_copy<T: Send + Sync>(
        &self,
        step: &mut Step<'_, Infrastructure>,
        work: &impl AsyncFn(&CopiedServer<'_>, &Step<'_, Infrastructure>) -> Result<T, DeploymentError>,
        made: &OnceLock<T>,
    ) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let state = self.state();
        let order = step.work::<ServerCopy>()?;
        let service = self.accounts.database_account(&order.server.provider).await?;
        let (servers, name) = (&**service, Owner::name(&order.server.resource, step.request.id));
        let performing = async |step: &mut Step<'_, Infrastructure>, stage| match stage {
            CopyStage::Ordering => Ok(Next::Stage(CopyStage::Copying(step.create(servers, order.copy.request(&name)).await?.0))),
            CopyStage::Copying(server) => {
                let (client, administrator, cutoff) = Box::pin(self.complete_copy(&state, order.server.clone(), &order.copy, &server, step)).await?;
                drop(made.set(work(&CopiedServer { order, client, administrator, cutoff }, step).await?));
                Ok(if order.archives.is_empty() { Next::Stage(CopyStage::Removing { server: Some(server), failure: None }) } else { Next::Complete(Some(server)) })
            }
            CopyStage::Removing { server, failure } => {
                let left = match server {
                    Some(server) => vec![server],
                    None => step.abandoned(servers).await?.into_iter().map(|(server, _)| server).collect(),
                };
                for server in &left {
                    step.bounded(order.copy.discard(servers, server, step.request.id, step.remaining()?)).await??;
                    step.remove(servers, server).await?;
                }
                Ok(failure.map_or(Next::Complete(None), |reason| Next::Undone { reason }))
            }
        };
        let server = step.proceed(CopyStage::Ordering, performing).await?;
        Ok(server.map_or_default(|object| Outputs::of::<ServerCopy>(Supplied { object, origin: Origin::Create, details: () })))
    }
}

// --- [ARCHIVES]

impl Operator<'_> {
    pub(crate) async fn settle_server_copies(&self) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        let left = state.unfinished_copies().filter(|address| matches!(address.segments(), [Segment::Operation, ..]));
        let settling = left.map(async |address| {
            let command = format!("remove the copy of {}", address.subject());
            Context::claimed(self, Scope::write([&address]), command, async |claimed| claimed.settle_server_copy(&address).await).await
        });
        DeploymentError::in_turn(settling).await
    }

    pub(super) async fn sanitize_server_copy(&self, state: &Snapshot, databases: &[ArchiveSource], archiver: &Archiver) -> Result<CreatedArchives, DeploymentError> {
        let Some(server) = databases.first().and_then(|database| database.data.server(state)) else { return Ok(CreatedArchives::default()) };
        let (server, address, sanitized) = (&server, &server.operation(), OnceLock::new());
        let copying = Context::claimed(self, Scope::write([address]), format!("backup create {} --sanitized", self.name()), async |claimed| {
            claimed.settle_server_copy(address).await?;
            let state = &claimed.state();
            let preparing = self.run.bounded(async || {
                let docker = self.local_docker().await?;
                for image in databases.iter().filter_map(|database| database.image.as_ref()) {
                    docker.acquire(image, None).await?;
                }
                Ok::<_, DeploymentError>((docker, self.ordered_copy(state, server).await?))
            });
            let (docker, order) = preparing.await?;
            let sanitizing = async |CopiedServer { order: ServerCopy { copy: order, .. }, client, cutoff, .. }: &CopiedServer<'_>, step: &Step<'_, Infrastructure>| {
                let archiving = async |server: Administration<'_>| {
                    let capturing = async |source: &ArchiveSource| {
                        let (Data::Database(database), Some(image)) = (&source.data, &source.image) else { return Err(DeploymentError::refused(&source.data, "is no database at a supplier")) };
                        let copy = Connection { database: &database.name, ..server.administrator };
                        let file = NamedTempFile::new()?;
                        let mut output = File::from_std(file.reopen()?);
                        let (snapshot, prepared) = Box::pin(copy.sanitize(&docker, image, *cutoff.start(), &source.preparation(), &mut output)).await?;
                        output.flush().await?;
                        Ok((Captured { at: snapshot.captured, contents: Contents::Postgres(snapshot), file }, prepared.cleared))
                    };
                    drop(sanitized.set(Box::pin(archiver.each(self.run, databases, capturing)).await?));
                    Ok(())
                };
                Box::pin(client.administer(Some(step), archiving)).await?;
                Ok(RemovedCopy { server: server.clone(), source: order.source.identity.id.clone(), copy: client.reference.identity.id.clone(), copying: order.copying, data: cutoff.clone() })
            };
            let copied = claimed.copy_server(address, order, sanitizing).await;
            copied.map_err(|error| match claimed.state().record(address) {
                Some(_) => error.during(format!("delete the copy of {server}, which its supplier bills until the next `backup create --sanitized`, `backup prune --apply` or `destroy` deletes it")),
                None => error,
            })
        });
        match (copying.await, sanitized.into_inner()) {
            (Ok(copy), made) => Ok(CreatedArchives { copies: vec![copy], ..made.unwrap_or_default() }),
            (Err(failure), Some(made)) => Ok(made.beside(failure.into())),
            (Err(failure), None) => Err(failure),
        }
    }

    async fn ordered_copy(&self, state: &Snapshot, server: &Address) -> Result<ServerCopy, DeploymentError> {
        let client = self.hosted_client(state, &server.child(Segment::Runtime)).await?;
        let configuration = HostedServer { resource: "copy".to_owned(), consumers: BTreeSet::new(), origin: Origin::Create, branch: None, ..client.configuration.clone() };
        let copy = client.order_copy(Point::Latest, Some(Timestamp::now() + LONGEST)).await?;
        let price = match self.accounts.database_offer(&configuration.provider, Some(configuration.major), Timestamp::now()).await {
            Ok(offer) => offer.map_or_else(|| Gap::Omitted("its supplier offers no server of this size now".to_owned()).into(), |offer| offer.estimate),
            Err(unread) => Gap::Unread(Report::new(unread).to_string()).into(),
        };
        self.run.progressed(Progress::ServerCopy { address: server.clone(), source: copy.source.identity.id.clone(), copying: copy.copying, price: price.to_string() });
        Ok(ServerCopy { server: configuration, copy, .. })
    }
}
