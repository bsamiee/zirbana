use core::future::pending;
use std::collections::BTreeMap;

use futures::future::OptionFuture;
use serde_json::Value;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana::route::Ingress;
use zirbana_accounts::{Lookup, Observation, Recorded, Standing, Supplier, is_same};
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
use crate::state::{Claim, OBJECT, Snapshot, earlier};
use crate::storage::{AssetWork, refused};
use crate::{DeploymentError, continuity, hosted};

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
    let request = Some(step.request.id);
    let stated = async |id| supplier.read(Lookup::Id(id)).await?.ok_or_else(|| refused(address, "was not found at its declared native identity"));
    let recorded = async |found: Observation<T>, owner| Ok::<_, DeploymentError>((supplier.record(found.identity.clone(), owner).await?, found));
    let left = step.abandoned(supplier).await?.filter(|(_, left)| T::removal(left) != Standing::Settled).map(|(former, left)| {
        let is_stated = origin.id().is_none_or(|id| [&left.identity.id, &left.identity.immutable].into_iter().any(|native| is_same(supplier.provider(), native, id)));
        match left.failure.clone().or_else(|| (!is_stated).then(|| "the declaration names another object".to_owned())) {
            None => Ok((left, Some(former))),
            Some(reason) => Err(refused(address, format!("still holds {} of an earlier order: {reason}. Delete it at its supplier first", left.identity.id))),
        }
    });
    let left = left.transpose()?;
    let taken = OptionFuture::from(left.as_ref().map(|(left, former)| supplier.record(left.identity.clone(), *former))).await.transpose()?;
    let managed = earlier::<Recorded, _>(step, OBJECT)?.or(taken).filter(|managed| managed.owner.is_some());
    match (origin, held, left) {
        (Origin::Existing(id), ..) if let Some(managed) = managed => {
            step.release(supplier, &managed).await?;
            recorded(stated(id).await?, None).await
        }
        (Origin::Existing(id), ..) if step.request.receipt.is_some() => {
            let fault = Fault::Unresolved(format!("it was sent under another declaration than `existing` of {id}"));
            Err(DeploymentError::from(ChangeError { address: address.clone(), request, fault }))
        }
        (Origin::Existing(id), ..) => recorded(stated(id).await?, None).await,
        (_, Some(held), _) => {
            let found = supplier.require(&held).await?;
            Ok((Recorded { identity: found.identity.clone(), ..held }, found))
        }
        (_, None, Some((left, former))) => recorded(left, former).await,
        (Origin::Adopt(id), None, None) => recorded(step.adopt(supplier, &stated(id).await?.identity).await?, request).await,
        (Origin::Create, None, None) => recorded(create(step).await?, request).await,
    }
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
            ([.., Segment::Backup], _) => {
                let settled = Box::pin(continuity::settle((self.backend, environment.id.name()), accounts, self.claim, address, &step.request)).await?;
                settled.ok_or_else(|| refused(address, "stored no archive, so its request is closed. Run `backup create` to capture the database again"))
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
