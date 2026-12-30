use core::num::NonZero;
use core::{fmt, mem};
use std::error::Report;
use std::sync::nonpoison::Mutex;

use futures::future::join_all;
use futures::{StreamExt, stream};
use jiff::{SignedDuration, Timestamp};
use schemars::JsonSchema;
use serde::Serialize;
use tempfile::NamedTempFile;
use tokio::fs::File;
use tokio::io::AsyncWriteExt;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Segment};
use zirbana_accounts::{Owner, Supplier};
use zirbana_backup::{Archive, Expiry, Repository, Subject};
use zirbana_costs::prices::Estimate;
use zirbana_docker::Docker;
use zirbana_managed_databases::copies::Cutoff;
use zirbana_managed_databases::servers::{Connection, Copying, Point, Server, State};
use zirbana_postgres::connection;
use zirbana_postgres::docker::{Cleared, Preparation, ServerCopy};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::{Action, Change};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::Next;
use zirbana_provisioning::record::Request;
use zirbana_registry::PinnedImage;
use zirbana_state::{Scope, StateFailure};

use super::data::{Captured, Contents};
use super::sanitized::{collected, save, subject};
use super::{Backups, Failure, refused};
use crate::DeploymentError;
use crate::changes::change;
use crate::changes::execution::Executor;
use crate::host::ownership::NAMESPACE;
use crate::host::progress::Progress;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::services::hosted::Opened;
use crate::state::work::continuity::Database;
use crate::state::work::servers::{CopiedServer, CopyStage};
use crate::state::work::{Infrastructure, Resource};
use crate::state::{Claim, Snapshot};

// --- [VALUES] --------------------------------------------------------------------------

const LIFETIME: SignedDuration = SignedDuration::from_hours(24);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORT]

#[derive(Debug, Serialize, JsonSchema)]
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

// --- [SANITIZING]

pub(super) struct HostedDatabase {
    pub(super) database: Database,
    pub(super) image: PinnedImage,
    pub(super) preparation: Preparation,
}

struct Sanitizing<'run> {
    docker: Docker,
    databases: &'run [(Address, HostedDatabase)],
    destination: (&'run Repository, Expiry),
    backups: &'run Mutex<Backups>,
}

struct Copier<'run> {
    run: &'run Run,
    operator: &'run Operator<'run>,
    claim: &'run Claim,
    sanitizing: Option<Sanitizing<'run>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENTRY]

pub(super) async fn sanitize(run: &Run, operator: &Operator<'_>, server: &Address, databases: &[(Address, HostedDatabase)], destination: (&Repository, Expiry)) -> Result<Backups, DeploymentError> {
    let (address, backups) = (&server.operation(), &Mutex::new(Backups::default()));
    let copying = operator.claimed(run, Scope::write([address]), format!("backup create {} --sanitized", operator.name()), async |claim| {
        Copier { run, operator, claim, sanitizing: None }.settle(address).await?;
        let state = claim.state();
        let preparing = run.bounded(async || {
            let docker = operator.docker(None, &state).await?;
            for (_, hosted) in databases {
                docker.acquire(&hosted.image, None).await?;
            }
            Ok::<_, DeploymentError>((docker, ordered(run, operator, &state, server).await?))
        });
        let (docker, order) = preparing.await?;
        let copier = Copier { run, operator, claim, sanitizing: Some(Sanitizing { docker, databases, destination, backups }) };
        copier.copy(address, order).await
    });
    let copied = match copying.await {
        Err(ended) if ended.leaves(None).any(|(_, leaf)| matches!(leaf, DeploymentError::Ended { .. })) => return Err(ended),
        copied => DeploymentError::contained(copied)?,
    };
    let backups = mem::take(&mut *backups.lock());
    Ok(match copied {
        Ok(copy) => Backups { copies: vec![copy], ..backups },
        Err(error) => {
            let reason = Report::new(error).to_string();
            let is_known = |owner: &Address| backups.cleared.contains_key(owner) || backups.failures.iter().any(|failure| failure.subject == subject(owner));
            let left = databases.iter().filter(|(owner, _)| !is_known(owner)).map(|(owner, _)| subject(owner)).collect::<Vec<_>>();
            let subjects = if left.is_empty() { vec![Subject { service: server.to_string(), name: "copy".to_owned() }] } else { left };
            let failures = subjects.into_iter().map(|subject| Failure { subject, reason: reason.clone() });
            Backups { failures: backups.failures.into_iter().chain(failures).collect(), ..backups }
        }
    })
}

pub(crate) async fn settle(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<(), DeploymentError> {
    let operator = &Operator::connecting(run, document, Some(crate::definition::target::environment(document, environment)?), host);
    let state = run.bounded(async || operator.state().await).await?;
    let left = state.operations.keys().map(Address::operation).filter(|address| open(&state, address).is_some()).collect::<Vec<_>>();
    let settling = stream::iter(&left).then(async |address| {
        let command = format!("remove the copy of {}", address.subject());
        operator.claimed(run, Scope::write([address]), command, async |claim| Copier { run, operator, claim, sanitizing: None }.settle(address).await).await
    });
    DeploymentError::all(settling.collect::<Vec<_>>().await.into_iter().filter_map(Result::err))
}

fn open<'state>(state: &'state Snapshot, address: &Address) -> Option<&'state Request<Infrastructure>> { state.record(address)?.open().filter(|request| CopiedServer::work(&request.work).is_some()) }

// --- [ORDER]

async fn ordered(run: &Run, operator: &Operator<'_>, state: &Snapshot, server: &Address) -> Result<CopiedServer, DeploymentError> {
    let runtime = server.child(Segment::Runtime);
    let opened = Opened::of(operator, state, &runtime, state.object(&runtime)).await?.ok_or_else(|| refused(&runtime, "has no server at its supplier"))?;
    let present = opened.order_copy(&runtime, Point::Latest, state).await?;
    let lifetime = present.copying.lifetime.map_or(LIFETIME, |longest| longest.min(LIFETIME));
    let copy = present.temporary(&*opened.account, Timestamp::now() + lifetime)?;
    let (offering, major) = (opened.configuration.provider, opened.configuration.major);
    let price = match operator.supplier_accounts().await?.database_offer(&offering, Some(major), Timestamp::now()).await {
        Ok(offer) => offer.map_or_default(|offer| offer.estimate),
        Err(unread) => Estimate { failures: vec![Report::new(unread).to_string()], .. },
    };
    run.progressed(Progress::ServerCopy { address: server.clone(), source: copy.source.identity.id.clone(), copying: copy.copying, price: price.to_string() });
    Ok(CopiedServer { offering, copy })
}

// --- [PROCEDURE]

impl Copier<'_> {
    async fn copy(&self, address: &Address, order: CopiedServer) -> Result<RemovedCopy, DeploymentError> {
        let (source, copying) = (order.copy.source.identity.id.clone(), order.copy.copying);
        let copied = Mutex::new(None);
        let performed = self.perform(change(&self.claim.state(), address.clone(), Action::Run, order.into()), &copied).await;
        performed.map_err(|error| match open(&self.claim.state(), address) {
            Some(_) => {
                let server = address.subject();
                error.during(format!("delete the copy of {server}, which its supplier bills until the next `backup create --sanitized`, `backup prune --apply` or `destroy` deletes it"))
            }
            None => error,
        })?;
        let (copy, data) = copied.lock().take().ok_or_else(|| refused(address, "recorded no copy"))?;
        Ok(RemovedCopy { server: address.subject(), source, copy, copying, data })
    }

    async fn settle(&self, address: &Address) -> Result<(), DeploymentError> {
        let Some(request) = open(&self.claim.state(), address).cloned() else { return Ok(()) };
        let reason = "the command that ordered it ended before it was removed".to_owned();
        let withdrawing = self.claim.record(address, |record| match record.stage::<CopyStage>() {
            Some(_) => record.withdraw(reason, CopyStage::undo::<DeploymentError>),
            None => {
                record.reject(reason);
                Ok(())
            }
        });
        withdrawing.await?.map_err(|fault| refused(address, format!("cannot be removed, as {fault}")))?;
        let performed = match open(&self.claim.state(), address) {
            Some(_) => self.perform(request.resumed(address.clone()), &Mutex::new(None)).await,
            None => Ok(()),
        };
        if open(&self.claim.state(), address).is_some() { performed } else { Ok(()) }
    }

    async fn perform(&self, change: Change<Infrastructure>, copied: &Mutex<Option<(String, Cutoff)>>) -> Result<(), DeploymentError> {
        let Self { run, claim, .. } = *self;
        let (address, state) = (change.address.clone(), claim.state());
        let change = Change { within: Some(LIFETIME.unsigned_abs()), ..change };
        let performed = Executor { run, claim, .. }.perform(change, async |step| Box::pin(self.proceed(&state, copied, step)).await).await;
        let forgetting = claim.update(|state| {
            state.operations.retain(|subject, record| subject.operation() != address || !record.abandoned.is_empty() || record.open().is_some());
            Ok::<_, StateFailure>(())
        });
        let forgotten = forgetting.await.map_err(DeploymentError::from);
        DeploymentError::cleaned(performed.map(drop), forgotten)
    }

    async fn proceed(&self, state: &Snapshot, copied: &Mutex<Option<(String, Cutoff)>>, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (operator, address) = (self.operator, &step.change.address.subject());
        let CopiedServer { offering, copy } = CopiedServer::work(&step.request.work).cloned().ok_or_else(|| refused(address, "orders no copy"))?;
        let (runtime, name) = (address.child(Segment::Runtime), Owner::name("copy", step.request.id));
        let account = operator.supplier_accounts().await?.database_account(address, &offering).await?;
        let servers: &dyn Supplier<Server> = &*account;
        let performing = async |step: &mut Step<'_, Infrastructure, DeploymentError>, stage| match stage {
            CopyStage::Ordering => {
                let (server, _) = step.create(servers, copy.request(&name)).await?;
                Ok(Next::Stage(CopyStage::Preparing(server)))
            }
            CopyStage::Preparing(server) => {
                let opened = Opened::copy(operator, state, &runtime, &copy, &server).await?;
                let (opened, cutoff) = Box::pin(opened.complete_copy(&runtime, &copy, state, step)).await?;
                Ok(Next::Stage(CopyStage::Sanitizing { server: opened.held, cutoff }))
            }
            CopyStage::Sanitizing { server, cutoff } => {
                let sanitizing = self.sanitizing.as_ref().ok_or_else(|| refused(address, "was copied by a command that has ended"))?;
                let opened = Opened::copy(operator, state, &runtime, &copy, &server).await?;
                *copied.lock() = Some((server.identity.id.clone(), cutoff));
                sanitizing.perform(&opened, state, cutoff.earliest, step).await?;
                Ok(Next::Stage(CopyStage::Removing { server: Some(server), failure: None }))
            }
            CopyStage::Removing { server, failure } => {
                let left = match server {
                    Some(server) => vec![server],
                    None => {
                        let left = step.abandoned(servers).await?;
                        step.bounded(join_all(left.iter().map(|(owner, left)| servers.record(left, Some(*owner))))).await?.into_iter().collect::<Result<Vec<_>, _>>()?
                    }
                };
                for server in &left {
                    let found = step.bounded(servers.recorded(server)).await??;
                    if found.is_some_and(|found| found.observed.state != Some(State::Deleting)) {
                        let owner = server.owner.ok_or_else(|| refused(address, format!("has a copy {} that nobody marked as ours", server.identity.id)))?;
                        step.bounded(copy.discard(&*account, &name, owner, step.request.id, step.remaining()?)).await??;
                    }
                    step.remove(servers, server).await?;
                }
                Ok(failure.map_or(Next::Complete(()), |reason| Next::Undone { reason }))
            }
        };
        step.proceed(CopyStage::Ordering, performing, CopyStage::undo).await?;
        Ok(Outputs::default())
    }
}

impl Sanitizing<'_> {
    async fn perform(&self, opened: &Opened, state: &Snapshot, captured: Timestamp, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let sanitizing = async |server: zirbana_postgres::Server<'_>, _: &Connection| {
            let making = stream::iter(self.databases).then(async |(owner, hosted)| {
                let connection = connection::Connection { database: &hosted.database.name, ..server.administrator };
                (owner.clone(), self.archive(owner, hosted, ServerCopy { connection, captured }).await)
            });
            let made = Box::pin(collected(making)).await?;
            *self.backups.lock() = made;
            Ok(())
        };
        Box::pin(opened.administer(state, const { NonZero::<usize>::MIN }, step, sanitizing)).await
    }

    async fn archive(&self, owner: &Address, HostedDatabase { image, preparation, .. }: &HostedDatabase, copy: ServerCopy<'_>) -> Result<(Archive, Vec<Cleared>), DeploymentError> {
        let file = NamedTempFile::new()?;
        let mut output = File::from_std(file.reopen()?);
        let (snapshot, prepared) = Box::pin(copy.sanitize(&self.docker, &NAMESPACE, image, preparation, &mut output)).await?;
        output.flush().await?;
        let (captured, (repository, expiry)) = (Captured { at: snapshot.captured, contents: Contents::Postgres(snapshot), file }, self.destination);
        Ok((save(repository, owner, &captured, expiry).await?, prepared.cleared))
    }
}
