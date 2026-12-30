use core::fmt;
use core::num::NonZero;
use std::collections::BTreeSet;
use std::error::Report;

use futures::future::{OptionFuture, join, join_all};
use futures::{StreamExt, stream};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::reference::{Address, EnvironmentAddress, Origin, Segment};
use zirbana::{environment::Environment, names::Name, project::Document};
use zirbana_accounts::{Identity, ObjectReference, Owner, Provider, Supplier};
use zirbana_managed_databases::copies::CopyOrder;
use zirbana_managed_databases::servers::{Backup, CopyMethod, Point, Server, State};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Next, Until};
use zirbana_provisioning::record::{Record, Request};
use zirbana_state::Scope;

use super::recovery::server::disagreements;
use crate::DeploymentError;
use crate::accounts::providers::Place;
use crate::changes::change;
use crate::changes::execution::Executor;
use crate::definition::target::{Apps, environment, placement};
use crate::errors::{both, refused, unsupported_by};
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::releases::Applied;
use crate::services::hosted::{Opened, managed};
use crate::state::work::servers::{HostedServer, Replacement, ReplacementStage, RestoredServer};
use crate::state::work::{Infrastructure, Resource, Settled, Supplied};
use crate::state::{Snapshot, claimed, environment_address};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Restoration {
    backend: Name,
    pub(crate) environment: Name,
    instance: Name,
    address: Address,
    provider: Provider,
    order: RestoredServer,
    databases: BTreeSet<Address>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    borrowers: BTreeSet<EnvironmentAddress>,
}

impl fmt::Display for Restoration {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            environment,
            instance,
            provider,
            order: RestoredServer { region, unsent, copy: CopyOrder { source, point, copying, capacity, network, sources, .. }, .. },
            databases,
            borrowers,
            ..
        } = self;
        let source = &source.identity.id;
        write!(out, "Restore {instance} of {environment} to {point}\n  Order a new server at {provider}")?;
        region.iter().try_for_each(|region| write!(out, " in {region}"))?;
        writeln!(out, " from {source}, with the size of {source}: {capacity}")?;
        writeln!(out, "  Make it as {copying}")?;
        network.iter().try_for_each(|network| writeln!(out, "  Use network {}", network.id))?;
        sources.iter().try_for_each(|sources| writeln!(out, "  Admit the sources of {source}: {}", sources.iter().format(", ")))?;
        unsent.iter().try_for_each(|queue| writeln!(out, "  Jobs of {queue} that this copy never sent go on without the rows they were sent with"))?;
        writeln!(out, "  Open an administrator session on the replacement before moving {} and replacing their apps", databases.iter().format(", "))?;
        borrowers.iter().try_for_each(|backend| writeln!(out, "  {backend} borrows data there. It goes on at {source}, where what it writes stays, until it applies and reaches the new server"))?;
        write!(out, "Writes since {point} stay on {source} alone. ")?;
        match copying.method {
            CopyMethod::Branch => writeln!(out, "The new server shares its data, so {source} has to stay beside it."),
            CopyMethod::Clone | CopyMethod::Restore => writeln!(out, "Nothing deletes it, so {provider} bills both servers until you delete it there."),
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Restored {
    pub(crate) instance: Name,
    pub(crate) server: ObjectReference,
    pub(crate) former: ObjectReference,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub(crate) returned_databases: BTreeSet<String>,
    #[serde(flatten)]
    pub(crate) applied: Applied,
}

impl fmt::Display for Restored {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { instance, server, former, returned_databases, applied } = self;
        writeln!(out, "{applied}{instance} is served by {}. {} stands with its data until you delete it at its supplier", server.identity.id, former.identity.id)?;
        returned_databases
            .iter()
            .try_for_each(|database| writeln!(out, "  Database {database} came back with the data of that time, although it was deleted since. No app uses it, so drop it or declare it"))
    }
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Withdrawal {
    backend: Name,
    pub(crate) environment: Name,
    instance: Name,
    request: Uuid,
    point: Point,
    source: String,
    replacements: BTreeSet<String>,
}

impl fmt::Display for Withdrawal {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { environment, instance, point, source, replacements, .. } = self;
        writeln!(out, "Give up the restore of {instance} of {environment} to {point}\n  {source} goes on serving {instance}")?;
        if replacements.is_empty() { writeln!(out, "  Delete the replacement, if its supplier made one") } else { writeln!(out, "  Delete {} at its supplier", replacements.iter().format(", ")) }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Withdrawn {
    pub(crate) instance: Name,
    pub(crate) server: String,
}

impl fmt::Display for Withdrawn {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { writeln!(out, "Gave up the restore of {}. It stays on {}", self.instance, self.server) }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Restorable {
    pub(crate) instance: Name,
    pub(crate) provider: Provider,
    pub(crate) server: String,
    pub(crate) backups: Vec<Backup>,
}

impl fmt::Display for Restorable {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { instance, provider, server, backups } = self;
        writeln!(out, "{provider} holds {} backups of {server}, which serves {instance}", backups.len())?;
        backups.iter().try_for_each(|Backup { id, created_at, bytes, ready }| {
            write!(out, "{id}")?;
            created_at.iter().try_for_each(|at| write!(out, "  {at}"))?;
            bytes.iter().try_for_each(|bytes| write!(out, "  {}", bytesize::ByteSize(*bytes)))?;
            writeln!(out, "{}", if *ready { "" } else { "  not ready" })
        })?;
        writeln!(out, "State one of these IDs, or a time with `--at`, to plan a restore")
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn backups(run: &Run, document: &Document, environment: &Name, host: &Host, instance: &Name) -> Result<Restorable, DeploymentError> {
    let (operator, named) = opened(run, document, environment, host).await?;
    run.bounded(async || {
        let state = operator.state().await?;
        let (_, held, address, _) = serving(&operator, named, &state, instance)?;
        let runtime = address.child(Segment::Runtime);
        let Opened { account, held, .. } = Opened::of(&operator, &state, &runtime, Some(held)).await?.ok_or_else(|| refused(&runtime, "has no server at its supplier"))?;
        let backups = account.backups(&held.identity.id).await?;
        Ok(Restorable { instance: instance.clone(), provider: account.provider(), server: held.identity.id, backups })
    })
    .await
}

pub(crate) async fn plan(run: &Run, document: &Document, environment: &Name, host: &Host, instance: &Name, wanted: (Point, BTreeSet<String>)) -> Result<Restoration, DeploymentError> {
    let (operator, named) = opened(run, document, environment, host).await?;
    run.bounded(async || planned(&operator, named, &operator.state().await?, instance, wanted).await).await
}

impl Restoration {
    pub(crate) async fn apply(self, run: &Run, document: &Document, host: &Host) -> Result<Restored, DeploymentError> {
        let Self { backend, environment, instance, address, order: work, .. } = &self;
        let (operator, named) = opened(run, document, environment, host).await?;
        let outdated = || refused(address, "is served by another server than the plan shows, or its server changed since. Plan the restore again");
        (*backend == document.backend).ok_or_else(outdated)?;
        let scope = Scope::write([claimed(address)]).reading([environment_address()]);
        let restoring = operator.reviewed(run, scope, format!("backup restore {environment} {instance}"), async |review| {
            let state = review.state();
            let [order, runtime] = [Segment::Backup, Segment::Runtime].map(|part| address.child(part));
            let standing = state.record(&order).filter(|record| record.open().is_none()).and_then(|record| record.current.as_ref());
            let restored = standing.filter(|request| RestoredServer::work(&request.work) == Some(work)).and_then(|request| request.outputs_of::<RestoredServer>());
            if let Some(server) = restored.map(|restored| &restored.object).filter(|server| state.object(&runtime) == Some(*server)) {
                return Ok(server.clone());
            }
            let current = run.bounded(async || planned(&operator, named, &state, instance, (work.copy.point.clone(), work.unsent.clone())).await).await?;
            (current == self).ok_or_else(outdated)?;
            let claim = review.accept().await?;
            if open(&state, &order).is_some_and(|(_, open)| open != work) {
                claim.record(&order, |record| record.latest.iter_mut().for_each(|open| open.work = work.clone().into())).await?;
            }
            let state = claim.state();
            let ordering = open(&state, &order).map_or_else(|| change(&state, order.clone(), Action::Create, work.clone().into()), |(request, _)| request.resumed(order.clone()));
            let performed = Executor { run, claim, .. }.perform(ordering, async |step| Box::pin(fulfil((run, &operator), &state, step)).await).await;
            match (claim.state().record(&order).and_then(Record::stage), performed) {
                (Some(ReplacementStage::Moving(replacement)), _) => Ok(replacement),
                (_, performed) => performed?.outputs_of::<RestoredServer>().map(|served| served.object.clone()).ok_or_else(|| refused(&order, "recorded no server")),
            }
        });
        let server = restoring.await?;
        let moving = || format!("move the apps to {}, which now serves {instance}. `apply` continues with it", server.identity.id);
        let applied = Box::pin(crate::releases::apply(run, document, (environment, &Apps::new()), host)).await.map_err(|error| error.during(moving()))?;
        let former = self.order.copy.source;
        let returned_databases = returned(run, &operator, &self.instance, &former).await.unwrap_or_else(|failure| {
            tracing::warn!(instance = %self.instance, error = %Report::new(failure), "could not list the databases that came back although they were deleted");
            BTreeSet::new()
        });
        Ok(Restored { instance: self.instance, server, former, returned_databases, applied })
    }
}

async fn returned(run: &Run, operator: &Operator<'_>, instance: &Name, former: &ObjectReference) -> Result<BTreeSet<String>, DeploymentError> {
    let state = run.bounded(async || operator.state().await).await?;
    let runtime = state.services.address(instance).child(Segment::Runtime);
    let known = state.services.stored(instance)?.ownership()?.shares.keys().map(String::as_str).collect::<BTreeSet<_>>();
    let others = async |server: Option<&ObjectReference>| {
        let Some(opened) = Opened::of(operator, &state, &runtime, server).await? else { return Ok(BTreeSet::new()) };
        opened.administer(&state, const { NonZero::<usize>::MIN }, Some(run), async |server, _| Ok(server.other_databases(&known).await?)).await
    };
    let (present, kept) = join(others(state.object(&runtime)), others(Some(former))).await;
    both(present, kept).map(|(present, kept)| &present - &kept)
}

// --- [PROCEDURE]

pub(crate) async fn fulfil((run, operator): (&Run, &Operator<'_>), state: &Snapshot, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let address = &step.change.address.clone();
    let RestoredServer { offering, copy, unsent, .. } = RestoredServer::work(&step.request.work).cloned().ok_or_else(|| refused(address, "orders no restored server"))?;
    let runtime = address.parent().ok_or_else(|| refused(address, "belongs to no database server"))?.child(Segment::Runtime);
    let account = operator.supplier_accounts().await?.database_account(address, &offering).await?;
    let (servers, source): (&dyn Supplier<Server>, _) = (&*account, &copy.source.identity.id);
    let serves =
        || (state.object(&runtime) == Some(&copy.source)).ok_or_else(|| refused(&runtime, format!("is no longer {source}, which the restore reads. Give it up with `backup restore --withdraw`")));
    let performing = async |step: &mut Step<'_, Infrastructure, DeploymentError>, stage| match stage {
        ReplacementStage::Ordering => {
            serves()?;
            let left = step.abandoned(servers).await?.into_iter().find(|(_, left)| left.observed.state != Some(State::Deleting));
            let left = left.map(|(order, left)| {
                let order = address.child(Segment::Order(order));
                refused(address, format!("still holds {} of an earlier restore, which failed. Remove it with `{order}` in `destroy --delete`, then restore again", left.identity.id))
            });
            left.map_or(Ok(()), Err)?;
            let name = Owner::name("db", step.request.id);
            let (replacement, _) = step.create(servers, copy.request(&name)).await?;
            Ok(Next::Stage(ReplacementStage::Preparing(replacement)))
        }
        ReplacementStage::Preparing(replacement) => {
            serves()?;
            let id = &replacement.identity.id;
            let connecting = async {
                let opened = Opened::copy(operator, state, &runtime, &copy, &replacement).await?;
                opened.complete_restore(&runtime, &copy, state, step).await
            };
            let connected = Box::pin(connecting).await;
            let prepared = connected.map_err(|error: DeploymentError| error.during(format!("connect to replacement {id} as its administrator, which `backup restore --withdraw` gives up")))?;
            let comparing = async {
                let named = operator.environment.ok_or_else(|| refused(address, "belongs to no named environment"))?;
                let (placement, instance) = (placement(operator.document, named, &state.native())?, prepared.configuration.name());
                let copies = prepared.relay_progress(state, &*step).await?;
                DeploymentError::all(disagreements((run, operator), (&placement, state), instance, &copies, &unsent).await?)
            };
            let compared = Box::pin(comparing).await;
            compared.map_err(|error: DeploymentError| error.during(format!("compare the queues of replacement {id} with the databases beside it. `backup restore --withdraw` gives it up")))?;
            Ok(Next::Stage(ReplacementStage::Moving(prepared.held)))
        }
        ReplacementStage::Moving(replacement) => {
            let reason = format!("apps move from {source} to {}. `apply` goes on with it", replacement.identity.id);
            Ok(Next::Wait { stage: ReplacementStage::Moving(replacement), until: Until::NextRun, reason })
        }
        ReplacementStage::Removing { replacement, reason } => {
            let replacements = match replacement {
                Some(replacement) => vec![replacement],
                None => {
                    let left = step.abandoned(servers).await?;
                    step.bounded(join_all(left.iter().map(|(owner, left)| servers.record(left, Some(*owner))))).await?.into_iter().collect::<Result<Vec<_>, _>>()?
                }
            };
            for replacement in &replacements {
                step.remove(servers, replacement).await?;
            }
            Ok(Next::Undone { reason })
        }
    };
    step.proceed(ReplacementStage::Ordering, performing, ReplacementStage::undo).await
}

pub(crate) fn former<'state>(state: &'state Snapshot, server: &Address, identity: &Identity) -> Option<&'state ObjectReference> {
    let restored = state.record(&server.child(Segment::Backup))?.requests().filter_map(|request| RestoredServer::work(&request.work));
    restored.map(|restored| &restored.copy.source).find(|source| source.identity == *identity)
}

pub(crate) async fn leave(run: &Run, operator: &Operator<'_>, state: &Snapshot, has_moved: impl Fn(&Address) -> bool) -> (BTreeSet<Address>, Vec<DeploymentError>) {
    let moved = state.records.iter().filter_map(|(order, record)| {
        let (Some(ReplacementStage::Moving(_)), Some((_, restored)), Some(server)) = (record.stage(), open(state, order), order.parent()) else { return None };
        has_moved(&server).then_some((order, server.child(Segment::Runtime), &restored.copy.source))
    });
    let leaving = moved.map(async |(order, runtime, former)| {
        let ending = async {
            let Some(opened) = Opened::of(operator, state, &runtime, Some(former)).await? else { return Ok(()) };
            opened.end_other_logins(state, &state.lent_users(opened.configuration.name(), &former.identity), Some(run)).await
        };
        Box::pin(ending).await.map(|()| order.clone()).map_err(|error: DeploymentError| error.during(format!("end the logins of {}, which no app here uses since the restore", former.identity.id)))
    });
    join_all(leaving).await.into_iter().partition_result()
}

pub(crate) fn finish(state: &mut Snapshot, left: &BTreeSet<Address>) {
    let moving = state.records.iter_mut().filter(|(order, _)| left.contains(*order)).filter_map(|(_, record)| {
        let Some(ReplacementStage::Moving(object)) = record.stage() else { return None };
        let former = RestoredServer::work(&record.open()?.work)?.copy.source.clone();
        Some((record, Supplied { object, origin: Origin::Create, details: Replacement { former } }))
    });
    moving.for_each(|(record, replacement)| record.complete(RestoredServer::complete(replacement, ())));
}

pub(super) async fn go_on(run: &Run, operator: &Operator<'_>) -> Result<(), DeploymentError> {
    let state = run.bounded(async || operator.state().await).await?;
    let restoring = state.records.iter().filter_map(|(address, record)| Some((address, open(&state, address)?.0, record.stage::<ReplacementStage>()))).collect::<Vec<_>>();
    let removing = restoring.iter().filter(|(_, request, stage)| request.withdrawal.is_some() || matches!(stage, Some(ReplacementStage::Removing { .. })));
    let removed = stream::iter(removing).then(async |(order, ..)| settle(run, operator, order).await).filter_map(async |settled| settled.err()).collect::<Vec<_>>().await;
    let moving = restoring.iter().any(|(.., stage)| matches!(stage, Some(ReplacementStage::Moving(_))));
    let (name, apps) = (operator.name(), Apps::new());
    let moved = OptionFuture::from(moving.then(|| Box::pin(crate::releases::apply(run, operator.document, (&name, &apps), operator.host)))).await.transpose();
    let unmoved = moved.map_or_else(|failure| vec![failure], |applied| applied.map_or_default(|applied| applied.outcome.into_errors().collect()));
    DeploymentError::all(removed.into_iter().chain(unmoved))
}

async fn settle(run: &Run, operator: &Operator<'_>, order: &Address) -> Result<(), DeploymentError> {
    let scope = Scope::write([claimed(order)]).reading([environment_address()]);
    let settling = operator.claimed(run, scope, format!("remove the replacement of {order}"), async |claim| {
        let state = claim.state();
        let Some((request, _)) = open(&state, order) else { return Ok(()) };
        let performed = Executor { run, claim, .. }.perform(request.resumed(order.clone()), async |step| Box::pin(fulfil((run, operator), &state, step)).await).await;
        if open(&claim.state(), order).is_some() { performed.map(drop) } else { Ok(()) }
    });
    settling.await
}

pub(super) fn sources(state: &Snapshot) -> BTreeSet<Address> {
    let open = state.records.keys().filter_map(|address| Some((address.parent()?, open(state, address)?, state.record(address)?.stage())));
    open.filter(|(.., stage)| !matches!(stage, Some(ReplacementStage::Moving(_)))).map(|(server, ..)| server).collect()
}

fn open<'state>(state: &'state Snapshot, order: &Address) -> Option<(&'state Request<Infrastructure>, &'state RestoredServer)> {
    let request = state.record(order)?.open()?;
    Some((request, RestoredServer::work(&request.work)?))
}

pub(crate) fn unfinished(state: &Snapshot) -> Option<&Address> { state.records.keys().find(|address| open(state, address).is_some()) }

// --- [WITHDRAWAL]

pub(crate) async fn withdrawal(run: &Run, document: &Document, environment: &Name, host: &Host, instance: &Name) -> Result<Withdrawal, DeploymentError> {
    let (operator, _) = opened(run, document, environment, host).await?;
    Withdrawal::of(document, environment, &run.bounded(async || operator.state().await).await?, instance)
}

impl Withdrawal {
    fn of(document: &Document, environment: &Name, state: &Snapshot, instance: &Name) -> Result<Self, DeploymentError> {
        let order = Address::from(Segment::Instance(instance.clone())).child(Segment::Backup);
        let (request, RestoredServer { copy: CopyOrder { source, point, .. }, .. }) = open(state, &order).ok_or_else(|| refused(&order, "has no open restore to give up"))?;
        let record = state.record(&order).into_iter();
        let replacements = match state.record(&order).and_then(Record::stage) {
            Some(ReplacementStage::Moving(replacement)) => {
                let replacement = replacement.identity.id;
                return Err(refused(&order, format!("serves {instance} from {replacement} already. Finish it with `apply`. {} keeps the data from before the restore", source.identity.id)));
            }
            Some(ReplacementStage::Preparing(replacement) | ReplacementStage::Removing { replacement: Some(replacement), .. }) => BTreeSet::from([replacement.identity.id]),
            Some(ReplacementStage::Ordering | ReplacementStage::Removing { replacement: None, .. }) | None =>
                record.flat_map(|record| record.abandoned.iter()).filter_map(Request::object).map(|object| object.identity.id.clone()).collect(),
        };
        let (backend, environment, instance) = (document.backend.clone(), environment.clone(), instance.clone());
        Ok(Self { backend, environment, instance, request: request.id, point: point.clone(), source: source.identity.id.clone(), replacements })
    }

    pub(crate) async fn apply(self, run: &Run, document: &Document, host: &Host) -> Result<Withdrawn, DeploymentError> {
        let Self { environment, instance, source, .. } = &self;
        let (operator, _) = opened(run, document, environment, host).await?;
        let order = Address::from(Segment::Instance(instance.clone())).child(Segment::Backup);
        let scope = Scope::write([claimed(&order)]).reading([environment_address()]);
        let withdrawing = operator.reviewed(run, scope, format!("backup restore {environment} {instance} --withdraw"), async |review| {
            let state = review.state();
            (Self::of(document, environment, &state, instance)? == self).ok_or_else(|| refused(&order, "went on since the preview. Preview giving it up again"))?;
            let claim = review.accept().await?;
            let reason = "an operator gave the restore up".to_owned();
            let withdrawn = claim.record(&order, |record| match record.stage::<ReplacementStage>() {
                Some(_) => record.withdraw(reason, ReplacementStage::undo::<DeploymentError>),
                None => {
                    record.reject(reason);
                    Ok(())
                }
            });
            withdrawn.await?.map_err(|fault| refused(&order, format!("cannot be given up, as {fault}")))
        });
        withdrawing.await?;
        settle(run, &operator, &order).await?;
        Ok(Withdrawn { instance: instance.clone(), server: source.clone() })
    }
}

// --- [REVIEW]

async fn opened<'project>(run: &Run, document: &'project Document, name: &Name, host: &'project Host) -> Result<(Operator<'project>, &'project Environment), DeploymentError> {
    let named = environment(document, name)?;
    Ok((Operator::connecting(run, document, Some(named), host).access(run).await?, named))
}

fn serving<'state>(
    operator: &Operator<'_>,
    named: &Environment,
    state: &'state Snapshot,
    name: &Name,
) -> Result<(&'state HostedServer, &'state ObjectReference, Address, BTreeSet<Address>), DeploymentError> {
    let instances = placement(operator.document, named, &state.native())?.resources.instances;
    let instance = instances.iter().find(|instance| instance.name() == name);
    let (instance, offering) = instance.and_then(|instance| Some((instance, managed(instance)?))).ok_or_else(|| unsupported_by(name, "is no hosted database of this environment"))?;
    let address = instance.address();
    let runtime = address.child(Segment::Runtime);
    let is_changing = state.record(&runtime).is_some_and(|record| record.open().is_some());
    (!is_changing).ok_or_else(|| refused(&runtime, "has an unfinished order or change. Run `apply` first"))?;
    let held = state.object(&runtime).ok_or_else(|| refused(&runtime, "has no server yet"))?;
    held.owner.ok_or_else(|| refused(&runtime, "is declared with `existing`, so the engine never replaces it. Restore it at its supplier and state the ID of the new server"))?;
    let configured = state.hosted_server(&runtime).ok_or_else(|| refused(&runtime, "has no recorded hosting configuration"))?;
    configured.is_at(offering).ok_or_else(|| refused(&runtime, "is declared at another supplier or region than its server, and a restore stays where the server is"))?;
    Ok((configured, held, address, instance.shares.iter().map(|share| share.owner.clone()).collect()))
}

async fn planned(operator: &Operator<'_>, named: &Environment, state: &Snapshot, name: &Name, (point, unsent): (Point, BTreeSet<String>)) -> Result<Restoration, DeploymentError> {
    let (configured, held, address, databases) = serving(operator, named, state, name)?;
    let provider = Place::from(&configured.provider).provider();
    let (backend, environment) = (operator.document.backend.clone(), named.id.name().clone());
    let restore = address.child(Segment::Backup);
    let order = match open(state, &restore) {
        Some((_, order)) if order.copy.point == point => RestoredServer { unsent: &order.unsent | &unsent, ..order.clone() },
        Some((_, RestoredServer { copy: CopyOrder { point, .. }, .. })) =>
            return Err(refused(&restore, format!("restores {name} to {point}. Repeat that restore, or give it up with `backup restore {environment} {name} --withdraw`"))),
        None => {
            let runtime = address.child(Segment::Runtime);
            let opened = Opened::of(operator, state, &runtime, Some(held)).await?.ok_or_else(|| refused(&runtime, "has no server at its supplier"))?;
            let copy = opened.order_copy(&runtime, point, state).await?;
            RestoredServer { offering: configured.provider.clone(), region: opened.server.location.region, copy, unsent }
        }
    };
    let borrowers = state.borrowers(&databases).map(|(backend, _)| backend.clone()).collect();
    Ok(Restoration { backend, environment, instance: name.clone(), address, provider, order, databases, borrowers })
}
