use core::future::pending;
use std::collections::BTreeMap;

use futures::future::join_all;
use serde_json::Value;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana::route::Ingress;
use zirbana_accounts::{Lookup, Observation, Recorded, Refusal, Standing, Supplier, is_same};
use zirbana_docker::Docker;
use zirbana_provisioning::execution::{ChangeError, Execution, Fault, Outputs, Step};
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_provisioning::supplier::Native;

use crate::application::task::{self, Attempt};
use crate::apply::execute;
use crate::host::Run;
use crate::ingress::{dns, edge};
use crate::machines::connections::Connections;
use crate::machines::servers;
use crate::network::Topology;
use crate::network::internet_access::rules;
use crate::state::{Claim, OBJECT, Snapshot};
use crate::storage::{AssetWork, refused};
use crate::{DeploymentError, hosted};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Suppliers<'run> {
    pub backend: &'run Name,
    pub connections: &'run Connections<'run>,
    pub claim: &'run Claim,
    pub state: &'run Snapshot,
    pub ingress: Option<&'run Ingress> = None,
    pub dockers: &'run BTreeMap<Id<{ Kind::Machine }>, Docker> = const { &BTreeMap::new() },
}

#[derive(Clone, Copy)]
pub(crate) struct Identities<'step> {
    pub state: &'step Snapshot,
    step: Option<&'step Step<'step, Address, DeploymentError>> = None,
}

impl<'step> From<&'step Snapshot> for Identities<'step> {
    fn from(state: &'step Snapshot) -> Self { Self { state, .. } }
}

impl<'step> Identities<'step> {
    pub(crate) const fn of(state: &'step Snapshot, step: &'step Step<'step, Address, DeploymentError>) -> Self { Self { state, step: Some(step) } }

    pub(crate) fn taken(&self, address: &Address) -> Result<Option<Recorded>, DeploymentError> {
        let name = address.to_string();
        Ok(self.step.filter(|step| step.change.inputs.contains_key(&name)).map(|step| step.input(&name)).transpose()?)
    }

    pub(crate) fn acquired(&self, address: &Address, origin: &Origin) -> Result<Option<Recorded>, DeploymentError> {
        self.taken(address)?.map_or_else(|| self.state.acquired(address, origin), |taken| Ok(Some(taken)))
    }

    pub(crate) fn held(&self, address: &Address) -> Result<Option<Recorded>, DeploymentError> {
        match self.step {
            None => self.state.held(address),
            Some(step) if step.change.dependencies.contains(address) => self.taken(address),
            Some(step) => step.earlier(address, OBJECT)?.map_or_else(|| self.state.held(address), |made| Ok(Some(made))),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn unsupported_by(target: &Name, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: target.clone(), reason: reason.into() } }

pub(crate) async fn obtain<T: Native>(
    supplier: &dyn Supplier<T>,
    address: &Address,
    origin: &Origin,
    held: Option<Recorded>,
    step: &mut Step<'_, Address, DeploymentError>,
    create: impl AsyncFnOnce(&mut Step<'_, Address, DeploymentError>) -> Result<Observation<T>, DeploymentError>,
) -> Result<(Recorded, Observation<T>), DeploymentError> {
    let stated = async |id| supplier.read(Lookup::Id(id)).await?.ok_or_else(|| refused(address, "was not found at its declared native identity"));
    let request = Some(step.request.id);
    let taken = if held.is_none() { step.take_left()? } else { Vec::new() };
    let looking = taken.into_iter().map(async |recorded| {
        let found = match supplier.require(&recorded).await {
            Err(error) if matches!(error.refusal(), Some(Refusal::Absent | Refusal::Replaced | Refusal::Foreign)) => None,
            found => Some(found?),
        };
        Ok::<_, DeploymentError>(found.filter(|found| T::removal(found) != Standing::Settled).map(|found| (recorded, found)))
    });
    let usable = join_all(looking).await.into_iter().filter_map(Result::transpose).map(|seen| {
        let (recorded, Observation { identity, failure, .. }) = seen?;
        let is_stated = origin.id().is_none_or(|id| [&identity.id, &identity.immutable].into_iter().any(|native| is_same(supplier.provider(), native, id)));
        match failure.or_else(|| (!is_stated).then(|| "the declaration names another object".to_owned())) {
            None => Ok(recorded),
            Some(reason) => Err(refused(address, format!("still holds {} of an earlier order: {reason}. Delete it or take its owner mark away at its supplier first", identity.id))),
        }
    });
    let left = supplier.provider().unique(address, usable.collect::<Result<Vec<_>, DeploymentError>>()?)?;
    let (found, owner) = match (origin, held.or(left)) {
        (Origin::Existing(id), _) if step.request.receipt.is_some() => {
            let fault = Fault::Unresolved(format!("it was sent under another declaration than `existing` of {id}"));
            Err(DeploymentError::from(ChangeError { address: address.clone(), request, fault }))
        }
        (Origin::Existing(id), _) => Ok((stated(id).await?, None)),
        (_, Some(held)) => Ok((supplier.require(&held).await?, held.owner)),
        (Origin::Adopt(id), None) => Ok((step.adopt(supplier, &stated(id).await?.identity).await?, request)),
        (Origin::Create, None) => Ok((create(step).await?, request)),
    }?;
    Ok((Recorded { identity: found.identity.clone(), owner }, found))
}

impl Suppliers<'_> {
    pub(crate) async fn perform(&self, step: &mut Step<'_, Address, DeploymentError>, login: Option<&zirbana_ssh::Client>) -> Result<Outputs, DeploymentError> {
        let Connections { project, environment, accounts, .. } = *self.connections;
        let topology = Topology { backend: self.backend, environment, accounts };
        let (address, action, state) = (&step.change.address.clone(), step.change.action, self.state);
        match (address.segments(), action) {
            (_, Action::Remove) if state.is_borrowed(address) => Ok(Outputs::default()),
            ([Segment::Network(network), Segment::Ingress, Segment::Release], _) => Box::pin(topology.close(network, self.ingress, step, state)).await,
            ([Segment::Network(_), ..], Action::Remove) => Box::pin(topology.retire(step, state)).await,
            ([Segment::Network(_), ..], _) => Box::pin(topology.converge(|network| rules(environment, network, self.ingress), step, state)).await,
            ([asset @ (Segment::Disk(_) | Segment::Snapshot(_) | Segment::Address(_) | Segment::Image(_)), part @ ..], _) => {
                let asset = AssetWork::open(&asset.clone().into(), environment, accounts, Identities::of(state, step)).await?;
                match (part, action) {
                    ([], Action::Remove) => Box::pin(asset.remove(step)).await,
                    ([], _) => Box::pin(asset.acquire(step)).await,
                    (_, Action::Remove) => Box::pin(asset.detach(step)).await,
                    (..) => Box::pin(asset.attach(step)).await,
                }
            }
            ([Segment::Machine(_)], Action::Remove) => {
                let held = state.held(address)?.ok_or_else(|| refused(address, "has no recorded native identity"))?;
                let request = serde_path_to_error::deserialize(&step.request.work)?;
                Box::pin(servers::retire(accounts, &request, &held, step)).await
            }
            ([Segment::Machine(name)], _) => {
                let machine = environment.machines.iter().find(|machine| machine.id.name() == name).ok_or_else(|| refused(address, "has no recorded declaration"))?;
                let attachment = topology.attachment(&machine.id, Identities::of(state, step))?;
                Box::pin(servers::converge(self.connections, machine, attachment.as_ref(), step, state)).await
            }
            ([Segment::Machine(name), Segment::Forwarding], _) => Box::pin(topology.forward(&name.clone().try_into()?, login, step, state)).await,
            ([Segment::Instance(_), Segment::Runtime], Action::Remove) => Box::pin(hosted::remove(accounts, step, state)).await,
            ([Segment::Instance(_), Segment::Runtime], _) => Box::pin(hosted::acquire(accounts, step, state)).await,
            ([Segment::Zone(_)], Action::Remove) => Box::pin(dns::release(accounts, step, state)).await,
            ([Segment::Zone(_)], _) => Box::pin(dns::acquire(accounts, step, state)).await,
            ([Segment::Zone(_), Segment::Tunnel], Action::Remove) => Box::pin(edge::remove((environment, project), accounts, self.dockers.values(), step, state)).await,
            ([Segment::Zone(_), Segment::Tunnel], _) => Box::pin(edge::create(environment, accounts, step, state)).await,
            ([Segment::Route(_)], Action::Remove) => Box::pin(dns::withdraw(project, accounts, |machine| self.dockers.get(machine), step, state)).await,
            ([Segment::Route(_)], _) => Box::pin(dns::confirm(accounts, step)).await,
            ([Segment::App(_), Segment::Process(_)], _) => {
                let attempt = state.record(address).and_then(Attempt::latest).filter(|attempt| attempt.container.is_some());
                let machine = attempt.ok_or_else(|| refused(address, "has not started. Run `apply` to continue it"))?.machine;
                let docker = machine.and_then(|machine| self.dockers.get(&machine)).ok_or_else(|| refused(address, "ran on a machine that is unavailable"))?;
                Box::pin(task::observe(docker, step)).await
            }
            ([.., Segment::Queue(_) | Segment::Stream(_)], _) => Ok(Outputs::default()),
            _ => Err(refused(address, "names nothing a supplier holds")),
        }
    }

    pub(crate) async fn settle(&self, run: &Run, change: Change<Address, Value>) -> Result<(), DeploymentError> {
        let graph = Graph::new([change], [])?;
        let (executed, ended) = execute(run, graph, BTreeMap::new(), self.claim, false, pending(), async |step| Box::pin(self.perform(step, None)).await).await;
        ended.map_or_else(|| failed(executed), Err)
    }
}

pub(crate) fn failed(Execution { failed, .. }: Execution<Address, DeploymentError>) -> Result<(), DeploymentError> {
    DeploymentError::all(failed.into_iter().map(|(address, error)| error.at(address)))
}
