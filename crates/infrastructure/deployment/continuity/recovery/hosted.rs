use core::fmt;
use std::collections::BTreeSet;
use std::error::Report;

use futures::future::{OptionFuture, join, join_all};
use futures::{StreamExt, stream};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::{Address, EnvironmentAddress, Origin, Segment};
use zirbana_accounts::{Condition, Identity, ObjectReference, Owner, Provider, Supplier};
use zirbana_managed_databases::copies::CopyOrder;
use zirbana_managed_databases::servers::{Backup, CopyMethod, Point, Server};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Next, Until};
use zirbana_provisioning::record::Request;
use zirbana_state::Scope;

use super::{Open, Remains, RestoreResult, Withdrawal};
use crate::DeploymentError;
use crate::accounts::credentials::supplier;
use crate::changes::execution::Executor;
use crate::definition::target::{Apps, placement};
use crate::errors::{both, refused, unsupported_by};
use crate::operator::Operator;
use crate::services::hosted::managed;
use crate::state::work::continuity::RecoveryStage;
use crate::state::work::servers::{HostedServer, Replacement, ReplacementStage, RestoredServer};
use crate::state::work::{Infrastructure, Supplied};
use crate::state::{Snapshot, claimed, environment_address};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(rename = "HostedRestoration")]
pub struct Restoration {
    pub(super) backend: Name,
    pub(super) environment: Name,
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

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "HostedRestored")]
pub struct Restored {
    pub instance: Name,
    pub server: ObjectReference,
    pub former: ObjectReference,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub returned_databases: BTreeSet<String>,
}

impl fmt::Display for Restored {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { instance, server, former, returned_databases } = self;
        writeln!(out, "{instance} is served by {}. {} stands with its data until you delete it at its supplier", server.identity.id, former.identity.id)?;
        returned_databases
            .iter()
            .try_for_each(|database| writeln!(out, "  Database {database} came back with the data of that time, although it was deleted since. No app uses it, so drop it or declare it"))
    }
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Restorable {
    pub instance: Name,
    pub provider: Provider,
    pub server: String,
    pub backups: Vec<Backup>,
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

impl<'state> Open<'state, RestoredServer> {
    fn at(state: &'state Snapshot, order: &Address) -> Option<Self> { Self::all(state).find(|open| open.address == order) }

    const fn moving(&self) -> Option<&ObjectReference> { if let ReplacementStage::Moving(replacement) = &self.stage { Some(replacement) } else { None } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLANS]

impl Operator<'_> {
    pub async fn hosted_backups(&self, instance: &Name) -> Result<Restorable, DeploymentError> {
        let listing = self.run.bounded(async || {
            let state = self.state().await?;
            let (_, address, _) = self.hosted_server(&state, instance)?;
            let hosted = self.hosted_client(&state, &address.child(Segment::Runtime)).await?;
            let server = hosted.reference.identity.id.clone();
            let backups = hosted.service.backups(&server).await?;
            Ok(Restorable { instance: instance.clone(), provider: hosted.service.provider(), server, backups })
        });
        listing.await
    }

    pub(super) async fn restore_hosted(&self, state: &Snapshot, name: &Name, point: Point, unsent: BTreeSet<String>) -> Result<Restoration, DeploymentError> {
        let (configured, address, databases) = self.hosted_server(state, name)?;
        let provider = supplier(configured.provider.provider_scope().location).0;
        let (backend, environment) = (self.document.backend.clone(), self.name().clone());
        let restore = address.child(Segment::Backup);
        let order = match Open::at(state, &restore).map(|open| open.work) {
            Some(order) if order.copy.point == point => RestoredServer { unsent: &order.unsent | &unsent, ..order.clone() },
            Some(RestoredServer { copy: CopyOrder { point, .. }, .. }) =>
                return Err(refused(&restore, format!("restores {name} to {point}. Repeat that restore, or give it up with `backup restore {environment} {name} --withdraw`"))),
            None => {
                let runtime = address.child(Segment::Runtime);
                let hosted = self.hosted_client(state, &runtime).await?;
                let copy = hosted.order_copy(&runtime, point, state).await?;
                RestoredServer { offering: configured.provider.clone(), region: hosted.client.server.location.region, copy, unsent }
            }
        };
        let borrowers = state.borrowers(&databases).map(|(backend, _)| backend.clone()).collect();
        Ok(Restoration { backend, environment, instance: name.clone(), address, provider, order, databases, borrowers })
    }

    fn hosted_server<'state>(&self, state: &'state Snapshot, name: &Name) -> Result<(&'state HostedServer, Address, BTreeSet<Address>), DeploymentError> {
        let instances = placement(self.document, self.environment, &state.native())?.resources.instances;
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
        Ok((configured, address, instance.shares.iter().map(|share| share.owner.clone()).collect()))
    }
}

impl Restoration {
    pub(super) async fn apply(self, operator: &Operator<'_>) -> Result<super::Restored, DeploymentError> {
        let Self { environment, instance, address, order: work, .. } = &self;
        let scope = Scope::write([claimed(address)]).reading([environment_address()]);
        let restoring = operator.reviewed(scope, format!("backup restore {environment} {instance}"), async |review| {
            let state = review.state();
            let [order, runtime] = [Segment::Backup, Segment::Runtime].map(|part| address.child(part));
            let standing = state.record(&order).filter(|record| record.open().is_none()).and_then(|record| record.current.as_ref());
            let restored = standing.filter(|request| request.work_of::<RestoredServer>() == Some(work)).and_then(|request| request.outputs_of::<RestoredServer>());
            if let Some(server) = restored.map(|restored| &restored.object).filter(|server| state.object(&runtime) == Some(*server)) {
                return Ok(server.clone());
            }
            let current = operator.run.bounded(async || operator.restore_hosted(&state, instance, work.copy.point.clone(), work.unsent.clone()).await).await?;
            (current == self).ok_or_else(|| refused(address, "is served by another server than the plan shows, or its server changed since. Plan the restore again"))?;
            let claimed = review.accept().await?;
            let state = claimed.state();
            let ordering = if Open::at(&state, &order).is_some() {
                let amending = claimed.claim.record(&order, |record| record.amend(work.clone()).map(|open| open.resumed(order.clone())));
                amending.await?.map_err(|fault| refused(&order, format!("cannot go on, as {fault}")))?
            } else {
                state.change(order.clone(), Action::Create, work.clone().into())
            };
            let performed = Executor { claimed: claimed.context(), .. }.perform(ordering, async |step| Box::pin(claimed.order_restored_server(&state, step)).await).await;
            match (Open::at(&claimed.state(), &order).and_then(|open| open.moving().cloned()), performed) {
                (Some(replacement), _) => Ok(replacement),
                (None, performed) => performed?.values_of::<RestoredServer>().map(|served| served.object.clone()).ok_or_else(|| refused(&order, "recorded no server")),
            }
        });
        let server = restoring.await?;
        let moving = || format!("move the apps to {}, which now serves {instance}. `apply` continues with it", server.identity.id);
        let applied = Box::pin(operator.apply(&Apps::new())).await.map_err(|error| error.during(moving()))?;
        let former = self.order.copy.source;
        let returned_databases = operator.returned_databases(&self.instance, &former).await.unwrap_or_else(|failure| {
            tracing::warn!(instance = %self.instance, error = %Report::new(failure), "could not list the databases that came back although they were deleted");
            BTreeSet::new()
        });
        let result = RestoreResult::Hosted(Box::new(Restored { instance: self.instance, server, former, returned_databases }));
        Ok(super::Restored { result, applied: Some(applied), .. })
    }
}

impl Operator<'_> {
    async fn returned_databases(&self, instance: &Name, former: &ObjectReference) -> Result<BTreeSet<String>, DeploymentError> {
        let state = self.state().await?;
        let runtime = state.services.address(instance).child(Segment::Runtime);
        let known = state.services.stored(instance)?.ownership()?.shares.keys().map(String::as_str).collect::<BTreeSet<_>>();
        let others = |server| self.other_hosted_databases(&runtime, server, &known, &state);
        let (present, kept) = join(others(state.object(&runtime)), others(Some(former))).await;
        both(present, kept).map(|(present, kept)| &present - &kept)
    }
}

// --- [PROCEDURE]

impl Operator<'_> {
    pub(crate) async fn order_restored_server(&self, state: &Snapshot, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let address = &step.change.address.clone();
        let RestoredServer { offering, copy, unsent, .. } = step.request.work_of::<RestoredServer>().cloned().ok_or_else(|| refused(address, "orders no restored server"))?;
        let runtime = address.parent().ok_or_else(|| refused(address, "belongs to no database server"))?.child(Segment::Runtime);
        let account = self.accounts.database_account(address, &offering).await?;
        let (servers, source): (&dyn Supplier<Server>, _) = (&*account, &copy.source.identity.id);
        let serves =
            || (state.object(&runtime) == Some(&copy.source)).ok_or_else(|| refused(&runtime, format!("is no longer {source}, which the restore reads. Give it up with `backup restore --withdraw`")));
        let performing = async |step: &mut Step<'_, Infrastructure, DeploymentError>, stage| match stage {
            ReplacementStage::Ordering => {
                serves()?;
                let left = step.abandoned(servers).await?.into_iter().find(|(_, left)| left.condition != Condition::Leaving);
                let left = left.and_then(|(ObjectReference { identity, owner, .. }, _)| {
                    let order = address.child(Segment::Order(owner?));
                    Some(refused(address, format!("still holds {} of an earlier restore, which failed. Remove it with `{order}` in `destroy --delete`, then restore again", identity.id)))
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
                    let (restored, ..) = self.hosted_copy(state, &runtime, &copy, &replacement).await?.complete_copy(&runtime, &copy, state, step).await?;
                    let (roles, clients) = state.valid_clients(restored.configuration.name())?;
                    let valid = roles.iter().chain(clients.iter().map(|client| &client.login)).map(|login| login.user).collect();
                    restored.administer(state, Some(&*step), async |server| Ok(server.end_other_logins(&valid).await.map(drop)?)).await?;
                    Ok(restored)
                };
                let connected = Box::pin(connecting).await;
                let prepared = connected.map_err(|error: DeploymentError| error.during(format!("connect to replacement {id} as its administrator, which `backup restore --withdraw` gives up")))?;
                let comparing = async {
                    let (placement, instance) = (placement(self.document, self.environment, &state.native())?, prepared.configuration.name());
                    let copies = prepared.relay_progress(state, step).await?;
                    self.require_agreement(&placement, state, instance, copies, &unsent).await
                };
                let compared = Box::pin(comparing).await;
                compared.map_err(|error: DeploymentError| error.during(format!("compare the queues of replacement {id} with the databases beside it. `backup restore --withdraw` gives it up")))?;
                Ok(Next::Stage(ReplacementStage::Moving(prepared.client.reference)))
            }
            ReplacementStage::Moving(replacement) => {
                let reason = format!("apps move from {source} to {}. `apply` goes on with it", replacement.identity.id);
                Ok(Next::Wait { stage: ReplacementStage::Moving(replacement), until: Until::NextRun, reason })
            }
            ReplacementStage::Removing { replacement, reason } => {
                let replacements = match replacement {
                    Some(replacement) => vec![replacement],
                    None => step.abandoned(servers).await?.into_iter().map(|(replacement, _)| replacement).collect(),
                };
                for replacement in &replacements {
                    step.remove(servers, replacement).await?;
                }
                Ok(Next::Undone { reason })
            }
        };
        step.proceed(ReplacementStage::FIRST, performing, RecoveryStage::undo).await
    }

    pub(crate) async fn leave_former_servers(&self, state: &Snapshot, has_moved: impl Fn(&Address) -> bool) -> (BTreeSet<Address>, Vec<DeploymentError>) {
        let moving = Open::<RestoredServer>::all(state).filter(|open| open.moving().is_some()).filter_map(|open| Some((open.address, open.address.parent()?, &open.work.copy.source)));
        let moved = moving.filter(|(_, server, _)| has_moved(server)).map(|(order, server, former)| (order, server.child(Segment::Runtime), former));
        let leaving = moved.map(async |(order, runtime, former)| {
            let ending = async {
                let Some(hosted) = self.find_hosted_client(state, &runtime, Some(former)).await? else { return Ok(()) };
                let valid = state.lent_users(hosted.configuration.name(), &former.identity);
                hosted.administer(state, None, async |server| Ok(server.end_other_logins(&valid).await.map(drop)?)).await
            };
            Box::pin(ending).await.map(|()| order.clone()).map_err(|error: DeploymentError| error.during(format!("end the logins of {}, which no app here uses since the restore", former.identity.id)))
        });
        join_all(leaving).await.into_iter().partition_result()
    }

    pub(super) async fn finish_hosted_restores(&self) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        let removing = Open::<RestoredServer>::all(&state).filter(|open| matches!(open.stage, ReplacementStage::Removing { .. }));
        let removed = stream::iter(removing).then(async |open| self.remove_replacement(open.address).await).filter_map(async |settled| settled.err()).collect::<Vec<_>>().await;
        let moving = Open::<RestoredServer>::all(&state).any(|open| open.moving().is_some());
        let apps = Apps::new();
        let moved = OptionFuture::from(moving.then(|| Box::pin(self.apply(&apps)))).await.transpose();
        let unmoved = moved.map_or_else(|failure| vec![failure], |applied| applied.map_or_default(|applied| applied.outcome.into_errors().collect()));
        DeploymentError::all(removed.into_iter().chain(unmoved))
    }

    async fn remove_replacement(&self, order: &Address) -> Result<(), DeploymentError> {
        let scope = Scope::write([claimed(order)]).reading([environment_address()]);
        let settling = self.claimed(scope, format!("remove the replacement of {order}"), async |claimed| {
            let state = claimed.state();
            let Some(open) = Open::at(&state, order) else { return Ok(()) };
            let executor = Executor { claimed: claimed.context(), .. };
            let performed = executor.perform(open.request.resumed(order.clone()), async |step| Box::pin(claimed.order_restored_server(&state, step)).await).await;
            if Open::at(&claimed.state(), order).is_some() { performed.map(drop) } else { Ok(()) }
        });
        settling.await
    }
}

pub(crate) fn former<'state>(state: &'state Snapshot, server: &Address, identity: &Identity) -> Option<&'state ObjectReference> {
    let restored = state.record(&server.child(Segment::Backup))?.requests().filter_map(|request| request.work_of::<RestoredServer>());
    restored.map(|restored| &restored.copy.source).find(|source| source.identity == *identity)
}

pub(crate) fn finish(state: &mut Snapshot, left: &BTreeSet<Address>) {
    let moving = state.records.iter_mut().filter(|(order, _)| left.contains(*order)).filter_map(|(_, record)| {
        let Some(ReplacementStage::Moving(object)) = record.stage() else { return None };
        let former = record.open()?.work_of::<RestoredServer>()?.copy.source.clone();
        Some((record, Supplied { object, origin: Origin::Create, details: Replacement { former } }))
    });
    moving.for_each(|(record, replacement)| record.complete(Outputs::of::<RestoredServer>(replacement)));
}

pub(super) fn sources(state: &Snapshot) -> BTreeSet<Address> { Open::<RestoredServer>::all(state).filter(|open| open.moving().is_none()).filter_map(|open| open.address.parent()).collect() }

pub(crate) fn unfinished(state: &Snapshot) -> Option<&Address> { Open::<RestoredServer>::of(state).map(|open| open.address) }

// --- [WITHDRAWAL]

pub(super) fn remains(state: &Snapshot, instance: &Name) -> Result<(Uuid, Remains), DeploymentError> {
    let order = order(instance);
    let Open { request, work: RestoredServer { copy: CopyOrder { source, point, .. }, .. }, stage, .. } = Open::at(state, &order).ok_or_else(|| refused(&order, "has no open restore to give up"))?;
    let source = source.identity.id.clone();
    let replacements = match stage {
        ReplacementStage::Moving(replacement) => {
            let replacement = &replacement.identity.id;
            return Err(refused(&order, format!("serves {instance} from {replacement} already. Finish it with `apply`. {source} keeps the data from before the restore")));
        }
        ReplacementStage::Preparing(replacement) | ReplacementStage::Removing { replacement: Some(replacement), .. } => BTreeSet::from([replacement.identity.id]),
        ReplacementStage::Ordering | ReplacementStage::Removing { replacement: None, .. } => {
            let abandoned = state.record(&order).into_iter().flat_map(|record| &record.abandoned);
            abandoned.filter_map(Request::object).map(|object| object.identity.id.clone()).collect()
        }
    };
    Ok((request.id, Remains::Hosted { instance: instance.clone(), point: point.clone(), source, replacements }))
}

impl Operator<'_> {
    pub(super) async fn give_up_replacement(&self, instance: &Name, withdrawal: &Withdrawal) -> Result<(), DeploymentError> {
        let order = order(instance);
        let scope = Scope::write([claimed(&order)]).reading([environment_address()]);
        let withdrawing = self.reviewed(scope, format!("backup restore {} {instance} --withdraw", self.name()), async |review| {
            let (id, remains) = remains(&review.state(), instance)?;
            ((id, &remains) == (withdrawal.id, &withdrawal.remains)).ok_or_else(|| refused(&order, "went on since the preview. Preview giving it up again"))?;
            let claimed = review.accept().await?;
            claimed.record_withdrawal::<RestoredServer>(&order, "an operator gave the restore up".to_owned()).await
        });
        withdrawing.await?;
        self.remove_replacement(&order).await
    }
}

fn order(instance: &Name) -> Address { Address::from(Segment::Instance(instance.clone())).child(Segment::Backup) }
