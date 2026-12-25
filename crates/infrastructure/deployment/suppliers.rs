use std::collections::BTreeMap;

use futures::future::OptionFuture;
use zirbana::names::Name;
use zirbana::reference::{Address, Adoption, Id, Kind, Origin, Segment};
use zirbana::route::Ingress;
use zirbana_accounts::{Lookup, Observation, Recorded, Standing, Supplier, is_same};
use zirbana_docker::Docker;
use zirbana_provisioning::execution::{ChangeError, Fault, Outputs, Step};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::supplier::Native;

use crate::application::task::{self, Attempt};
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

    pub(crate) fn acquired(&self, address: &Address, origin: &Origin) -> Result<Option<Recorded>, DeploymentError> { self.taken(address, || self.state.acquired(address, origin)) }

    pub(crate) fn held(&self, address: &Address) -> Result<Option<Recorded>, DeploymentError> {
        self.taken(address, || {
            let made = self.step.map(|step| step.earlier(address, OBJECT)).transpose()?.flatten();
            made.map_or_else(|| self.state.held(address), |found| Ok(Some(found)))
        })
    }

    fn taken(&self, address: &Address, left: impl FnOnce() -> Result<Option<Recorded>, DeploymentError>) -> Result<Option<Recorded>, DeploymentError> {
        let Some(step) = self.step.filter(|step| step.change.dependencies.contains(address)) else { return left() };
        let name = address.to_string();
        Ok(step.change.inputs.contains_key(&name).then(|| step.input(&name)).transpose()?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn unsupported_by(target: &Name, reason: impl Into<String>) -> DeploymentError { DeploymentError::Unsupported { target: target.clone(), reason: reason.into() } }

pub(crate) async fn obtain<T: Native>(
    supplier: &dyn Supplier<T>,
    origin: &Origin,
    held: Option<Recorded>,
    step: &mut Step<'_, Address, DeploymentError>,
    create: impl AsyncFnOnce(&mut Step<'_, Address, DeploymentError>) -> Result<Observation<T>, DeploymentError>,
) -> Result<(Recorded, Observation<T>), DeploymentError> {
    let address = &step.change.address;
    let request = Some(step.request.id);
    let stated = async |id| supplier.read(Lookup::Id(id)).await?.ok_or_else(|| refused(address, "was not found at its declared native identity"));
    let recorded = async |found: Observation<T>, owner| Ok::<_, DeploymentError>((supplier.record(found.identity.clone(), owner).await?, found));
    let left = step.abandoned(supplier).await?.into_iter().find(|(_, left)| T::removal(left) != Standing::Settled).map(|(former, left)| {
        let is_named = |id: &str| [&left.identity.id, &left.identity.immutable].into_iter().any(|native| is_same(supplier.provider(), native, id));
        let refusal = origin.id().map_or_else(|| left.failure.clone(), |id| (!is_named(id)).then(|| "the declaration names another object".to_owned()));
        match refusal {
            None => Ok((left, Some(former))),
            Some(reason) => Err(refused(address, format!("still holds {} of an earlier order: {reason}. Delete it at its supplier, or take it as it is with `adopt` and that ID", left.identity.id))),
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
        (Origin::Adopt(Adoption { id, mark }), None, None) => recorded(step.adopt(supplier, &stated(id).await?.identity, *mark).await?, request).await,
        (Origin::Create, None, None) => recorded(create(step).await?, request).await,
    }
}

impl Suppliers<'_> {
    pub(crate) async fn perform(&self, step: &mut Step<'_, Address, DeploymentError>, login: Option<&zirbana_ssh::Client>) -> Result<Outputs, DeploymentError> {
        let Connections { project, environment, accounts, .. } = *self.connections;
        let topology = Topology { backend: self.backend, environment, accounts };
        let (address, action, state) = (&step.change.address, step.change.action, self.state);
        let leaving = || state.removable(address)?.ok_or_else(|| refused(address, "has no recorded native identity"));
        match (address.segments(), action) {
            (_, Action::Remove) if state.is_borrowed(address) => Ok(Outputs::default()),
            ([Segment::Network(network), Segment::Ingress, Segment::Release], _) => Box::pin(topology.close(network, self.ingress, step, state)).await,
            ([Segment::Network(_), ..], Action::Remove) => Box::pin(topology.retire(step, state)).await,
            ([Segment::Network(_), ..], _) => Box::pin(topology.converge(|network| rules(environment, network, self.ingress), step, state)).await,
            ([asset @ (Segment::Disk(_) | Segment::Snapshot(_) | Segment::Address(_) | Segment::Image(_)), part @ ..], _) => {
                let asset = AssetWork::open(&asset.clone().into(), environment, accounts, Identities::of(state, step)).await?;
                match (part, action) {
                    ([], Action::Remove) => Box::pin(asset.remove(&leaving()?, step)).await,
                    ([], _) => Box::pin(asset.acquire(step)).await,
                    (_, Action::Remove) => Box::pin(asset.detach(step)).await,
                    (..) => Box::pin(asset.attach(step)).await,
                }
            }
            ([Segment::Machine(_)], Action::Remove) => {
                let request = serde_path_to_error::deserialize(&step.request.work)?;
                Box::pin(servers::retire(accounts, &request, &leaving()?, step)).await
            }
            ([Segment::Machine(name)], _) => {
                let machine = environment.machines.iter().find(|machine| machine.id.name() == name).ok_or_else(|| refused(address, "has no recorded declaration"))?;
                Box::pin(servers::converge(self.connections, machine, &topology, step, state)).await
            }
            ([Segment::Machine(name), Segment::Forwarding], _) => Box::pin(topology.forward(&name.clone().try_into()?, login, step, state)).await,
            ([Segment::Instance(_), Segment::Runtime], Action::Remove) => Box::pin(hosted::remove(accounts, &leaving()?, step, state)).await,
            ([Segment::Instance(_), Segment::Runtime], _) => Box::pin(hosted::acquire(self, step)).await,
            ([Segment::Zone(_)], Action::Remove) => Box::pin(dns::release(accounts, step, state)).await,
            ([Segment::Zone(_)], _) => Box::pin(dns::acquire(accounts, step, state)).await,
            ([Segment::Zone(_), Segment::Tunnel], Action::Remove) => Box::pin(edge::remove((environment, project), accounts, self.dockers.values(), &leaving()?, step)).await,
            ([Segment::Zone(_), Segment::Tunnel], _) => Box::pin(edge::create(environment, accounts, step, state)).await,
            ([Segment::Route(_)], Action::Remove) => Box::pin(dns::withdraw(project, accounts, |machine| self.dockers.get(machine), self.claim, step, state)).await,
            ([Segment::Route(_)], _) => Box::pin(dns::confirm(accounts, step)).await,
            ([Segment::App(_), Segment::Process(_)], _) => {
                let Some(Attempt::Started(run)) = step.receipt()? else { return Err(refused(address, "has not started. Run `apply` to continue it")) };
                let docker = run.machine.as_ref().and_then(|machine| self.dockers.get(machine)).ok_or_else(|| refused(address, "ran on a machine that is unavailable"))?;
                Box::pin(task::resume(docker, run, step)).await
            }
            ([Segment::Instance(_), Segment::Backup], _) => Box::pin(continuity::restoration::fulfil(accounts, step)).await,
            ([.., Segment::Backup], _) => {
                let settled = Box::pin(continuity::settle((self.backend, environment.id.name()), accounts, self.claim, address, &step.request)).await?;
                settled.ok_or_else(|| refused(address, "stored no archive, so its request is closed. Run `backup create` to capture the database again"))
            }
            ([.., Segment::Queue(_) | Segment::Stream(_)], _) => Ok(Outputs::default()),
            _ => Err(refused(address, "names nothing a supplier holds")),
        }
    }
}
