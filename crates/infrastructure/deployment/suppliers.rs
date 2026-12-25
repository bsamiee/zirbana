use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use jiff::SignedDuration;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use zirbana::errors::Subject;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana::route::Ingress;
use zirbana_accounts::{Lookup, Observation, Recorded, Supplier};
use zirbana_docker::{Docker, Project};
use zirbana_provisioning::execution::{Execution, Failure, Outputs, Run, Step};
use zirbana_provisioning::graph::{Action, Change, Graph, Reason};
use zirbana_provisioning::record::Record;
use zirbana_provisioning::supplier::Native;

use crate::application::task::{self, Attempt};
use crate::ingress::{dns, edge};
use crate::machines::connections::Connections;
use crate::machines::servers;
use crate::network::Topology;
use crate::record::Deployed;
use crate::state::{Claim, Snapshot};
use crate::storage::{AssetWork, refused};
use crate::{DeploymentError, hosted};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct Suppliers<'run> {
    pub topology: Topology<'run>,
    pub connections: &'run Connections<'run>,
    pub project: &'run Project,
    pub ingress: Option<&'run Ingress>,
    pub claim: &'run Claim,
    pub dockers: &'run BTreeMap<Id<{ Kind::Machine }>, Docker>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn change(state: &Snapshot, address: Address, action: Action, work: Value) -> Change<Address, Value> {
    let record = state.record(&address);
    let open = record.and_then(Record::open);
    let action = open.filter(|request| request.receipt.is_some()).map_or(action, |request| request.action);
    let kind = match address.segments() {
        [Segment::Network(_), Segment::Ingress, ..] => Kind::Membership,
        [Segment::Instance(_), Segment::Runtime] => Kind::Instance,
        _ => address.kind(),
    };
    let within = expected(kind).and_then(|within| SignedDuration::try_from(within).ok());
    let reason = match (open, action) {
        (Some(_), _) => Reason::Unfinished,
        (None, Action::Remove) => Reason::Undeclared,
        (None, Action::Create) => Reason::Missing,
        (None, _) => Reason::Requested,
    };
    Change { address, action, reason, work, basis: record.and_then(Record::basis), within, .. }
}

pub(crate) const fn acquisition(origin: &Origin) -> Action {
    match origin {
        Origin::Create => Action::Create,
        Origin::Existing(_) => Action::Read,
        Origin::Adopt(_) => Action::Adopt,
    }
}

pub(crate) const fn expected(kind: Kind) -> Option<Duration> {
    match kind {
        Kind::Image | Kind::Snapshot => Some(Duration::from_hours(1)),
        Kind::Instance => Some(Duration::from_mins(45)),
        Kind::Machine | Kind::Runtime | Kind::Gateway | Kind::Route => Some(Duration::from_mins(15)),
        Kind::Network | Kind::Subnet | Kind::Peering | Kind::Disk | Kind::Attachment => Some(Duration::from_mins(10)),
        Kind::Address | Kind::RouteTable | Kind::Forwarding | Kind::Tunnel | Kind::Membership => Some(Duration::from_mins(5)),
        _ => None,
    }
}

pub(crate) async fn obtain<T: Native>(
    supplier: &dyn Supplier<T>,
    (address, origin, held): (&Address, &Origin, Option<Recorded>),
    step: &mut Step<'_, Address, DeploymentError>,
    create: impl AsyncFnOnce(&mut Step<'_, Address, DeploymentError>) -> Result<Observation<T>, DeploymentError>,
) -> Result<Recorded, DeploymentError> {
    let stated = async |id| supplier.read(Lookup::Id(id)).await?.ok_or_else(|| refused(address, "was not found at its declared native identity"));
    let owner = Some(step.request.id);
    let (identity, owner) = match (origin, held) {
        (Origin::Existing(id), _) => (stated(id).await?.identity, None),
        (_, Some(held)) => (supplier.require(&held).await?.identity, held.owner),
        (Origin::Adopt(id), None) => {
            let found = stated(id).await?;
            (step.adopt(supplier, &found.identity).await?.identity, owner)
        }
        (Origin::Create, None) => (create(step).await?.identity, owner),
    };
    Ok(Recorded { identity, owner })
}

impl Suppliers<'_> {
    pub(crate) async fn perform(&self, step: &mut Step<'_, Address, DeploymentError>, login: Option<&zirbana_ssh::Client>) -> Result<Outputs, DeploymentError> {
        let (address, action, state) = (&step.change.address.clone(), step.change.action, self.claim.state());
        let (Topology { environment, accounts, .. }, state) = (self.topology, &*state);
        match (address.segments(), action) {
            (_, Action::Remove) if state.is_borrowed(address) => Ok(Outputs::default()),
            ([Segment::Network(network), Segment::Ingress, Segment::Release], _) => Box::pin(self.topology.close(network, self.ingress, step, state)).await,
            ([Segment::Network(_), ..], Action::Remove) => Box::pin(self.topology.retire(step, state)).await,
            ([Segment::Network(_), ..], _) => Box::pin(self.topology.converge(self.ingress, step, state)).await,
            ([asset @ (Segment::Disk(_) | Segment::Snapshot(_) | Segment::Address(_) | Segment::Image(_)), part @ ..], _) => {
                let asset = Box::pin(AssetWork::open(&asset.clone().into(), environment, accounts, state)).await?;
                match (part, action) {
                    ([], Action::Remove) => Box::pin(asset.remove(step)).await,
                    ([], _) => Box::pin(asset.acquire(step)).await,
                    (_, Action::Remove) => Box::pin(asset.detach(step)).await,
                    (_, _) => Box::pin(asset.attach(step)).await,
                }
            }
            ([Segment::Machine(_)], Action::Remove) => {
                let held = state.held(address)?.ok_or_else(|| refused(address, "has no recorded native identity"))?;
                let request = serde_path_to_error::deserialize(&step.request.work)?;
                Box::pin(servers::retire(accounts, &request, &held, step)).await
            }
            ([Segment::Machine(name)], _) => {
                let machine = environment.machines.iter().find(|machine| machine.id.name() == name).ok_or_else(|| refused(address, "has no recorded declaration"))?;
                let attachments = self.topology.attachments(state)?;
                Box::pin(servers::converge(self.connections, machine, attachments.get(name), step, state)).await
            }
            ([Segment::Machine(name), Segment::Forwarding], _) => Box::pin(self.topology.forward(&name.clone().try_into()?, login, step, state)).await,
            ([Segment::Instance(_), Segment::Runtime], Action::Remove) => Box::pin(hosted::remove(accounts, step, state)).await,
            ([Segment::Instance(_), Segment::Runtime], _) => Box::pin(hosted::acquire(accounts, step, state)).await,
            ([Segment::Zone(_)], Action::Remove) => Box::pin(dns::release(accounts, step, state)).await,
            ([Segment::Zone(_)], _) => Box::pin(dns::acquire(accounts, step, state)).await,
            ([Segment::Zone(_), Segment::Tunnel], Action::Remove) => Box::pin(edge::remove((environment, self.project), accounts, self.dockers.values(), step, state)).await,
            ([Segment::Zone(_), Segment::Tunnel], _) => Box::pin(edge::create(environment, accounts, step, state)).await,
            ([Segment::Route(_)], Action::Remove) => {
                let within = expected(Kind::Route).unwrap_or_default();
                Box::pin(dns::withdraw(environment, self.project, accounts, |machine| self.dockers.get(machine), (step, state), within)).await
            }
            ([Segment::Route(_)], _) => Box::pin(dns::confirm(environment, accounts, step)).await,
            ([Segment::App(_), Segment::Process(_)], _) => {
                let machine = state.record(address).and_then(Attempt::latest).and_then(|attempt| attempt.machine);
                let docker = machine.and_then(|machine| self.dockers.get(&machine)).ok_or_else(|| refused(address, "ran on a machine that is unavailable"))?;
                Box::pin(task::observe(docker, step)).await
            }
            _ => Err(refused(address, "names nothing a supplier holds")),
        }
    }

    pub(crate) async fn execute(&self, graph: Graph<Address, Value>, stop: CancellationToken, limit: NonZero<usize>) -> Execution<Address, DeploymentError> {
        let run = Run { limit, stop, records: self.claim.into(), events: Some(&|address, event| crate::apply::reported(address, &event)), .. };
        Box::pin(graph.execute(&run, async |step, _| Box::pin(self.perform(step, None)).await)).await
    }

    pub(crate) async fn settle(&self, change: Change<Address, Value>) -> Result<(), DeploymentError> {
        let (address, is_removed) = (change.address.clone(), change.action == Action::Remove);
        let graph = Graph::new([change], []).map_err(|invalid| refused(&address, invalid.to_string()))?;
        failed(self.execute(graph, CancellationToken::new(), NonZero::<usize>::MIN).await)?;
        if is_removed { self.forget(&address).await } else { Ok(()) }
    }

    pub(crate) async fn forget(&self, address: &Address) -> Result<(), DeploymentError> {
        self.claim
            .update(|state| {
                state.records.retain(|held, _| held == address || !address.contains(held));
                match address.segments() {
                    [Segment::Machine(machine)] => drop(state.contents.hosts.remove(machine)),
                    [Segment::Instance(_), Segment::Runtime] => {
                        let Deployed { volumes, record, .. } = &mut state.contents;
                        let removed = record.instances.keys().filter(|name| !volumes.contains_key(*name) && address.parent() == Some(record.address(name))).cloned().collect::<Vec<_>>();
                        removed.iter().for_each(|name| drop(record.instances.remove(name)));
                    }
                    _ => (),
                }
                Ok(())
            })
            .await
    }
}

pub(crate) fn failed(Execution { failed, .. }: Execution<Address, DeploymentError>) -> Result<(), DeploymentError> {
    let failures = failed.into_iter().map(|(address, failure)| match failure {
        Failure::Change(error) => DeploymentError::from(error),
        Failure::Effect(error) => error.at(Subject::from(address)),
    });
    DeploymentError::all(failures)
}
