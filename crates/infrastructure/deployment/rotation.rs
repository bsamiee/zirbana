use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::{
    StreamExt, TryStreamExt,
    future::{OptionFuture, join},
    stream,
};
use itertools::Itertools;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::{Document, Rename, Renames};
use zirbana::reference::{Address, Kind, Segment};
use zirbana_provisioning::graph::{Action, Interruption};
use zirbana_ssh::authentication::Auth;
use zirbana_state::{Scope, StateFailure};

use self::administrators::Administrator;
use self::services::Service;
use self::ssh::Keys;
use crate::DeploymentError;
use crate::host::{Host, Run};
use crate::machines::connections::{peers, principal};
use crate::operator::Operator;
use crate::plan::{Apps, Proposal, Review};
use crate::rollback;
use crate::state::renames::rekey;
use crate::state::{Claim, Snapshot};
use crate::storage::refused;

mod administrators;
mod services;
mod ssh;

pub(crate) use services::{Generation, generations, workload_generations};
pub(crate) use ssh::ManagedKey;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum Phase {
    Issuing,
    Moving,
    Retiring,
    Complete,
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
    pub(crate) id: Uuid,
    pub(crate) phase: Phase,
    requested: BTreeSet<Address>,
    addresses: BTreeSet<Address>,
    apps: Apps,
    #[serde(default)]
    workloads: BTreeSet<Address>,
    services: Vec<Service>,
    #[serde(default)]
    administrators: Vec<Administrator>,
    machines: BTreeMap<Name, Keys>,
    unsupported: BTreeMap<Address, String>,
}

pub(crate) fn ensure_idle(state: &Snapshot, environment: &Name) -> Result<(), DeploymentError> {
    let active = state.rotation.as_ref().filter(|held| held.phase != Phase::Complete);
    active.map_or(Ok(()), |held| {
        Err(DeploymentError::Destination { name: environment.to_string(), reason: format!("finish the active credential rotation with `rotate {environment} --id {}`", held.id) })
    })
}

pub async fn rotate(run: &Run, document: &Document, host: &Host, environment: &Name, selected: BTreeSet<Address>, id: Option<Uuid>) -> Result<(Rotated, Option<DeploymentError>), DeploymentError> {
    let named = crate::plan::environment(document, environment)?;
    let connection = Operator::connecting(run, document, Some(named), host);
    connection
        .claimed(run, Scope::everything(), format_args!("rotate {environment}"), async |claim| {
            let state = claim.state();
            let refused = |reason: String| DeploymentError::Destination { name: environment.to_string(), reason };
            let focused = match (state.rotation.as_deref(), id) {
                (Some(held), Some(requested)) if held.id == requested => Some(held),
                (_, Some(requested)) => return Err(refused(format!("holds no rotation {requested}"))),
                (Some(held), None) if held.phase != Phase::Complete => Some(held),
                (None | Some(_), None) => None,
            };
            let mut deployed = document.clone();
            if let Some(held) = state.declared.as_deref()
                && let Some(recorded) = deployed.environments.iter_mut().find(|candidate| candidate.id == named.id)
            {
                *recorded = Environment { preview: named.preview, preview_routes: named.preview_routes.clone(), ..held.clone() };
            }
            let recorded = crate::plan::environment(&deployed, environment)?;
            let operator = Operator::connecting(run, &deployed, Some(recorded), host);
            let mut rotation = match focused {
                Some(held) if selected.is_empty() || selected == held.requested => held.clone(),
                Some(held) => return Err(refused(format!("rotation {} is already in progress with another selection", held.id))),
                None => {
                    state.pending().is_none().ok_or_else(|| refused("finish the pending release before starting a credential rotation".to_owned()))?;
                    crate::continuity::service_restore::ensure_idle(&state)?;
                    crate::continuity::data::ensure_idle(&state)?;
                    crate::continuity::lost_machine::ready(&state, recorded)?;
                    crate::continuity::lost_machine::awaiting(&state)?.is_empty().ok_or_else(|| refused("finish restoring the lost machine before rotating credentials".to_owned()))?;
                    let began = Box::pin(Rotation::prepare(run, &operator, recorded, &state, selected)).await?;
                    claim
                        .update(|next| {
                            next.rotation = Some(Box::new(began.clone()));
                            began.publish(next, began.phase)
                        })
                        .await?;
                    began
                }
            };
            tracing::info!(%environment, id = %rotation.id, phase = %rotation.phase, "credential rotation");
            rotation.unsupported.iter().for_each(|(address, reason)| tracing::warn!(%address, %reason, "credential rotation requires its supplier"));
            let failure = Box::pin(rotation.advance(run, &operator, recorded, claim)).await.err();
            let saved = claim.state();
            let receipt = saved.rotation.as_deref().unwrap_or(&rotation).receipt(environment);
            Ok((receipt, failure))
        })
        .await
}

impl Rotation {
    pub(crate) fn renamed(self, renames: &Renames) -> Result<Self, StateFailure> {
        Ok(Self {
            requested: self.requested.renamed(renames),
            addresses: self.addresses.renamed(renames),
            apps: self.apps.renamed(renames),
            workloads: self.workloads.renamed(renames),
            services: self.services.renamed(renames),
            administrators: self.administrators.renamed(renames),
            machines: rekey(self.machines, |name| renames.name::<{ Kind::Machine }>(name))?,
            unsupported: rekey(self.unsupported, |address| address.renamed(renames))?,
            ..self
        })
    }

    async fn prepare(run: &Run, operator: &Operator<'_>, named: &Environment, state: &Snapshot, requested: BTreeSet<Address>) -> Result<Self, DeploymentError> {
        let releases = if state.is_stopped() { BTreeMap::new() } else { state.running() };
        let includes = |address: &Address| requested.is_empty() || requested.iter().any(|wanted| wanted.contains(address));
        let all_machines = named.machines.iter().filter(|machine| includes(&Address::from(&machine.id))).filter_map(|machine| Some((machine, state.hosts.get(machine.id.name())?))).collect::<Vec<_>>();
        let peers = OptionFuture::from(
            (!all_machines.is_empty())
                .then_some(async { Ok::<_, DeploymentError>(peers(operator.store().await?, named.id.name(), run.parallel).await.map_err(|error| Report::new(error).to_string())) }),
        )
        .await
        .transpose()?
        .unwrap_or(Ok(Vec::new()));
        let connections = operator.connections(named);
        let opening = stream::iter(all_machines).map(async |(machine, host)| {
            if let Some(reason) = connections.shared(state, peers.as_deref(), machine, host, principal(machine).as_ref()) {
                return Ok(Err((Address::from(&machine.id), reason)));
            }
            let opened = connections.client(machine, state).await?;
            let auth = connections.login(machine, state).await?;
            let private = match auth {
                Auth::Key(_) => Some(connections.key(machine, state).await?.clone()),
                _ => None,
            };
            let mut keys = Keys::generate(machine, &opened, &auth, private)?;
            let unsupported = keys.authorization(machine, &opened, operator, state).await?;
            Ok::<_, DeploymentError>(match unsupported {
                None => Ok((machine.id.name().clone(), keys)),
                Some(reason) => Err((Address::from(&machine.id), reason.to_owned())),
            })
        });
        let (machines, unsupported_keys): (BTreeMap<_, _>, BTreeMap<_, _>) = opening.buffered(run.parallel.get()).try_collect::<Vec<_>>().await?.into_iter().partition_result();
        let certificates = machines
            .iter()
            .filter(|(_, keys)| keys.has_external_certificate())
            .map(|(name, _)| (Address::from(Segment::Machine(name.clone())), "its certificate issuer owns revocation of the original login".to_owned()));
        let only_machines = !requested.is_empty() && requested.iter().all(|address| matches!(address.segments(), [Segment::Machine(_)]));
        let (services, apps, workloads, unserved) = match (only_machines, releases.is_empty()) {
            (true, _) => (Vec::new(), Apps::default(), BTreeSet::new(), BTreeMap::new()),
            (false, true) => services::discover(run, operator, (operator.document, named, &releases), named, state, &requested).await?,
            (false, false) => {
                let (restored, _) = rollback::declared(operator.document, named.id.name(), state, &releases, None)?;
                let definition = crate::plan::environment(&restored, named.id.name())?;
                services::discover(run, operator, (&restored, definition, &releases), named, state, &requested).await?
            }
        };
        let (administrators, external) = administrators::discover(run, operator, named, state, &requested).await?;
        let unsupported = certificates.chain(unsupported_keys).chain(unserved).chain(external).collect::<BTreeMap<_, _>>();
        let addresses = services
            .iter()
            .flat_map(|service| service.owners.iter().cloned())
            .chain(machines.keys().map(|name| Segment::Machine(name.clone()).into()))
            .chain(administrators.iter().map(|job| job.address.clone()))
            .collect::<BTreeSet<_>>();
        let instances = services.iter().map(|service| state.services.address(&service.instance));
        let known = addresses.iter().chain(unsupported.keys()).cloned().chain(instances).collect::<BTreeSet<_>>();
        let missing = requested.iter().filter(|wanted| known.iter().all(|address| !wanted.contains(address)));
        DeploymentError::all(missing.map(|address| refused(address, "matches no resource with recorded credentials")))?;
        let phase = if addresses.is_empty() { Phase::Complete } else { Phase::Issuing };
        Ok(Self { id: Uuid::new_v4(), phase, requested, addresses, apps, workloads, services, administrators, machines, unsupported })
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

    async fn advance(&mut self, run: &Run, operator: &Operator<'_>, named: &Environment, claim: &Claim) -> Result<(), DeploymentError> {
        if self.phase == Phase::Issuing {
            run.bounded(async || Box::pin(self.credentials(run, operator, named, claim, false)).await).await?;
            claim.update(|state| self.publish(state, Phase::Moving)).await?;
        }
        if matches!(self.phase, Phase::Issuing | Phase::Moving) {
            Box::pin(self.move_apps(run, operator, named, claim)).await?;
            let hosted = self.services.iter().filter_map(Service::hosted).collect();
            Box::pin(administrators::move_consumers(run, operator, named, claim, &self.administrators, &hosted)).await?;
            if !self.services.is_empty() {
                let state = claim.state();
                let waiting = crate::workloads::pending(operator.store().await?, named.id.name(), |workload, credentials| {
                    credentials.iter().any(|credential| credential.superseded(&state, self.id)).then(|| (workload.workload.clone(), workload.id))
                })
                .await?;
                DeploymentError::all(waiting.into_iter().map(|(address, id)| refused(&address, format!("run {id} still uses a former login. Resume rotation {} once it finishes", self.id))))?;
            }
            claim.update(|state| self.publish(state, Phase::Retiring)).await?;
        }
        if self.phase != Phase::Complete {
            if !self.machines.is_empty() {
                let state = claim.state();
                let connections = operator.connections(named);
                let peers = peers(operator.store().await?, named.id.name(), run.parallel).await?;
                for machine in &named.machines {
                    let name = machine.id.name();
                    let Some(keys) = self.machines.get(name) else { continue };
                    let host = state.hosts.get(name).ok_or_else(|| refused(&Address::from(&machine.id), "its recorded SSH host key is absent"))?;
                    if let Some(reason) = connections.shared(&state, Ok(&peers), machine, host, Some(&keys.successor.user)) {
                        drop(self.machines.remove(name));
                        drop(self.unsupported.insert(Address::from(&machine.id), format!("the former key remains authorized because {reason}")));
                    }
                }
            }
            run.bounded(async || Box::pin(self.credentials(run, operator, named, claim, true)).await).await?;
            claim.update(|state| self.publish(state, Phase::Complete)).await?;
        }
        Ok(())
    }

    fn publish(&self, state: &mut Snapshot, phase: Phase) -> Result<(), DeploymentError> {
        let rotation = state.rotation.as_deref_mut().ok_or(DeploymentError::Unresolved("the rotation is absent from the deployment record"))?;
        rotation.phase = phase;
        match phase {
            Phase::Moving => state.ssh_keys.extend(rotation.machines.iter().map(|(name, keys)| (name.clone(), keys.successor.clone()))),
            Phase::Complete => {
                rotation.unsupported.clone_from(&self.unsupported);
                rotation.services.clear();
                rotation.administrators.clear();
                rotation.machines.clear();
            }
            _ => (),
        }
        for service in &rotation.services {
            let held = state.services.instances.get_mut(&service.instance).ok_or_else(|| zirbana_placement::PlanError::unrecorded(&service.instance))?;
            match phase {
                Phase::Issuing => service.overlap(held),
                Phase::Moving => service.activate(held, rotation.id),
                Phase::Retiring => service.withdrawing(held),
                Phase::Complete => (),
            }
        }
        for job in &rotation.administrators {
            let held = state.services.instances.get_mut(&job.instance).ok_or_else(|| zirbana_placement::PlanError::unrecorded(&job.instance))?;
            match phase {
                Phase::Moving => job.activate(held),
                Phase::Retiring => job.withdrawing(held),
                _ => (),
            }
        }
        Ok(())
    }

    async fn credentials(&self, run: &Run, operator: &Operator<'_>, named: &Environment, claim: &Claim, retiring: bool) -> Result<(), DeploymentError> {
        let state = claim.state();
        let connections = operator.connections(named);
        let batches = self.services.chunk_by(|left, right| left.instance == right.instance);
        let services = batches.filter_map(|jobs| Some((jobs.first()?.machine.as_ref(), jobs))).into_group_map();
        let administrators = self.administrators.iter().filter_map(|job| Some((job.machine.as_ref()?, job))).into_group_map();
        let machines = services.keys().copied().flatten().chain(administrators.keys().copied()).chain(self.machines.keys()).collect::<BTreeSet<_>>();
        let changing = stream::iter(machines).map(async |name| {
            let address = Address::from(Segment::Machine(name.clone()));
            let machine = named.machines.iter().find(|machine| machine.id.name() == name).ok_or_else(|| refused(&address, "it is absent from the recorded environment"))?;
            let opened = connections.client(machine, &state).await?;
            if let Some(keys) = self.machines.get(name) {
                claim.admit().await?;
                if retiring {
                    keys.retire(machine, &opened, operator, &state).await?;
                } else {
                    keys.issue(machine, &opened, operator, &state).await?;
                }
            }
            if services.contains_key(&Some(name)) || administrators.contains_key(name) {
                let docker = claim.fenced(zirbana_docker::Docker::connect(zirbana_docker::Host::from(&opened))?);
                let jobs = administrators.get(name).into_iter().flatten();
                for job in jobs.clone().filter(|_| !retiring) {
                    job.change(run, operator, claim, &docker, retiring).await?;
                }
                for batch in services.get(&Some(name)).into_iter().flatten() {
                    Service::change(batch, run, operator, claim, Some(&docker), retiring).await?;
                }
                for job in jobs.filter(|_| retiring) {
                    job.change(run, operator, claim, &docker, retiring).await?;
                }
            }
            Ok(())
        });
        let external = async {
            for administrator in self.administrators.iter().filter(|job| retiring && job.machine.is_none()) {
                administrator.change_hosted(run, operator, claim).await?;
            }
            for batch in services.get(&None).into_iter().flatten() {
                Service::change(batch, run, operator, claim, None, retiring).await?;
            }
            Ok::<_, DeploymentError>(())
        };
        let (hosts, providers) = join(changing.buffered(run.parallel.get()).collect::<Vec<_>>(), external).await;
        DeploymentError::all(hosts.into_iter().chain([providers]).filter_map(Result::err))
    }

    async fn move_apps(&self, run: &Run, operator: &Operator<'_>, named: &Environment, claim: &Claim) -> Result<(), DeploymentError> {
        if self.apps.is_empty() && self.workloads.is_empty() {
            return Ok(());
        }
        let state = claim.state();
        let releases = state.running();
        let roots = self.apps.iter().map(Address::from).chain(self.workloads.iter().cloned()).collect::<BTreeSet<_>>();
        let waiting = |current: &Snapshot| {
            roots
                .iter()
                .filter_map(|root| {
                    let address = match root.kind() {
                        Kind::App => root.child(Segment::Release),
                        _ => root.clone(),
                    };
                    let Some(committed) = current.record(&address).and_then(|record| record.standing.as_ref()) else {
                        return Some(refused(&address, "its credential change has no recorded release"));
                    };
                    match Generation::of(&committed.work) {
                        Ok(held) if held.is_empty() || held.iter().any(|credential| credential.superseded(current, self.id)) =>
                            Some(refused(&address, "its recorded workload still needs the replacement credential")),
                        Ok(_) => None,
                        Err(error) => Some(error),
                    }
                })
                .collect::<Vec<_>>()
        };
        if state.pending().is_none() && waiting(&state).is_empty() {
            return Ok(());
        }
        let (document, contents) = (!releases.is_empty())
            .then(|| rollback::declared(operator.document, named.id.name(), &state, &releases, None))
            .transpose()?
            .unwrap_or_else(|| (operator.document.clone(), BTreeMap::new()));
        let proposal = Proposal::restoring(run, &document, named.id.name(), operator.host, &contents, &self.apps, Review::Rotation(&roots)).await?;
        let changes = proposal.report().changes.iter().flat_map(|graph| graph.changes());
        let disruptive = changes.filter(|change| {
            let infrastructure = matches!(change.address.segments(), [Segment::Machine(_) | Segment::Instance(_), Segment::Runtime]);
            let stops = matches!(change.address.segments(), [Segment::App(_), Segment::Process(_)] | [Segment::Container(_)]) && change.interruption == Interruption::Service;
            stops || infrastructure && matches!(change.action, Action::Create | Action::Replace | Action::Remove)
        });
        DeploymentError::all(disruptive.map(|change| refused(&change.address, "its release requires a service interruption")))?;
        let applied = proposal.apply_claimed(run, claim).await?;
        DeploymentError::all(applied.outcome.failures)?;
        applied.outcome.withheld.is_empty().ok_or(DeploymentError::Unresolved("credential consumers are still moving"))?;
        DeploymentError::all(waiting(&claim.state()))
    }
}
