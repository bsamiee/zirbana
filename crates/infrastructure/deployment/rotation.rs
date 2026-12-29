use core::fmt;
use core::time::Duration;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::{
    StreamExt, TryStreamExt,
    future::{OptionFuture, join},
    stream,
};
use itertools::{Either, Itertools};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::time::sleep;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::{Document, Rename, Renames};
use zirbana::reference::{Address, Kind, Segment};
use zirbana_state::{Scope, StateFailure};

use self::services::{Destination, Service, Usage};
use self::ssh::Keys;
use crate::DeploymentError;
use crate::definition::target::Apps;
use crate::errors::refused;
use crate::host::{Host, Run, released};
use crate::machines::aliases::Aliases;
use crate::machines::connections::enrolled_user;
use crate::operator::Operator;
use crate::plan::{Proposal, Review};
use crate::releases::rollback;
use crate::state::renames::rekey;
use crate::state::{Claim, Snapshot};

// --- [MODULES] -------------------------------------------------------------------------

mod administrators;
mod plan;
mod services;
mod ssh;

// --- [VALUES] --------------------------------------------------------------------------

const CONTENTION: Duration = Duration::from_secs(30);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum Phase {
    Issuing,
    Moving,
    Retiring,
    Complete,
    Returning,
    Withdrawing,
    Withdrawn,
}

impl Phase {
    const fn is_open(self) -> bool { !matches!(self, Self::Complete | Self::Withdrawn) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Issue,
    Retire,
    Withdraw,
}

impl Change {
    fn recorded<T>(self, prior: T, next: T) -> T {
        match self {
            Self::Issue => prior,
            Self::Retire | Self::Withdraw => next,
        }
    }
}

#[derive(Debug, Default)]
pub struct Requested {
    pub addresses: BTreeSet<Address>,
    pub id: Option<Uuid>,
    pub interrupt: bool,
    pub withdraw: bool,
}

impl Requested {
    const fn returns(&self, phase: Phase) -> bool { self.withdraw && matches!(phase, Phase::Issuing | Phase::Moving) }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Rotated {
    pub environment: Name,
    pub id: Uuid,
    pub phase: Phase,
    pub addresses: BTreeSet<Address>,
    pub apps: Apps,
    pub workloads: BTreeSet<Address>,
    pub unsupported: BTreeMap<Address, String>,
}

impl fmt::Display for Rotated {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Rotation {} of {} is {}", self.id, self.environment, self.phase)?;
        self.addresses.iter().try_for_each(|address| writeln!(out, "  {address}"))?;
        self.unsupported.iter().try_for_each(|(address, reason)| writeln!(out, "  {address} could not rotate because {reason}"))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Rotation {
    id: Uuid,
    phase: Phase,
    requested: BTreeSet<Address>,
    addresses: BTreeSet<Address>,
    apps: Apps,
    #[serde(default)]
    workloads: BTreeSet<Address>,
    services: Vec<Service>,
    machines: BTreeMap<Name, Keys>,
    unsupported: BTreeMap<Address, String>,
    #[serde(default)]
    interrupted: BTreeSet<Address>,
}

impl Rotation {
    const ABSENT: DeploymentError = DeploymentError::Unresolved("the rotation is absent from the deployment record");

    async fn prepare(run: &Run, operator: &Operator<'_>, (document, named): (&Document, &Environment), state: &Snapshot, requested: BTreeSet<Address>) -> Result<Self, DeploymentError> {
        let connections = operator.connections(named);
        let includes = |address: &Address| requested.is_empty() || requested.iter().any(|wanted| wanted.contains(address));
        let mut targets = named.machines.iter().filter(|machine| includes(&Address::from(&machine.id)) && state.hosts.contains_key(machine.id.name())).peekable();
        let aliases = OptionFuture::from(targets.peek().map(|_| Aliases::read(&connections, state))).await.transpose().map_err(|error| Report::new(error).to_string());
        let opening = stream::iter(targets).map(async |machine| {
            let enrolled = enrolled_user(state, machine);
            let shared = |user| match &aliases {
                Ok(aliases) => aliases.as_ref()?.sharing(machine.id.name(), user),
                Err(error) => Some(format!("could not read the servers of other environments: {error}")),
            };
            if let Some(reason) = shared(enrolled.as_ref()) {
                return Ok(Err((Address::from(&machine.id), reason)));
            }
            let opened = connections.client(machine, state).await?;
            let keys = match Keys::prepare(machine, &opened, &connections, state).await? {
                Ok(keys) => keys,
                Err(reason) => return Ok(Err((Address::from(&machine.id), reason.to_owned()))),
            };
            if enrolled.as_ref() != Some(&keys.successor.user)
                && let Some(reason) = shared(Some(&keys.successor.user))
            {
                return Ok(Err((Address::from(&machine.id), reason)));
            }
            Ok::<_, DeploymentError>(Ok((machine.id.name().clone(), keys)))
        });
        let (machines, unsupported_keys): (BTreeMap<_, _>, BTreeMap<_, _>) = opening.buffered(run.parallel.get()).try_collect::<Vec<_>>().await?.into_iter().partition_result();
        let certificates = machines
            .iter()
            .filter(|(_, keys)| keys.has_external_certificate())
            .map(|(name, _)| (Address::from(Segment::Machine(name.clone())), "its certificate issuer owns revocation of the original login".to_owned()));
        let id = Uuid::new_v4();
        let (services, apps, workloads, unserved) = services::discover(run, operator, document, named, state, &requested, id).await?;
        let unsupported = certificates.chain(unsupported_keys).chain(unserved).collect::<BTreeMap<_, _>>();
        let addresses = services.iter().flat_map(Service::owners).cloned().chain(machines.keys().map(|name| Segment::Machine(name.clone()).into())).collect::<BTreeSet<_>>();
        let missing = requested.iter().filter(|wanted| {
            !matches!(wanted.segments(), [Segment::App(app)] if apps.contains(app))
                && addresses.iter().chain(unsupported.keys()).all(|address| !wanted.contains(address))
                && !matches!(wanted.segments(), [Segment::Instance(_)] if services.iter().any(|service| wanted.contains(&service.address)))
        });
        DeploymentError::all(missing.map(|address| refused(address, "matches no resource with recorded credentials")))?;
        let phase = if addresses.is_empty() { Phase::Complete } else { Phase::Issuing };
        Ok(Self { id, phase, requested, addresses, apps, workloads, services, machines, unsupported, interrupted: BTreeSet::new() })
    }

    // --- [RECORDS]

    pub(crate) fn renamed(self, renames: &Renames) -> Result<Self, StateFailure> {
        Ok(Self {
            requested: self.requested.renamed(renames),
            addresses: self.addresses.renamed(renames),
            apps: self.apps.renamed(renames),
            workloads: self.workloads.renamed(renames),
            services: self.services.renamed(renames),
            machines: rekey(self.machines, |name| renames.name::<{ Kind::Machine }>(name))?,
            unsupported: rekey(self.unsupported, |address| address.renamed(renames))?,
            interrupted: self.interrupted.renamed(renames),
            ..self
        })
    }

    pub(crate) fn progress(&self) -> impl PartialEq + '_ {
        let relays = self.services.iter().map(Service::relay_count).sum::<usize>();
        (self.id, self.phase, &self.unsupported, &self.interrupted, relays)
    }

    pub(crate) fn receipt(&self, environment: &Name) -> Rotated {
        Rotated {
            environment: environment.clone(),
            id: self.id,
            phase: self.phase,
            addresses: self.addresses.clone(),
            apps: self.apps.clone(),
            workloads: self.workloads.clone(),
            unsupported: self.unsupported.clone(),
        }
    }

    fn returned(&self, state: &Snapshot) -> Result<(Snapshot, Self), DeploymentError> {
        let (mut state, rotation) = (state.clone(), self.clone());
        let services = rotation.services.into_iter().map(|service| {
            let instance = state.services.instances.get_mut(&service.instance).ok_or_else(|| zirbana_placement::PlanError::unrecorded(&service.instance))?;
            Ok::<_, DeploymentError>(service.returning(instance))
        });
        let services = services.filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()?;
        rotation.machines.iter().for_each(|(name, keys)| {
            drop(match &keys.recorded {
                Some(key) => state.ssh_keys.insert(name.clone(), key.clone()),
                None => state.ssh_keys.remove(name),
            });
        });
        let phase = match rotation.phase {
            Phase::Issuing => Phase::Withdrawing,
            Phase::Moving | Phase::Retiring | Phase::Complete | Phase::Returning | Phase::Withdrawing | Phase::Withdrawn => Phase::Returning,
        };
        Ok((state, Self { phase, services, unsupported: BTreeMap::new(), interrupted: BTreeSet::new(), ..rotation }))
    }

    // --- [SELECTION]

    fn continued<'state>(state: &'state Snapshot, environment: &Name, Requested { addresses: selected, id, withdraw, .. }: &Requested) -> Result<Option<&'state Self>, DeploymentError> {
        let refused = |reason: String| DeploymentError::Destination { name: environment.to_string(), reason };
        let previous = state.rotation.as_deref();
        let rotation = match id {
            Some(requested) => Some(previous.filter(|recorded| recorded.id == *requested).ok_or_else(|| refused(format!("holds no rotation {requested}")))?),
            None => previous.filter(|recorded| recorded.phase.is_open()),
        };
        match rotation {
            None if *withdraw => Err(refused("holds no open rotation to withdraw".to_owned())),
            Some(open) if *withdraw && matches!(open.phase, Phase::Retiring | Phase::Complete) =>
                Err(refused(format!("rotation {} has started to end the former logins. Finish it with `rotate {environment} --apply`", open.id))),
            Some(open) if !selected.is_empty() && *selected != open.requested =>
                Err(refused(format!("rotation {} of other addresses is open. Repeat `rotate {environment}` without addresses to continue it", open.id))),
            _ => Ok(rotation),
        }
    }

    async fn begin(run: &Run, operator: &Operator<'_>, (document, named): (&Document, &Environment), state: &Snapshot, selected: BTreeSet<Address>) -> Result<Self, DeploymentError> {
        let refused = |reason: &str| DeploymentError::Destination { name: named.id.name().to_string(), reason: reason.to_owned() };
        state.pending().is_none().ok_or_else(|| refused("finish the pending release before starting a credential rotation"))?;
        crate::continuity::ensure_idle(state)?;
        crate::continuity::lost_machine::ready(state, named)?;
        crate::continuity::lost_machine::awaiting(state)?.is_empty().ok_or_else(|| refused("finish restoring the lost machine before rotating credentials"))?;
        run.bounded(async || Self::prepare(run, operator, (document, named), state, selected).await).await
    }

    // --- [PROGRESS]

    async fn advance(run: &Run, operator: &Operator<'_>, (document, named): (&Document, &Environment), claim: &Claim, waited: Option<Phase>) -> Result<Option<Awaited>, DeploymentError> {
        loop {
            let state = claim.state();
            let rotation = state.rotation.as_deref().ok_or(Self::ABSENT)?;
            tracing::info!(environment = %named.id.name(), id = %rotation.id, phase = %rotation.phase, "credential rotation");
            let next = match rotation.phase {
                Phase::Issuing => {
                    Box::pin(Self::credentials(Change::Issue, run, operator, named, claim)).await?;
                    Phase::Moving
                }
                phase @ (Phase::Moving | Phase::Returning) => {
                    Box::pin(rotation.move_apps(run, operator, (document, named), claim)).await?;
                    if waited != Some(phase) {
                        Box::pin(administrators::move_consumers(run, operator, named, claim, &rotation.services)).await?;
                    }
                    let awaited = rotation.awaited(run, operator, named, &claim.state()).await?;
                    if !awaited.is_empty() {
                        return Ok(Some(awaited));
                    }
                    if phase == Phase::Moving { Phase::Retiring } else { Phase::Withdrawing }
                }
                Phase::Retiring => {
                    rotation.preserve_shared(run, operator, named, &state, claim).await?;
                    Box::pin(Self::credentials(Change::Retire, run, operator, named, claim)).await?;
                    Phase::Complete
                }
                Phase::Withdrawing => {
                    Box::pin(Self::credentials(Change::Withdraw, run, operator, named, claim)).await?;
                    Phase::Withdrawn
                }
                Phase::Complete | Phase::Withdrawn => return Ok(None),
            };
            claim.update(|draft| Self::publish(draft, next)).await?;
        }
    }

    fn publish(state: &mut Snapshot, phase: Phase) -> Result<(), DeploymentError> {
        let rotation = state.rotation.as_deref_mut().ok_or(Self::ABSENT)?;
        rotation.phase = phase;
        for service in &rotation.services {
            let held = state.services.instances.get_mut(&service.instance).ok_or_else(|| zirbana_placement::PlanError::unrecorded(&service.instance))?;
            service.publish(held, phase);
        }
        match phase {
            Phase::Moving => state.ssh_keys.extend(rotation.machines.iter().map(|(name, keys)| (name.clone(), keys.successor.clone()))),
            Phase::Complete | Phase::Withdrawn => {
                rotation.services.clear();
                rotation.machines.clear();
            }
            Phase::Issuing | Phase::Retiring | Phase::Returning | Phase::Withdrawing => (),
        }
        Ok(())
    }

    // --- [CREDENTIALS]

    async fn preserve_shared(&self, run: &Run, operator: &Operator<'_>, named: &Environment, state: &Snapshot, claim: &Claim) -> Result<(), DeploymentError> {
        if self.machines.is_empty() {
            return Ok(());
        }
        let connections = operator.connections(named);
        let aliases = run.bounded(async || Aliases::read(&connections, state).await).await?;
        let issued = named.machines.iter().filter_map(|machine| Some((machine, self.machines.get(machine.id.name())?)));
        let shared = issued.filter_map(|(machine, keys)| {
            let recorded = state.hosts.contains_key(machine.id.name()).ok_or_else(|| refused(&Address::from(&machine.id), "its recorded SSH host key is absent"));
            let reason = recorded.map(|()| aliases.sharing(machine.id.name(), Some(&keys.successor.user))).transpose()?;
            Some(reason.map(|reason| (machine.id.clone(), format!("the former key remains authorized because {reason}"))))
        });
        let shared = shared.collect::<Result<BTreeMap<_, _>, _>>()?;
        if shared.is_empty() {
            return Ok(());
        }
        claim
            .update(|draft| {
                let rotation = draft.rotation.as_deref_mut().ok_or(Self::ABSENT)?;
                rotation.machines.retain(|name, _| !shared.contains_key(name));
                rotation.unsupported.extend(shared.into_iter().map(|(id, reason)| (Address::from(&id), reason)));
                Ok(())
            })
            .await
    }

    async fn credentials(change: Change, run: &Run, operator: &Operator<'_>, named: &Environment, claim: &Claim) -> Result<(), DeploymentError> {
        let state = claim.state();
        let rotation = state.rotation.as_deref().ok_or(Self::ABSENT)?;
        let connections = operator.connections(named);
        let operations = rotation.services.iter().filter_map(|service| match &service.destination {
            Destination::Machine { name, volume } => Some(Either::Left((name, (service, volume.as_deref())))),
            Destination::Hosted { server, password, .. } => Some(Either::Right((service, server.as_ref(), password.as_ref()))),
            Destination::Dormant => None,
        });
        let (local, hosted): (Vec<_>, Vec<_>) = operations.partition_map(core::convert::identity);
        let services = local.into_iter().into_group_map();
        let machines = services.keys().copied().chain(rotation.machines.keys()).collect::<BTreeSet<_>>();
        let changing = stream::iter(machines).map(async |name| {
            let machine =
                named.machines.iter().find(|machine| machine.id.name() == name).ok_or_else(|| refused(&Segment::Machine(name.clone()).into(), "it is absent from the recorded environment"))?;
            let opened = run
                .bounded(async || {
                    let client = connections.client(machine, &state).await?;
                    if let Some(keys) = rotation.machines.get(name) {
                        claim.admit().await?;
                        keys.change(machine, &client, &connections, &state, change).await?;
                    }
                    Ok::<_, DeploymentError>(client)
                })
                .await?;
            let Some(jobs) = services.get(name) else { return Ok(()) };
            let docker = claim.fenced(zirbana_docker::Docker::connect(zirbana_docker::Host::from(&opened))?);
            for (service, volume) in jobs {
                service.on_machine(&docker, *volume, run, operator, claim, change).await?;
            }
            Ok(())
        });
        let external = async {
            for (service, server, password) in hosted {
                service.hosted(run, (operator, named), claim, server, password, change).await?;
            }
            Ok::<_, DeploymentError>(())
        };
        let (hosts, providers) = join(changing.buffered(run.parallel.get()).collect::<Vec<_>>(), external).await;
        DeploymentError::all(hosts.into_iter().chain([providers]).filter_map(Result::err))
    }

    // --- [CONSUMERS]

    async fn awaited(&self, run: &Run, operator: &Operator<'_>, named: &Environment, state: &Snapshot) -> Result<Awaited, DeploymentError> {
        let backups = administrators::running_backups(run, operator, named, state, &self.services).await?;
        if !self.services.iter().any(Service::has_clients) {
            return Ok(Awaited { runs: BTreeSet::new(), backups });
        }
        let reading = run.bounded(async || {
            let pending = crate::application::workloads::pending(operator.store().await?, named.id.name(), |workload, credentials| {
                (Usage::of(credentials, state, &self.services) == Usage::Former).then(|| AwaitedRun { workload: workload.workload.clone(), id: workload.id })
            });
            Ok::<_, DeploymentError>(pending.await?)
        });
        Ok(Awaited { runs: reading.await?, backups })
    }

    async fn release<T>(
        &self,
        run: &Run,
        operator: &Operator<'_>,
        (document, named): (&Document, &Environment),
        (state, expected): (&Snapshot, Option<&Snapshot>),
        work: impl AsyncFnOnce(Proposal<'_>) -> Result<T, DeploymentError>,
    ) -> Result<Option<T>, DeploymentError> {
        let roots = self.apps.iter().map(Address::from).chain(self.workloads.iter().cloned()).collect::<BTreeSet<_>>();
        if roots.is_empty() {
            return Ok(None);
        }
        let releases = state.running();
        let (mut document, contents) =
            (!releases.is_empty()).then(|| rollback::declared(document, named.id.name(), state, &releases, None)).transpose()?.unwrap_or_else(|| (document.clone(), BTreeMap::new()));
        if self.workloads.iter().any(|address| address.kind() == Kind::Container) {
            let retained = document.environments.iter_mut().find(|held| held.id == named.id).ok_or_else(|| rollback::RestoreError::Changed(named.id.name().clone()))?;
            rollback::pin_containers(state, retained)?;
        }
        let proposal = Proposal::restoring(run, &document, named.id.name(), operator.host, &contents, &self.apps, Review::Rotation(&roots, expected)).await?;
        work(proposal).await.map(Some)
    }

    async fn move_apps(&self, run: &Run, operator: &Operator<'_>, (document, named): (&Document, &Environment), claim: &Claim) -> Result<(), DeploymentError> {
        let state = claim.state();
        let apps = self.apps.iter().map(|app| Address::from(app).child(Segment::Release));
        let consumers = apps.chain(self.workloads.iter().cloned());
        let outstanding = |current: &Snapshot| {
            consumers
                .clone()
                .filter_map(|address| {
                    let Some(committed) = current.record(&address).and_then(|record| record.current.as_ref()) else {
                        return Some(Ok(refused(&address, "its credential change has no recorded release")));
                    };
                    match Generation::of(&committed.work) {
                        Ok(held) if Usage::of(&held, current, &self.services) == Usage::Current => None,
                        Ok(_) => Some(Ok(refused(&address, "its recorded workload still needs the replacement credential"))),
                        Err(error) => Some(Err(error)),
                    }
                })
                .collect::<Result<Vec<_>, _>>()
        };
        if state.pending().is_none() && outstanding(&state)?.is_empty() {
            return Ok(());
        }
        let releasing = self.release(run, operator, (document, named), (&state, None), async |proposal: Proposal<'_>| {
            let refusals = plan::refusals(proposal.report(), named, |address| self.interrupted.contains(address));
            DeploymentError::all(refusals.into_iter().map(|(address, reason)| refused(&address, reason)))?;
            proposal.apply_claimed(run, claim).await
        });
        let Some(applied) = Box::pin(releasing).await? else { return Ok(()) };
        DeploymentError::all(applied.outcome.failures)?;
        applied.outcome.withheld.is_empty().ok_or(DeploymentError::Unresolved("credential consumers are still moving"))?;
        DeploymentError::all(outstanding(&claim.state())?)
    }
}

struct Awaited {
    runs: BTreeSet<AwaitedRun>,
    backups: BTreeSet<Name>,
}

impl Awaited {
    const fn is_empty(&self) -> bool { self.runs.is_empty() && self.backups.is_empty() }

    async fn end(&self, run: &Run, operator: &Operator<'_>, named: &Environment) -> Result<(), DeploymentError> {
        let state = run.bounded(async || operator.state().await).await?;
        for AwaitedRun { workload, id } in &self.runs {
            tracing::info!(%workload, %id, "waiting for a run before a login ends");
            run.bounded(async || crate::application::workloads::wait_until_ended(run, operator, workload, *id).await).await?;
        }
        for machine in &self.backups {
            tracing::info!(%machine, "waiting for a backup before a login ends");
            run.bounded(async || administrators::wait_for_backup(operator, named, &state, machine).await).await?;
        }
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn ensure_idle(state: &Snapshot, environment: &Name) -> Result<(), DeploymentError> {
    let active = state.rotation.as_ref().filter(|held| held.phase.is_open());
    active.map_or(Ok(()), |_| Err(DeploymentError::Destination { name: environment.to_string(), reason: format!("finish the active credential rotation with `rotate {environment} --apply`") }))
}

fn deployed<'document>(document: &'document Document, named: &Environment, state: &Snapshot) -> Cow<'document, Document> {
    let mut deployed = Cow::Borrowed(document);
    if let Some(held) = state.declared.as_deref()
        && let Some(recorded) = deployed.to_mut().environments.iter_mut().find(|candidate| candidate.id == named.id)
    {
        *recorded = Environment { secrets: named.secrets.clone(), preview: named.preview, preview_routes: named.preview_routes.clone(), ..held.clone() };
    }
    deployed
}

pub async fn plan(run: &Run, document: &Document, host: &Host, environment: &Name, requested: Requested) -> Result<Plan, DeploymentError> {
    let named = crate::definition::target::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host);
    let state = run.bounded(async || operator.state().await).await?;
    let deployed = deployed(document, named, &state);
    let recorded = crate::definition::target::environment(&deployed, environment)?;
    let (state, rotation) = match Rotation::continued(&state, environment, &requested)? {
        Some(rotation) if requested.returns(rotation.phase) => {
            let (returned, rotation) = rotation.returned(&state)?;
            (Cow::Owned(returned), Cow::Owned(rotation))
        }
        Some(rotation) => (Cow::Borrowed(&state), Cow::Borrowed(rotation)),
        None => (Cow::Borrowed(&state), Cow::Owned(Box::pin(Rotation::begin(run, &operator, (&deployed, recorded), &state, requested.addresses)).await?)),
    };
    Box::pin(Plan::new(run, &operator, (&deployed, recorded), &state, &rotation, requested.interrupt)).await
}

async fn attempt(
    run: &Run,
    operator: &Operator<'_>,
    (document, named): (&Document, &Environment),
    claim: &Claim,
    requested: Requested,
    waited: Option<Phase>,
) -> Result<(Rotated, Result<Option<Awaited>, DeploymentError>), DeploymentError> {
    let (state, environment) = (claim.state(), named.id.name());
    let open = Rotation::continued(&state, environment, &requested)?;
    if let Some(ended) = open.filter(|rotation| !rotation.phase.is_open()) {
        return Ok((ended.receipt(environment), Ok(None)));
    }
    let deployed = deployed(document, named, &state);
    let recorded = crate::definition::target::environment(&deployed, environment)?;
    let planned = async |state: &Snapshot, rotation: &Rotation| {
        let plan = Box::pin(Plan::new(run, operator, (&deployed, recorded), state, rotation, requested.interrupt)).await?;
        DeploymentError::all(plan.failures()).map(|()| plan.interrupted())
    };
    match open {
        Some(rotation) if requested.returns(rotation.phase) => {
            let (returned, returning) = rotation.returned(&state)?;
            let interrupted = planned(&returned, &returning).await?;
            claim
                .update(|next| {
                    let (returned, rotation) = next.rotation.as_deref().ok_or(Rotation::ABSENT)?.returned(next)?;
                    *next = returned;
                    next.rotation = Some(Box::new(Rotation { interrupted, ..rotation }));
                    Ok::<_, DeploymentError>(())
                })
                .await?;
        }
        Some(rotation) if requested.interrupt => {
            let interrupted = planned(&state, rotation).await?;
            claim
                .update(|next| {
                    next.rotation.as_deref_mut().ok_or(Rotation::ABSENT)?.interrupted.extend(interrupted);
                    Ok::<_, DeploymentError>(())
                })
                .await?;
        }
        Some(_) => (),
        None => {
            let began = Box::pin(Rotation::begin(run, operator, (&deployed, recorded), &state, requested.addresses.clone())).await?;
            let interrupted = planned(&state, &began).await?;
            claim
                .update(|next| {
                    let phase = began.phase;
                    next.rotation = Some(Box::new(Rotation { interrupted, ..began }));
                    Rotation::publish(next, phase)
                })
                .await?;
        }
    }
    let advanced = Box::pin(Rotation::advance(run, operator, (&deployed, recorded), claim, waited)).await;
    let rotation = claim.state().rotation.as_deref().ok_or(Rotation::ABSENT)?.receipt(environment);
    Ok((rotation, advanced))
}

pub async fn rotate(run: &Run, document: &Document, host: &Host, environment: &Name, requested: Requested) -> Result<(Rotated, Option<DeploymentError>), DeploymentError> {
    let named = crate::definition::target::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host);
    let attempting = async |requested: Requested, waited: Option<Phase>| {
        let (store, holder) = (run.bounded(async || operator.store().await).await?, host.claimant(format_args!("rotate {environment}")));
        let patience = CONTENTION * u32::from(waited.is_some());
        let claim = run.bounded(async || store.open_until(environment, Scope::everything(), &holder, sleep(patience)).await.map_err(DeploymentError::from)).await?;
        let attempted = Box::pin(attempt(run, &operator, (document, named), &claim, requested, waited)).await;
        released(claim, attempted).await
    };
    let mut attempted = attempting(requested, None).await?;
    while let (Rotated { id, phase, .. }, Ok(Some(awaited))) = &attempted {
        let (id, phase, ended) = (*id, *phase, Box::pin(awaited.end(run, &operator, named)).await);
        match ended {
            Ok(()) => attempted = attempting(Requested { id: Some(id), ..Requested::default() }, Some(phase)).await?,
            Err(error) => {
                let (rotation, _) = attempted;
                return Ok((rotation, Some(error)));
            }
        }
    }
    let (rotation, advanced) = attempted;
    rotation.unsupported.iter().for_each(|(address, reason)| tracing::warn!(%address, %reason, "credential rotation requires its supplier"));
    Ok((rotation, advanced.err()))
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use plan::{AwaitedRun, Plan};
pub(crate) use services::{Generation, generations, workload_generations};
