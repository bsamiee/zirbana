use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use futures::{TryStreamExt, stream};
use ipnet::IpNet;
use tokio::sync::OnceCell;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::machine::Machine;
use zirbana::reference::{Address, Id, Kind};
use zirbana_accounts::{ObjectReference, Supplier};
use zirbana_managed_databases::servers::{Change, Firewall, Server, Source, SourceChange};
use zirbana_state::StateFailure;

use super::admission::observed_egress;
use crate::DeploymentError;
use crate::errors::refused;
use crate::host::Run;
use crate::machines::connections::Connections;
use crate::operator::Operator;
use crate::state::availability::Vacancy;
use crate::state::work::Supplied;
use crate::state::work::servers::{AdmittedMachine, HostedDetails, HostedServer};
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Arrival<'run> {
    connections: Connections<'run>,
    claim: &'run Claim,
    machine: &'run Machine,
    egress: OnceCell<Option<BTreeSet<IpNet>>>,
}

impl<'run> Arrival<'run> {
    pub(crate) fn new(operator: &'run Operator<'run>, claim: &'run Claim, machine: &'run Machine) -> Result<Self, DeploymentError> {
        let environment = operator.environment.ok_or_else(|| refused(&(&machine.id).into(), "belongs to no named environment"))?;
        Ok(Self { connections: operator.connections(environment), claim, machine, egress: OnceCell::new() })
    }

    pub(crate) async fn admit(&self, server: &HostedServer, state: &Snapshot) -> Result<Vacancy, DeploymentError> {
        let egress = async |machine: &Machine| self.egress.get_or_try_init(|| observed_egress(&self.connections, machine, state)).await.cloned();
        match server.admission(self.machine, state.into(), &egress).await? {
            Some(admitted) => self.settle(server, state, Some(admitted)).await,
            None => Ok(Vacancy::Waiting { reason: format!("`{}` cannot admit {}, whose address its supplier does not show yet", server.instance, self.machine.id) }),
        }
    }

    async fn settle(&self, server: &HostedServer, state: &Snapshot, admitted: Option<AdmittedMachine>) -> Result<Vacancy, DeploymentError> {
        let address = server.address();
        if state.outputs::<HostedServer>(&address).is_none_or(|serving| serving.details.machines.get(&self.machine.id) == admitted.as_ref()) {
            return Ok(Vacancy::Ready);
        }
        let command = format!("change what `{}` admits from {}", server.instance, self.machine.id);
        let replaced = self.connections.operator.briefly(self.claim, &address, command, async |claim| self.replace(claim, server, admitted).await).await;
        match replaced.as_ref().err().and_then(DeploymentError::find) {
            Some(held @ StateFailure::Held { .. }) => Ok(Vacancy::Waiting { reason: held.to_string() }),
            _ => {
                replaced?;
                self.claim.current_at(&address).await?;
                Ok(Vacancy::Ready)
            }
        }
    }

    async fn replace(&self, claim: &Claim, server: &HostedServer, admitted: Option<AdmittedMachine>) -> Result<(), DeploymentError> {
        let Self { connections: Connections { operator, environment, .. }, machine: Machine { id, .. }, .. } = self;
        let (address, state) = (server.address(), claim.state());
        let Some(Supplied { object, details: HostedDetails { sources: Some(sources), machines, .. }, .. }) = state.outputs::<HostedServer>(&address) else { return Ok(()) };
        let account = server.account(operator.supplier_accounts().await?).await?;
        let servers = &*account as &dyn Supplier<Server>;
        let arriving = admitted.as_ref().map_or_default(|admitted| admitted.sources.clone());
        let beside = machines.iter().filter(|(other, _)| *other != id).flat_map(|(_, beside)| beside.sources.iter().cloned());
        let needed = server.shared_sources(environment, &state)?.into_iter().chain(beside).chain(arriving.iter().cloned()).collect::<BTreeSet<_>>();
        let former = machines.get(id).map_or_default(|former| &former.sources - &needed);
        let is_shut = servers.capabilities().firewall == Firewall::ShutWithoutSources || !(sources | &arriving).is_subset(&former);
        let leaving = if is_shut { former } else { BTreeSet::new() };
        let changing = change_sources((claim, servers), (&address, object), (&arriving, &leaving), |machines| {
            machines.retain(|other, _| other != id);
            machines.extend(admitted.map(|admitted| (id.clone(), admitted)));
        });
        changing.await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn change_sources(
    (claim, servers): (&Claim, &dyn Supplier<Server>),
    (address, object): (&Address, &ObjectReference),
    (arriving, leaving): (&BTreeSet<Source>, &BTreeSet<Source>),
    record: impl FnOnce(&mut BTreeMap<Id<{ Kind::Machine }>, AdmittedMachine>),
) -> Result<(), DeploymentError> {
    let changes = arriving.iter().map(SourceChange::Admit).chain(leaving.iter().map(SourceChange::Withdraw));
    let changing = stream::iter(changes.map(Ok::<_, DeploymentError>)).try_for_each(async |source| {
        claim.admit().await?;
        servers.settle(object, &Change { sources: Some(source), .. }, Uuid::new_v4(), servers.limits().step).await?;
        Ok(())
    });
    changing.await?;
    let recording = claim.update(|state| {
        if let Some(HostedDetails { sources: Some(sources), machines, .. }) = state.serving_mut(address, object).map(|serving| &mut serving.details) {
            *sources = &(&*sources | arriving) - leaving;
            record(machines);
        }
        Ok(())
    });
    recording.await
}

pub(crate) async fn admit_borrowers(operator: &Operator<'_>, claim: &Claim, environment: &Environment) -> Result<(), DeploymentError> {
    let state = claim.state();
    let admitting = state.hosted_servers().filter(|server| server.lists_machines() && claim.writes(&server.address())).map(async |server| {
        let address = server.address();
        let Some(Supplied { object, details: HostedDetails { sources: Some(sources), .. }, .. }) = state.outputs::<HostedServer>(&address) else { return Ok(()) };
        let arriving = &server.shared_sources(environment, &state)? - sources;
        if arriving.is_empty() {
            return Ok(());
        }
        let account = server.account(operator.supplier_accounts().await?).await?;
        change_sources((claim, &*account), (&address, object), (&arriving, &BTreeSet::new()), |_| ()).await
    });
    DeploymentError::all(join_all(admitting).await.into_iter().filter_map(Result::err))
}

pub(crate) async fn readmit(run: &Run, operator: &Operator<'_>, claim: &Claim, machine: &Machine) -> Result<Vacancy, DeploymentError> {
    let arrival = Arrival::new(operator, claim, machine)?;
    let admitting = async || {
        let state = operator.state().await?;
        let consumed = state.hosted_servers().filter(|server| server.lists_machines() && server.machines(arrival.connections.environment).any(|consumer| consumer.id == machine.id));
        let admitted = join_all(consumed.map(async |server| arrival.admit(server, &state).await)).await;
        Ok::<_, DeploymentError>(DeploymentError::collected(admitted)?.into_iter().collect())
    };
    run.bounded(admitting).await
}

pub(crate) async fn dismiss(run: &Run, operator: &Operator<'_>, claim: &Claim, machine: &Machine) -> Result<Vacancy, DeploymentError> {
    let arrival = Arrival::new(operator, claim, machine)?;
    let withdrawing = async || {
        let state = operator.state().await?;
        let withdrawn = join_all(state.hosted_servers().map(async |server| arrival.settle(server, &state, None).await)).await;
        Ok::<_, DeploymentError>(DeploymentError::collected(withdrawn)?.into_iter().collect())
    };
    run.bounded(withdrawing).await
}
