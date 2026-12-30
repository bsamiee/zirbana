use core::fmt;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::{
    StreamExt, TryStreamExt,
    future::{OptionFuture, join},
    stream,
};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, ComputeTarget, EnvironmentAddress, Id, Kind, Segment};
use zirbana_provisioning::graph::{Action, waiting};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::{Record, Request};
use zirbana_rollouts::copies::Versions;
use zirbana_ssh::SshError;

use self::consumers::Awaited;
use self::services::Usage;
use crate::DeploymentError;
use crate::changes::machine_address;
use crate::continuity::restoration;
use crate::definition::target::Apps;
use crate::errors::refused;
use crate::grants;
use crate::host::{Host, Run};
use crate::machines::aliases::Aliases;
use crate::machines::connections::enrolled_user;
use crate::network::certificates::account_address;
use crate::operator::Operator;
use crate::plan::{Proposal, Review};
use crate::releases::rollback;
use crate::releases::rollouts::OpenRollout;
use crate::state::availability::{Availability, Cause};
use crate::state::record::Instance;
use crate::state::release::RolloutStage;
use crate::state::work::rotation::{Destination, Direction, Keys, Phase, PhaseProgress, ReplacedCredentials, Rotation, Service};
use crate::state::work::{Infrastructure, Receipt, Resource, Secrets, Work};
use crate::state::{Claim, Snapshot, environment_address, environment_scope};

// --- [MODULES] -------------------------------------------------------------------------

mod administrators;
mod authority;
mod consumers;
mod meshes;
mod plan;
mod services;
mod ssh;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Issue,
    End(Direction),
}

impl Change {
    const fn recorded(self) -> Direction {
        match self {
            Self::Issue => Direction::Back,
            Self::End(direction) => direction,
        }
    }
}

struct OutOfService(BTreeMap<Id<{ Kind::Machine }>, String>);

impl OutOfService {
    fn of(state: &Snapshot, named: &Environment) -> Self {
        let machines = named.machines.iter().map(|machine| (machine.id.clone(), state.availability(machine)));
        let is_out = |availability: &Availability| match availability {
            Availability::Off { .. } | Availability::Lost { .. } | Availability::Ordered { .. } | Availability::Cordoned { cause: Cause::Return, .. } => true,
            Availability::Absent | Availability::Active | Availability::Cordoned { .. } => false,
        };
        Self(machines.filter(|(_, availability)| is_out(availability)).map(|(machine, availability)| (machine, availability.to_string())).collect())
    }

    fn with_silent(self, silent: impl IntoIterator<Item = Id<{ Kind::Machine }>>) -> Self { Self(silent.into_iter().map(|machine| (machine, "silent".to_owned())).chain(self.0).collect()) }

    fn reason(condition: &str) -> String { format!("its machine is {condition}, so it keeps its former credentials. Rotate it again once that machine is in service") }

    fn holds(&self, machine: &Id<{ Kind::Machine }>) -> bool { self.0.contains_key(machine) }

    fn exemption(&self, machine: &Name) -> Option<String> { self.0.get(machine).map(|condition| Self::reason(condition)) }

    fn delay(&self, machine: &Name) -> Option<String> {
        self.0.get(machine).map(|condition| {
            format!("is {condition}, so the credentials that end with this rotation still work there. Everywhere else they have ended. Repeat the rotation once the machine is in service")
        })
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
    pub consumers: BTreeMap<Address, BTreeSet<EnvironmentAddress>>,
    pub unrenewed: Vec<String>,
    pub unsupported: BTreeMap<Address, String>,
}

impl fmt::Display for Rotated {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Rotation {} of {} {}", self.id, self.environment, self.phase.summary())?;
        self.addresses.iter().try_for_each(|address| writeln!(out, "  {address}"))?;
        let mut former = self.consumers.iter().flat_map(|(object, consumers)| consumers.iter().map(move |consumer| (object, consumer)));
        former.try_for_each(|(object, consumer)| writeln!(out, "  `{consumer}` uses the former login of {object} until its next release, which its controller or its next `apply` starts"))?;
        self.unrenewed.iter().try_for_each(|reason| writeln!(out, "  A login of another backend is not renewed yet, which the next `apply` does: {reason}"))?;
        self.unsupported.iter().try_for_each(|(address, reason)| writeln!(out, "  {address} could not rotate because {reason}"))
    }
}

#[derive(Debug, Clone)]
struct OpenRotation {
    id: Uuid,
    work: Rotation,
    progress: PhaseProgress,
    credentials: ReplacedCredentials,
}

impl OpenRotation {
    const ABSENT: DeploymentError = DeploymentError::Unresolved("the rotation is absent from the deployment record");

    fn of(request: &Request<Infrastructure>) -> Option<Self> {
        let (Work::Rotation(work), Some(Receipt::Rotation(progress))) = (&request.work, &request.receipt) else { return None };
        let credentials = request.secrets.as_ref().and_then(Rotation::secrets).cloned().unwrap_or_default();
        Some(Self { id: request.id, work: work.clone(), progress: progress.clone(), credentials })
    }

    fn recorded(state: &Snapshot) -> Option<Self> { state.record(&environment_address()).and_then(Record::last).and_then(Self::of) }

    fn place(self, record: &mut Record<Infrastructure>) {
        let is_open = self.progress.phase.is_open();
        let begun = || Request { id: self.id, at: Timestamp::now(), action: Action::Run, work: Work::Rotation(self.work.clone()), basis: record.basis(), .. };
        let request = record.open().cloned().unwrap_or_else(begun);
        record.latest = Some(Request { receipt: Some(Receipt::Rotation(self.progress)), secrets: is_open.then_some(Secrets::Rotation(self.credentials)), ..request });
        if !is_open {
            record.complete(Outputs::default());
        }
    }

    async fn save(self, claim: &Claim) -> Result<(), DeploymentError> { Ok(claim.record(&environment_address(), |record| self.place(record)).await?) }

    async fn revise<T>(claim: &Claim, revision: impl FnOnce(&mut Self) -> T) -> Result<T, DeploymentError> {
        let address = environment_address();
        let revised = claim.record(&address, |record| {
            let mut rotation = record.open().and_then(Self::of)?;
            let answer = revision(&mut rotation);
            rotation.place(record);
            Some(answer)
        });
        revised.await?.ok_or(Self::ABSENT)
    }

    async fn prepare(run: &Run, operator: &Operator<'_>, (document, named): (&Document, &Environment), state: &Snapshot, requested: BTreeSet<Address>) -> Result<Self, DeploymentError> {
        let (connections, away) = (operator.connections(named), OutOfService::of(state, named));
        let includes = |address: &Address| selects(&requested, address);
        let mut targets = named.machines.iter().filter(|machine| includes(&Address::from(&machine.id)) && state.hosts.contains_key(machine.id.name())).peekable();
        let aliases = OptionFuture::from(targets.peek().map(|_| Aliases::read(&connections, state))).await.transpose().map_err(|error| Report::new(error).to_string());
        let opening = stream::iter(targets).map(async |machine| {
            if away.holds(&machine.id) {
                return Ok(Err((machine.id.clone(), None)));
            }
            let enrolled = enrolled_user(state, machine);
            let shared = |user| match &aliases {
                Ok(aliases) => aliases.as_ref()?.sharing(machine.id.name(), user),
                Err(error) => Some(format!("could not read the servers of other environments: {error}")),
            };
            if let Some(reason) = shared(enrolled.as_ref()) {
                return Ok(Err((machine.id.clone(), Some(reason))));
            }
            let opened = match connections.client(machine, state).await {
                Err(error) if error.find::<SshError>().is_some_and(SshError::is_retryable) => {
                    tracing::warn!(machine = %machine.id, error = %Report::new(error), "a machine does not answer, so it keeps its credentials");
                    return Ok(Err((machine.id.clone(), None)));
                }
                opened => opened?,
            };
            let keys = match Keys::prepare(machine, &opened, &connections, state).await? {
                Ok(keys) => keys,
                Err(reason) => return Ok(Err((machine.id.clone(), Some(reason.to_owned())))),
            };
            if enrolled.as_ref() != Some(&keys.successor.user)
                && let Some(reason) = shared(Some(&keys.successor.user))
            {
                return Ok(Err((machine.id.clone(), Some(reason))));
            }
            Ok::<_, DeploymentError>(Ok((machine.id.clone(), keys)))
        });
        let (machines, former_keys): (BTreeMap<_, _>, BTreeMap<_, _>) = opening.buffered(run.parallel.get()).try_collect::<Vec<_>>().await?.into_iter().partition_result();
        let away = away.with_silent(former_keys.iter().filter(|(_, reason)| reason.is_none()).map(|(machine, _)| machine.clone()));
        let unsupported_keys = former_keys.into_iter().filter_map(|(machine, reason)| Some((Address::from(&machine), reason.or_else(|| away.exemption(machine.name()))?)));
        let certificates =
            machines.iter().filter(|(_, keys)| keys.has_external_certificate()).map(|(machine, _)| (Address::from(machine), "its certificate issuer owns revocation of the original login".to_owned()));
        let (services, apps, workloads, unserved) = services::discover(run, operator, (document, named), (state, &away), &requested).await?;
        let (lent, unlent) = lent(state, &away, includes);
        let (meshes, unmeshed) = meshes::discover(&connections, (state, &away), &requested).await;
        let (account_key, unasked) = authority::discover(state, &requested).await?.map_or_else(|kept| (None, Some(kept)), |key| (key, None));
        let unsupported = certificates.chain(unsupported_keys).chain(unserved).chain(unlent).chain(unmeshed).chain(unasked).collect::<BTreeMap<_, _>>();
        let credentials = ReplacedCredentials { services, machines, meshes, account_key };
        let (addresses, services) = (&affected(&credentials) | &lent, &credentials.services);
        let missing = requested.iter().filter(|wanted| {
            !matches!(wanted.segments(), [Segment::App(app)] if apps.contains(app))
                && addresses.iter().chain(unsupported.keys()).all(|address| !wanted.contains(address))
                && !matches!(wanted.segments(), [Segment::Instance(_)] if services.iter().any(|service| wanted.contains(&service.address)))
        });
        DeploymentError::all(missing.map(|address| refused(address, "matches no resource with recorded credentials")))?;
        let phase = if addresses.is_empty() { Phase::Complete } else { Phase::Issuing };
        let progress =
            PhaseProgress { phase, addresses, unsupported, interrupted: BTreeSet::new(), moved: BTreeSet::new(), awaited: BTreeSet::new(), consumers: BTreeMap::new(), unrenewed: Vec::new() };
        Ok(Self { id: Uuid::new_v4(), work: Rotation { requested, apps, workloads, lent }, progress, credentials })
    }

    // --- [RECORDS]

    fn receipt(self, environment: &Name) -> Rotated {
        let (Rotation { apps, workloads, .. }, PhaseProgress { phase, addresses, unsupported, consumers, unrenewed, .. }) = (self.work, self.progress);
        Rotated { environment: environment.clone(), id: self.id, phase, addresses, apps, workloads, consumers, unrenewed, unsupported }
    }

    fn settled(&self, state: &Snapshot) -> Snapshot {
        let (mut state, address) = (state.clone(), environment_address());
        let mut record = state.record(&address).cloned().unwrap_or_default();
        self.clone().place(&mut record);
        state.settle(&address, record);
        state
    }

    fn returned(self, state: &Snapshot) -> Self {
        let (phase, moved) = match self.progress.phase {
            Phase::Issuing => (Phase::Withdrawing, self.credentials.services.iter().flat_map(|service| service.hosts(state)).cloned().collect()),
            Phase::Moving | Phase::Retiring | Phase::Complete | Phase::Returning | Phase::Withdrawing | Phase::Withdrawn => (Phase::Returning, BTreeSet::new()),
        };
        Self { progress: PhaseProgress { phase, interrupted: BTreeSet::new(), moved, ..self.progress }, ..self }
    }

    // --- [SELECTION]

    fn continued(state: &Snapshot, environment: &Name, Requested { addresses: selected, id, withdraw, .. }: &Requested) -> Result<Option<Self>, DeploymentError> {
        let refused = |reason: String| DeploymentError::Destination { name: environment.to_string(), reason };
        let previous = Self::recorded(state);
        let rotation = match id {
            Some(requested) => Some(previous.filter(|recorded| recorded.id == *requested).ok_or_else(|| refused(format!("holds no rotation {requested}")))?),
            None => previous.filter(|recorded| recorded.progress.phase.is_open()),
        };
        match rotation {
            None if *withdraw => Err(refused("holds no open rotation to withdraw".to_owned())),
            Some(open) if *withdraw && matches!(open.progress.phase, Phase::Retiring | Phase::Complete) =>
                Err(refused(format!("rotation {} has started to end the former logins. Finish it with `rotate {environment} --apply`", open.id))),
            Some(open) if !selected.is_empty() && *selected != open.work.requested =>
                Err(refused(format!("rotation {} of other addresses is open. Repeat `rotate {environment}` without addresses to continue it", open.id))),
            rotation => Ok(rotation),
        }
    }

    async fn begin(run: &Run, operator: &Operator<'_>, (document, named): (&Document, &Environment), state: &Snapshot, selected: BTreeSet<Address>) -> Result<Self, DeploymentError> {
        DeploymentError::all(state.rollouts().map(|(app, request, stage)| refused(&Address::from(&app), rolling(request, stage))))?;
        let replaced = state.replaced().filter(|machine| selects(&selected, machine));
        DeploymentError::all(replaced.map(|machine| refused(&machine, "gets a new server, which knows its present login. Rotate that once the replacement has ended")))?;
        let refused = |reason: &str| DeploymentError::Destination { name: named.id.name().to_string(), reason: reason.to_owned() };
        state.releases.pending().is_none().ok_or_else(|| refused("finish the pending release before starting a credential rotation"))?;
        state.require_idle(named.id.name(), None)?;
        restoration::unfinished(state)
            .is_none()
            .ok_or_else(|| refused("finish the open restore of a hosted database server with `apply`, or give it up with `backup restore --withdraw`, before starting a credential rotation"))?;
        run.bounded(async || Self::prepare(run, operator, (document, named), state, selected).await).await
    }

    // --- [PROGRESS]

    async fn advance(run: &Run, operator: &Operator<'_>, (document, named): (&Document, &Environment), claim: &Claim) -> Result<Option<Awaited>, DeploymentError> {
        loop {
            let state = claim.current().await?;
            let (rotation, away) = (Self::recorded(&state).ok_or(Self::ABSENT)?, OutOfService::of(&state, named));
            tracing::info!(environment = %named.id.name(), id = %rotation.id, phase = %rotation.progress.phase, "credential rotation");
            let next = match rotation.progress.phase {
                Phase::Issuing => {
                    Self::revise(claim, |rotation| rotation.leave_out(&state, &away)).await?;
                    Box::pin(Self::credentials(Change::Issue, run, operator, named, claim)).await?;
                    Self::follow_writers(claim, &state).await?;
                    Phase::Moving
                }
                phase @ (Phase::Moving | Phase::Returning) => {
                    Box::pin(rotation.reissue(run, operator, named, claim, &away)).await?;
                    Box::pin(rotation.move_apps(run, operator, (document, named), claim)).await?;
                    Box::pin(rotation.move_consumers(run, operator, named, claim, &away)).await?;
                    let state = claim.current().await?;
                    let awaited = Awaited { copies: rotation.draining(&state, &away), ..rotation.awaited(run, operator, named, &state, &away).await? };
                    if !awaited.is_empty() {
                        return Ok(Some(awaited));
                    }
                    if phase == Phase::Moving { Phase::Retiring } else { Phase::Withdrawing }
                }
                Phase::Retiring => {
                    Self::revise(claim, |rotation| rotation.forget_gone(&state, named, &away)).await?;
                    let keyed = Box::pin(authority::change_key(run, claim)).await;
                    let rotation = Self::recorded(&claim.state()).ok_or(Self::ABSENT)?;
                    Box::pin(rotation.reissue(run, operator, named, claim, &away)).await?;
                    Box::pin(rotation.renew_grants(run, operator, named, claim, &away)).await?;
                    Box::pin(rotation.move_consumers(run, operator, named, claim, &away)).await?;
                    rotation.preserve_shared(run, operator, named, (&state, &away), claim).await?;
                    Box::pin(Self::credentials(Change::End(Direction::Forward), run, operator, named, claim)).await?;
                    Box::pin(meshes::change_keys(run, operator, named, claim, &away)).await?;
                    keyed?;
                    Phase::Complete
                }
                Phase::Withdrawing => {
                    Self::revise(claim, |rotation| rotation.forget_gone(&state, named, &away)).await?;
                    let rotation = Self::recorded(&claim.state()).ok_or(Self::ABSENT)?;
                    Box::pin(rotation.move_consumers(run, operator, named, claim, &away)).await?;
                    Box::pin(Self::credentials(Change::End(Direction::Back), run, operator, named, claim)).await?;
                    Phase::Withdrawn
                }
                Phase::Complete | Phase::Withdrawn => return Ok(None),
            };
            let current = claim.state();
            let awaited = Self::revise(claim, |rotation| rotation.enter(next, &current, &away)).await?;
            DeploymentError::all(awaited.iter().filter_map(|machine| Some(refused(&Address::from(machine), away.delay(machine.name())?))))?;
        }
    }

    fn leave_out(&mut self, state: &Snapshot, away: &OutOfService) {
        let ReplacedCredentials { services, machines, .. } = &mut self.credentials;
        let exempted = services.extract_if(.., |service| service.writer(state).is_some_and(|machine| away.holds(machine)));
        let exempted = exempted.filter_map(|service| away.exemption(service.writer(state)?.name()).map(|reason| (service.address, reason))).collect::<Vec<_>>();
        let replaced = machines.extract_if(.., |machine, keys| away.holds(machine) || !keys.are_of(state.hosts.get(machine)));
        let replaced = replaced.map(|(machine, _)| (Address::from(&machine), away.exemption(machine.name()).unwrap_or_else(|| "it was replaced and has a key of its own".to_owned())));
        self.progress.unsupported.extend(replaced.chain(exempted));
        self.progress.addresses = &affected(&self.credentials) | &self.work.lent;
    }

    fn forget_gone(&mut self, state: &Snapshot, named: &Environment, away: &OutOfService) {
        let is_there = |machine: &Id<{ Kind::Machine }>| named.machines.iter().any(|declared| declared.id == *machine) && (away.holds(machine) || state.hosts.contains_key(machine));
        self.credentials.services.retain(|service| state.services.instances.contains_key(&service.instance) && service.writer(state).is_none_or(is_there));
        self.credentials.machines.retain(|machine, keys| is_there(machine) && keys.are_of(state.hosts.get(machine)));
    }

    fn enter(&mut self, next: Phase, state: &Snapshot, away: &OutOfService) -> BTreeSet<Id<{ Kind::Machine }>> {
        let Self { progress, credentials: ReplacedCredentials { services, machines, meshes, account_key }, .. } = self;
        if !next.is_open() {
            meshes.clear();
            *account_key = None;
            let keeps_data = |service: &Service| state.services.instances.get(&service.instance).is_some_and(Instance::keeps_data);
            services.retain(|service| service.writer(state).is_some_and(|machine| away.holds(machine)) && keeps_data(service));
            machines.retain(|machine, keys| away.holds(machine) && keys.are_of(state.hosts.get(machine)));
            progress.awaited = services.iter().filter_map(|service| service.writer(state)).chain(machines.keys()).cloned().collect();
        }
        progress.phase = if progress.awaited.is_empty() { next } else { progress.phase };
        progress.awaited.clone()
    }

    // --- [CREDENTIALS]

    async fn preserve_shared(&self, run: &Run, operator: &Operator<'_>, named: &Environment, (state, away): (&Snapshot, &OutOfService), claim: &Claim) -> Result<(), DeploymentError> {
        let ending = self.credentials.machines.iter().filter(|(machine, keys)| !away.holds(machine) && keys.are_of(state.hosts.get(*machine))).collect::<Vec<_>>();
        if ending.is_empty() {
            return Ok(());
        }
        let connections = operator.connections(named);
        let aliases = run.bounded(async || Aliases::read(&connections, state).await).await?;
        let shared = ending.into_iter().filter_map(|(machine, keys)| {
            let reason = aliases.sharing(machine.name(), Some(&keys.successor.user))?;
            Some((machine.clone(), format!("the former key remains authorized because {reason}")))
        });
        let shared = shared.collect::<BTreeMap<_, _>>();
        if shared.is_empty() {
            return Ok(());
        }
        let revising = Self::revise(claim, |rotation| {
            rotation.credentials.machines.retain(|machine, _| !shared.contains_key(machine));
            rotation.progress.unsupported.extend(shared.into_iter().map(|(id, reason)| (Address::from(&id), reason)));
        });
        revising.await
    }

    fn retained(&self, state: &Snapshot) -> BTreeSet<Address> {
        let administered = self.credentials.services.iter().filter(|service| service.administrator.is_some()).filter_map(|service| state.services.instances.get_key_value(&service.instance));
        let replicated = administered.filter(|(_, held)| held.credentials.replication.is_some() || held.credentials.router.is_some());
        replicated.map(|(name, held)| held.address(name)).collect()
    }

    async fn follow_writers(claim: &Claim, state: &Snapshot) -> Result<(), DeploymentError> {
        let has_moved = Self::recorded(state).is_some_and(|rotation| rotation.credentials.services.iter().any(|service| service.has_moved(state)));
        if !has_moved {
            return Ok(());
        }
        Self::revise(claim, |rotation| rotation.credentials.services.iter_mut().for_each(|service| service.issued_at(state))).await
    }

    async fn reissue(&self, run: &Run, operator: &Operator<'_>, named: &Environment, claim: &Claim, away: &OutOfService) -> Result<(), DeploymentError> {
        let (state, connections, recorded) = (claim.state(), operator.connections(named), self.progress.phase.direction());
        let moved = self.credentials.services.iter().filter(|service| service.has_moved(&state)).filter_map(|service| Some((service, service.writer(&state).filter(|machine| !away.holds(machine))?)));
        let issuing = stream::iter(moved).map(async |(service, name)| {
            let machine = declared(named, name)?;
            let docker = claim.fenced(run.bounded(async || connections.docker(machine, &state).await).await?);
            service.on_machine(run, operator, claim, (&docker, name), (Change::Issue, recorded)).await
        });
        let issued = issuing.buffered(run.parallel.get()).collect::<Vec<_>>().await;
        DeploymentError::all(issued.into_iter().filter_map(Result::err))?;
        Self::follow_writers(claim, &state).await
    }

    async fn credentials(change: Change, run: &Run, operator: &Operator<'_>, named: &Environment, claim: &Claim) -> Result<(), DeploymentError> {
        let state = claim.state();
        let ReplacedCredentials { services: replaced, machines: keys, .. } = Self::recorded(&state).ok_or(Self::ABSENT)?.credentials;
        let (connections, away) = (operator.connections(named), OutOfService::of(&state, named));
        let operations = replaced.iter().filter(|service| service.writer(&state).is_none_or(|machine| !away.holds(machine))).filter_map(|service| match &service.destination {
            Destination::Machine(_) => Some(Either::Left((service.writer(&state)?, service))),
            Destination::Hosted { server, password, .. } => Some(Either::Right((service, server.as_ref(), password.as_ref()))),
            Destination::Dormant => None,
        });
        let (local, hosted): (Vec<_>, Vec<_>) = operations.partition_map(core::convert::identity);
        let services = local.into_iter().into_group_map();
        let keys = keys.iter().filter(|(machine, keys)| !away.holds(machine) && keys.are_of(state.hosts.get(*machine))).collect::<BTreeMap<_, _>>();
        let machines = services.keys().chain(keys.keys()).copied().collect::<BTreeSet<_>>();
        let changing = stream::iter(machines).map(async |name| {
            let machine = declared(named, name)?;
            let opened = run
                .bounded(async || {
                    let client = connections.client(machine, &state).await?;
                    if let Some(keys) = keys.get(name) {
                        claim.admit().await?;
                        keys.change(machine, &client, &connections, &state, change).await?;
                    }
                    Ok::<_, DeploymentError>(client)
                })
                .await?;
            let Some(jobs) = services.get(name) else { return Ok(()) };
            let docker = claim.fenced(operator.engine(&opened)?);
            for service in jobs {
                service.on_machine(run, operator, claim, (&docker, name), (change, change.recorded())).await?;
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

    async fn renew_grants(&self, run: &Run, operator: &Operator<'_>, named: &Environment, claim: &Claim, away: &OutOfService) -> Result<(), DeploymentError> {
        let (objects, left) = lent(&claim.state(), away, |object| self.work.lent.contains(object));
        let (consumers, failures) = grants::renew((run, operator, named, claim), &objects, self.id).await?;
        Self::revise(claim, |rotation| {
            rotation.progress.consumers = consumers;
            rotation.progress.unrenewed = failures.iter().map(|failure| Report::new(failure).to_string()).collect();
            rotation.progress.unsupported.extend(left);
        })
        .await
    }

    async fn move_consumers(&self, run: &Run, operator: &Operator<'_>, named: &Environment, claim: &Claim, away: &OutOfService) -> Result<(), DeploymentError> {
        let is_declared = |host: &Id<{ Kind::Machine }>| named.machines.iter().any(|machine| machine.id == *host);
        let is_waiting = |host: &&Id<{ Kind::Machine }>| !away.holds(host) && !self.progress.moved.contains(*host) && is_declared(host);
        let state = claim.state();
        let hosts = self.credentials.services.iter().flat_map(|service| service.hosts(&state).filter(is_waiting).map(move |host| (host, service))).into_group_map();
        if hosts.is_empty() {
            return Ok(());
        }
        let moving = stream::iter(hosts).map(async |(host, services)| {
            administrators::move_host(operator, named, claim, host, &services).await?;
            Ok::<_, DeploymentError>(host.clone())
        });
        let outcomes = run.bounded(async || Ok::<_, DeploymentError>(moving.buffer_unordered(run.parallel.get()).collect::<Vec<_>>().await)).await?;
        let (moved, failures): (Vec<_>, Vec<_>) = outcomes.into_iter().partition_result();
        Self::revise(claim, |rotation| rotation.progress.moved.extend(moved)).await?;
        DeploymentError::all(failures)
    }

    async fn awaited(&self, run: &Run, operator: &Operator<'_>, named: &Environment, state: &Snapshot, away: &OutOfService) -> Result<Awaited, DeploymentError> {
        let backups = administrators::running_backups(run, operator, named, state, (&self.credentials.services, away)).await?;
        if !self.credentials.services.iter().any(Service::has_clients) {
            return Ok(Awaited { runs: BTreeSet::new(), backups, copies: BTreeSet::new() });
        }
        let reading = run.bounded(async || {
            let pending = crate::application::workloads::pending(operator.store().await?, named.id.name(), |workload, credentials| {
                let is_gone = workload.target.as_ref().and_then(ComputeTarget::try_as_machine_ref).is_some_and(|machine| away.holds(machine));
                (!is_gone && Usage::of(credentials, state, &self.credentials.services) == Usage::Former).then(|| AwaitedRun { workload: workload.workload.clone(), id: workload.id })
            });
            Ok::<_, DeploymentError>(pending.await?)
        });
        Ok(Awaited { runs: reading.await?, backups, copies: BTreeSet::new() })
    }

    fn rolling(&self, state: &Snapshot) -> BTreeMap<Address, String> {
        let replaces_version = |app: &Id<{ Kind::App }>| {
            let (_, Versions { candidate, stable }) = state.versions(app);
            candidate.map(|version| version.contents.identity) != stable.map(|version| version.contents.identity)
        };
        let others = state.rollouts().filter(|(app, ..)| self.work.apps.contains(app) && replaces_version(app));
        others.map(|(app, request, stage)| (Address::from(&app), rolling(request, stage))).collect()
    }

    async fn release<T>(
        &self,
        run: &Run,
        operator: &Operator<'_>,
        (document, named): (&Document, &Environment),
        (state, expected): (&Snapshot, Option<&Snapshot>),
        work: impl AsyncFnOnce(Proposal<'_>) -> Result<T, DeploymentError>,
    ) -> Result<Option<T>, DeploymentError> {
        let roots = self.work.apps.iter().map(Address::from).chain(self.work.workloads.iter().cloned()).collect::<BTreeSet<_>>();
        if roots.is_empty() {
            return Ok(None);
        }
        let releases = state.running();
        let (mut document, contents) =
            (!releases.is_empty()).then(|| rollback::declared(document, named.id.name(), state, &releases, None)).transpose()?.unwrap_or_else(|| (document.clone(), BTreeMap::new()));
        if self.work.workloads.iter().any(|address| address.kind() == Kind::Container) {
            let retained = document.environments.iter_mut().find(|held| held.id == named.id).ok_or_else(|| rollback::RestoreError::Changed(named.id.name().clone()))?;
            rollback::pin_containers(state, retained)?;
        }
        let proposal = Proposal::restoring(run, &document, named.id.name(), operator.host, &contents, &self.work.apps, Review::Rotation(&roots, expected)).await?;
        work(proposal).await.map(Some)
    }

    async fn move_apps(&self, run: &Run, operator: &Operator<'_>, (document, named): (&Document, &Environment), claim: &Claim) -> Result<(), DeploymentError> {
        let state = claim.state();
        let apps = self.work.apps.iter().map(|app| Address::from(app).child(Segment::Release));
        let consumers = apps.chain(self.work.workloads.iter().cloned());
        let outstanding = |current: &Snapshot| {
            let unmoved = consumers.clone().filter_map(|address| {
                let reason = match current.record(&address).and_then(|record| record.current.as_ref()) {
                    None => "its credential change has no recorded release",
                    Some(committed) if committed.work.credentials().is_some_and(|held| Usage::of(held, current, &self.credentials.services) == Usage::Former) =>
                        "its recorded workload still needs the replacement credential",
                    Some(_) => return None,
                };
                Some(refused(&address, reason))
            });
            unmoved.collect::<Vec<_>>()
        };
        if state.releases.pending().is_none() && outstanding(&state).is_empty() {
            return Ok(());
        }
        DeploymentError::all(self.rolling(&state).into_iter().map(|(app, reason)| refused(&app, reason)))?;
        let releasing = self.release(run, operator, (document, named), (&state, None), async |proposal: Proposal<'_>| {
            let refusals = plan::refusals(proposal.report(), named, |address| self.progress.interrupted.contains(address));
            DeploymentError::all(refusals.into_iter().map(|(address, reason)| refused(&address, reason)))?;
            proposal.apply_claimed(run, claim).await
        });
        let Some(applied) = Box::pin(releasing).await? else { return Ok(()) };
        let withheld = applied.outcome.withheld().map(|(address, needs)| refused(address, waiting(needs).to_string())).collect::<Vec<_>>();
        DeploymentError::all(applied.outcome.into_errors().chain(withheld))?;
        DeploymentError::all(outstanding(&claim.state()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn recorded(state: &Snapshot, environment: &Name) -> Option<Rotated> { OpenRotation::recorded(state).map(|rotation| rotation.receipt(environment)) }

fn lent(state: &Snapshot, away: &OutOfService, includes: impl Fn(&Address) -> bool) -> (BTreeSet<Address>, BTreeMap<Address, String>) {
    let issued = state.grants.iter().filter(|(_, grant)| grant.leases().any(|(.., lease)| !lease.logins.is_empty()));
    let served = issued.filter_map(|(object, _)| Some((object, state.services.home(object)?.0)));
    served.filter(|(object, instance)| includes(object) || includes(&state.services.address(instance))).partition_map(|(object, instance)| {
        let machine = state.writer(instance).ok().and_then(|server| server.machine);
        match machine.and_then(|machine| away.exemption(machine.name())) {
            Some(reason) => Either::Right((object.clone(), reason)),
            None => Either::Left(object.clone()),
        }
    })
}

fn rolling(request: &Request<Infrastructure>, stage: &RolloutStage) -> String {
    format!(
        "still changes its version, and new logins would send it back: {}. Let it complete, pass its step with `release continue`, or take it back with `release abort`, and rotate again",
        OpenRollout::new(request, stage)
    )
}

fn declared<'environment>(named: &'environment Environment, machine: &Id<{ Kind::Machine }>) -> Result<&'environment Machine, DeploymentError> {
    named.machines.iter().find(|declared| declared.id == *machine).ok_or_else(|| refused(&Address::from(machine), "it is absent from the recorded environment"))
}

fn affected(ReplacedCredentials { services, machines, meshes, account_key }: &ReplacedCredentials) -> BTreeSet<Address> {
    let members = meshes.iter().flat_map(|(mesh, members)| members.keys().map(|machine| machine_address(machine.name(), Some(Segment::Mesh(*mesh)))));
    services.iter().flat_map(Service::owners).cloned().chain(machines.keys().map(Address::from)).chain(members).chain(account_key.iter().map(|_| account_address())).collect()
}

fn selects(requested: &BTreeSet<Address>, address: &Address) -> bool { requested.is_empty() || requested.iter().any(|wanted| wanted.contains(address)) }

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
    let (state, rotation) = match OpenRotation::continued(&state, environment, &requested)? {
        Some(rotation) if requested.returns(rotation.progress.phase) => {
            let returned = rotation.returned(&state);
            (Cow::Owned(returned.settled(&state)), returned)
        }
        Some(rotation) => (Cow::Borrowed(&state), rotation),
        None => (Cow::Borrowed(&state), Box::pin(OpenRotation::begin(run, &operator, (&deployed, recorded), &state, requested.addresses)).await?),
    };
    Box::pin(Plan::new(run, &operator, (&deployed, recorded), &state, &rotation, requested.interrupt)).await
}

async fn attempt(
    run: &Run,
    operator: &Operator<'_>,
    (document, named): (&Document, &Environment),
    claim: &Claim,
    requested: Requested,
) -> Result<(Rotated, Result<Option<Awaited>, DeploymentError>), DeploymentError> {
    let (state, environment) = (claim.state(), named.id.name());
    let open = OpenRotation::continued(&state, environment, &requested)?;
    if let Some(ended) = open.as_ref().filter(|rotation| !rotation.progress.phase.is_open()) {
        return Ok((ended.clone().receipt(environment), Ok(None)));
    }
    let deployed = deployed(document, named, &state);
    let recorded = crate::definition::target::environment(&deployed, environment)?;
    let planned = async |state: &Snapshot, rotation: &OpenRotation| {
        let plan = Box::pin(Plan::new(run, operator, (&deployed, recorded), state, rotation, requested.interrupt)).await?;
        DeploymentError::all(plan.failures()).map(|()| plan.interrupted())
    };
    match open {
        Some(rotation) if requested.returns(rotation.progress.phase) => {
            let mut returned = rotation.returned(&state);
            returned.progress.interrupted = planned(&returned.settled(&state), &returned).await?;
            returned.save(claim).await?;
        }
        Some(rotation) if requested.interrupt => {
            let interrupted = planned(&state, &rotation).await?;
            OpenRotation::revise(claim, |rotation| rotation.progress.interrupted.extend(interrupted)).await?;
        }
        Some(_) => (),
        None => {
            let mut began = Box::pin(OpenRotation::begin(run, operator, (&deployed, recorded), &state, requested.addresses.clone())).await?;
            began.progress.interrupted = planned(&state, &began).await?;
            began.save(claim).await?;
        }
    }
    let advanced = Box::pin(OpenRotation::advance(run, operator, (&deployed, recorded), claim)).await;
    let rotation = OpenRotation::recorded(&claim.state()).ok_or(OpenRotation::ABSENT)?.receipt(environment);
    Ok((rotation, advanced))
}

pub async fn rotate(run: &Run, document: &Document, host: &Host, environment: &Name, requested: Requested) -> Result<(Rotated, Option<DeploymentError>), DeploymentError> {
    let named = crate::definition::target::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host);
    let attempting = async |requested: Requested| {
        operator.claimed(run, environment_scope(), format_args!("rotate {environment}"), async |claim| Box::pin(attempt(run, &operator, (document, named), claim, requested)).await).await
    };
    let mut attempted = attempting(requested).await?;
    while let (Rotated { id, .. }, Ok(Some(awaited))) = &attempted {
        let (id, ended) = (*id, Box::pin(awaited.end(run, &operator, named)).await);
        match ended {
            Ok(()) => attempted = attempting(Requested { id: Some(id), ..Requested::default() }).await?,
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
pub(crate) use services::end_former_logins;
