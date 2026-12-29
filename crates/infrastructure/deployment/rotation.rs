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
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::{Document, Rename, Renames};
use zirbana::reference::{Address, Kind, Segment};
use zirbana_provisioning::graph::{Action, Interruption};
use zirbana_state::{Scope, StateFailure};

use self::services::{Destination, Service, Usage};
use self::ssh::Keys;
use crate::DeploymentError;
use crate::host::{Host, Run};
use crate::machines::connections::enrolled_user;
use crate::operator::Operator;
use crate::plan::{Apps, Proposal, Review};
use crate::rollback;
use crate::state::renames::rekey;
use crate::state::{Claim, Snapshot};
use crate::storage::refused;

// --- [MODULES] -------------------------------------------------------------------------

mod administrators;
mod services;
mod ssh;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum Phase {
    Issuing,
    Moving,
    Retiring,
    Complete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Issue,
    Retire,
}

impl Change {
    fn recorded<T>(self, prior: T, next: T) -> T {
        match self {
            Self::Issue => prior,
            Self::Retire => next,
        }
    }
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
}

impl Rotation {
    const ABSENT: DeploymentError = DeploymentError::Unresolved("the rotation is absent from the deployment record");

    async fn prepare(run: &Run, operator: &Operator<'_>, (document, named): (&Document, &Environment), state: &Snapshot, requested: BTreeSet<Address>) -> Result<Self, DeploymentError> {
        let connections = operator.connections(named);
        let includes = |address: &Address| requested.is_empty() || requested.iter().any(|wanted| wanted.contains(address));
        let mut targets = named.machines.iter().filter(|machine| includes(&Address::from(&machine.id))).filter_map(|machine| Some((machine, state.hosts.get(machine.id.name())?))).peekable();
        let store = operator.store().await?;
        let peers = OptionFuture::from(targets.peek().map(|_| connections.peers(store))).await.transpose().map(Option::unwrap_or_default).map_err(|error| Report::new(error).to_string());
        let opening = stream::iter(targets).map(async |(machine, host)| {
            let enrolled = enrolled_user(state, machine);
            let shared = |user| connections.shared(state, peers.as_deref(), machine, host, user);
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
        let (services, apps, workloads, unserved) = services::discover(run, operator, document, named, state, &requested).await?;
        let unsupported = certificates.chain(unsupported_keys).chain(unserved).collect::<BTreeMap<_, _>>();
        let addresses = services.iter().flat_map(Service::owners).cloned().chain(machines.keys().map(|name| Segment::Machine(name.clone()).into())).collect::<BTreeSet<_>>();
        let missing = requested.iter().filter(|wanted| {
            !matches!(wanted.segments(), [Segment::App(app)] if apps.contains(app))
                && addresses.iter().chain(unsupported.keys()).all(|address| !wanted.contains(address))
                && !matches!(wanted.segments(), [Segment::Instance(_)] if services.iter().any(|service| wanted.contains(&service.address)))
        });
        DeploymentError::all(missing.map(|address| refused(address, "matches no resource with recorded credentials")))?;
        let phase = if addresses.is_empty() { Phase::Complete } else { Phase::Issuing };
        Ok(Self { id: Uuid::new_v4(), phase, requested, addresses, apps, workloads, services, machines, unsupported })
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
            ..self
        })
    }

    pub(crate) fn progress(&self) -> impl PartialEq + '_ {
        let relays = self.services.iter().map(Service::relay_count).sum::<usize>();
        (self.id, self.phase, &self.unsupported, relays)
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

    // --- [PROGRESS]

    async fn advance(run: &Run, operator: &Operator<'_>, (document, named): (&Document, &Environment), claim: &Claim) -> Result<(), DeploymentError> {
        loop {
            let state = claim.state();
            let rotation = state.rotation.as_deref().ok_or(Self::ABSENT)?;
            tracing::info!(environment = %named.id.name(), id = %rotation.id, phase = %rotation.phase, "credential rotation");
            let next = match rotation.phase {
                Phase::Issuing => {
                    Box::pin(Self::credentials(Change::Issue, run, operator, named, claim)).await?;
                    Phase::Moving
                }
                Phase::Moving => {
                    Box::pin(rotation.move_apps(run, operator, (document, named), claim)).await?;
                    Box::pin(administrators::move_consumers(run, operator, named, claim, &rotation.services)).await?;
                    if rotation.services.iter().any(Service::has_clients) {
                        let current = claim.state();
                        let store = operator.store().await?;
                        let pending = crate::workloads::pending(store, named.id.name(), |workload, credentials| {
                            (Usage::of(credentials, &current, rotation.id) == Usage::Former).then(|| (workload.workload.clone(), workload.id))
                        });
                        let waiting = run.bounded(async || pending.await.map_err(DeploymentError::from)).await?;
                        DeploymentError::all(
                            waiting.into_iter().map(|(address, id)| refused(&address, format!("run {id} still uses a former login. Resume rotation {} once it finishes", rotation.id))),
                        )?;
                    }
                    Phase::Retiring
                }
                Phase::Retiring => {
                    rotation.preserve_shared(run, operator, named, &state, claim).await?;
                    Box::pin(Self::credentials(Change::Retire, run, operator, named, claim)).await?;
                    Phase::Complete
                }
                Phase::Complete => return Ok(()),
            };
            claim.update(|draft| Self::publish(draft, next)).await?;
        }
    }

    fn publish(state: &mut Snapshot, phase: Phase) -> Result<(), DeploymentError> {
        let rotation = state.rotation.as_deref_mut().ok_or(Self::ABSENT)?;
        rotation.phase = phase;
        match phase {
            Phase::Moving => state.ssh_keys.extend(rotation.machines.iter().map(|(name, keys)| (name.clone(), keys.successor.clone()))),
            Phase::Complete => {
                rotation.services.clear();
                rotation.machines.clear();
            }
            Phase::Issuing | Phase::Retiring => (),
        }
        for service in &rotation.services {
            let held = state.services.instances.get_mut(&service.instance).ok_or_else(|| zirbana_placement::PlanError::unrecorded(&service.instance))?;
            service.publish(held, phase, rotation.id);
        }
        Ok(())
    }

    // --- [CREDENTIALS]

    async fn preserve_shared(&self, run: &Run, operator: &Operator<'_>, named: &Environment, state: &Snapshot, claim: &Claim) -> Result<(), DeploymentError> {
        if self.machines.is_empty() {
            return Ok(());
        }
        let connections = operator.connections(named);
        let store = operator.store().await?;
        let peers = run.bounded(async || connections.peers(store).await.map_err(DeploymentError::from)).await?;
        let issued = named.machines.iter().filter_map(|machine| Some((machine, self.machines.get(machine.id.name())?)));
        let shared = issued.filter_map(|(machine, keys)| {
            let Some(host) = state.hosts.get(machine.id.name()) else { return Some(Err(refused(&Address::from(&machine.id), "its recorded SSH host key is absent"))) };
            let reason = connections.shared(state, Ok(&peers), machine, host, Some(&keys.successor.user))?;
            Some(Ok((machine.id.clone(), format!("the former key remains authorized because {reason}"))))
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
                service.hosted(run, operator, claim, server, password, change).await?;
            }
            Ok::<_, DeploymentError>(())
        };
        let (hosts, providers) = join(changing.buffered(run.parallel.get()).collect::<Vec<_>>(), external).await;
        DeploymentError::all(hosts.into_iter().chain([providers]).filter_map(Result::err))
    }

    // --- [CONSUMERS]

    async fn move_apps(&self, run: &Run, operator: &Operator<'_>, (document, named): (&Document, &Environment), claim: &Claim) -> Result<(), DeploymentError> {
        if self.apps.is_empty() && self.workloads.is_empty() {
            return Ok(());
        }
        let state = claim.state();
        let apps = self.apps.iter().map(|app| Address::from(app).child(Segment::Release));
        let consumers = apps.chain(self.workloads.iter().cloned());
        let outstanding = |current: &Snapshot| {
            consumers
                .clone()
                .filter_map(|address| {
                    let Some(committed) = current.record(&address).and_then(|record| record.standing.as_ref()) else {
                        return Some(Ok(refused(&address, "its credential change has no recorded release")));
                    };
                    match Generation::of(&committed.work) {
                        Ok(held) if Usage::of(&held, current, self.id) == Usage::Current => None,
                        Ok(_) => Some(Ok(refused(&address, "its recorded workload still needs the replacement credential"))),
                        Err(error) => Some(Err(error)),
                    }
                })
                .collect::<Result<Vec<_>, _>>()
        };
        if state.pending().is_none() && outstanding(&state)?.is_empty() {
            return Ok(());
        }
        let roots = self.apps.iter().map(Address::from).chain(self.workloads.iter().cloned()).collect::<BTreeSet<_>>();
        let releases = state.running();
        let (mut document, contents) =
            (!releases.is_empty()).then(|| rollback::declared(document, named.id.name(), &state, &releases, None)).transpose()?.unwrap_or_else(|| (document.clone(), BTreeMap::new()));
        if self.workloads.iter().any(|address| address.kind() == Kind::Container) {
            let retained = document.environments.iter_mut().find(|held| held.id == named.id).ok_or_else(|| rollback::RestoreError::Changed(named.id.name().clone()))?;
            rollback::pin_containers(&state, retained)?;
        }
        let proposal = Proposal::restoring(run, &document, named.id.name(), operator.host, &contents, &self.apps, Review::Rotation(&roots)).await?;
        let changes = proposal.report().changes.iter().flat_map(|graph| graph.changes());
        let disruptive = changes.filter(|change| {
            matches!(
                (change.address.segments(), change.action, change.interruption),
                ([Segment::Machine(_) | Segment::Instance(_), Segment::Runtime], Action::Create | Action::Replace | Action::Remove, _)
                    | ([Segment::App(_), Segment::Process(_)] | [Segment::Container(_)], _, Interruption::Service)
            )
        });
        DeploymentError::all(disruptive.map(|change| refused(&change.address, "its release requires a service interruption")))?;
        let applied = proposal.apply_claimed(run, claim).await?;
        DeploymentError::all(applied.outcome.failures)?;
        applied.outcome.withheld.is_empty().ok_or(DeploymentError::Unresolved("credential consumers are still moving"))?;
        DeploymentError::all(outstanding(&claim.state())?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn ensure_idle(state: &Snapshot, environment: &Name) -> Result<(), DeploymentError> {
    let active = state.rotation.as_ref().filter(|held| held.phase != Phase::Complete);
    active.map_or(Ok(()), |held| {
        Err(DeploymentError::Destination { name: environment.to_string(), reason: format!("finish the active credential rotation with `rotate {environment} --id {}`", held.id) })
    })
}

pub async fn rotate(run: &Run, document: &Document, host: &Host, environment: &Name, selected: BTreeSet<Address>, id: Option<Uuid>) -> Result<(Rotated, Option<DeploymentError>), DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host);
    operator
        .claimed(run, Scope::everything(), format_args!("rotate {environment}"), async |claim| {
            let state = claim.state();
            let refused = |reason: String| DeploymentError::Destination { name: environment.to_string(), reason };
            let previous = state.rotation.as_deref();
            let focused = match id {
                Some(requested) => Some(previous.filter(|held| held.id == requested).ok_or_else(|| refused(format!("holds no rotation {requested}")))?),
                None => previous.filter(|held| held.phase != Phase::Complete),
            };
            if let Some(held) = focused {
                let by_id = id.is_some() && selected.is_empty();
                (by_id || selected == held.requested).ok_or_else(|| refused(format!("rotation {} has another selection", held.id)))?;
                if held.phase == Phase::Complete {
                    return Ok((held.receipt(environment), None));
                }
            }
            let mut deployed = Cow::Borrowed(document);
            if let Some(held) = state.declared.as_deref()
                && let Some(recorded) = deployed.to_mut().environments.iter_mut().find(|candidate| candidate.id == named.id)
            {
                *recorded = Environment { secrets: named.secrets.clone(), preview: named.preview, preview_routes: named.preview_routes.clone(), ..held.clone() };
            }
            let recorded = crate::plan::environment(&deployed, environment)?;
            if focused.is_none() {
                state.pending().is_none().ok_or_else(|| refused("finish the pending release before starting a credential rotation".to_owned()))?;
                crate::continuity::service_restore::ensure_idle(&state)?;
                crate::continuity::data::ensure_idle(&state)?;
                crate::continuity::lost_machine::ready(&state, recorded)?;
                crate::continuity::lost_machine::awaiting(&state)?.is_empty().ok_or_else(|| refused("finish restoring the lost machine before rotating credentials".to_owned()))?;
                let began = run.bounded(async || Rotation::prepare(run, &operator, (&deployed, recorded), &state, selected).await).await?;
                claim
                    .update(|next| {
                        let phase = began.phase;
                        next.rotation = Some(Box::new(began));
                        Rotation::publish(next, phase)
                    })
                    .await?;
            }
            let failure = Box::pin(Rotation::advance(run, &operator, (&deployed, recorded), claim)).await.err();
            let rotation = claim.state().rotation.as_deref().ok_or(Rotation::ABSENT)?.receipt(environment);
            rotation.unsupported.iter().for_each(|(address, reason)| tracing::warn!(%address, %reason, "credential rotation requires its supplier"));
            Ok((rotation, failure))
        })
        .await
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use services::{Generation, generations, workload_generations};
pub(crate) use ssh::ManagedKey;
