use std::collections::BTreeMap;

use futures::future::OptionFuture;
use zirbana::names::Name;
use zirbana::reference::{Address, Adoption, Id, Kind, Origin, Segment};
use zirbana::route::Ingress;
use zirbana_accounts::{Lookup, Observation, Provider, Recorded, Standing, Supplier, is_same};
use zirbana_docker::Docker;
use zirbana_provisioning::execution::{ChangeError, Fault, Outputs, Step};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::supplier::Native;

use crate::application::task::{self, Attempt};
use crate::ingress::{dns, edge};
use crate::machines::connections::Connections;
use crate::machines::servers;
use crate::network::Topology;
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

    pub(crate) fn acquired(&self, address: &Address, origin: &Origin, provider: Option<Provider>) -> Result<Option<Recorded>, DeploymentError> {
        self.taken(address, || self.state.acquired(address, origin, provider))
    }

    pub(crate) fn held(&self, address: &Address) -> Result<Option<Recorded>, DeploymentError> {
        self.taken(address, || {
            let made = self.step.map(|step| step.earlier(address, OBJECT)).transpose()?.flatten();
            made.map_or_else(|| self.state.held(address), |found| Ok(Some(found)))
        })
    }

    fn taken(&self, address: &Address, left: impl FnOnce() -> Result<Option<Recorded>, DeploymentError>) -> Result<Option<Recorded>, DeploymentError> {
        match self.step {
            Some(step) => {
                let name = address.to_string();
                match (step.request.inputs.values.contains_key(&name), step.change.dependencies.contains(address)) {
                    (true, _) => Ok(Some(step.input(&name)?)),
                    (false, true) => Ok(None),
                    (false, false) => left(),
                }
            }
            None => left(),
        }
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
    let recorded = async |found: Observation<T>, owner| Ok::<_, DeploymentError>((supplier.record(&found, owner).await?, found));
    let left = step.abandoned(supplier).await?.into_iter().find(|(_, abandoned)| T::removal(abandoned) != Standing::Settled);
    let refusal = left.as_ref().and_then(|(_, left)| {
        let is_named = |id: &str| [&left.identity.id, &left.identity.immutable].into_iter().any(|native| is_same(supplier.provider(), native, id));
        let reason = origin.id().map_or_else(|| left.failure.clone(), |id| (!is_named(id)).then(|| "the declaration names another object".to_owned()))?;
        Some(refused(address, format!("still holds {} of an earlier order: {reason}. Delete it at its supplier, or take it as it is with `adopt` and that ID", left.identity.id)))
    });
    refusal.map_or(Ok(()), Err)?;
    match (origin, held, left) {
        (Origin::Existing(id), held, left) => {
            let taken = OptionFuture::from(left.map(async |(former, abandoned)| supplier.record(&abandoned, Some(former)).await)).await.transpose()?;
            match earlier::<Recorded, _>(step, OBJECT)?.or(taken).filter(|managed| managed.owner.is_some()) {
                Some(managed) => step.release(supplier, &managed).await?,
                None if step.request.receipt.is_some() => {
                    let fault = Fault::Unresolved(format!("it was sent under another declaration than `existing` of {id}"));
                    return Err(ChangeError { address: address.clone(), request, fault }.into());
                }
                None => (),
            }
            let current = match held {
                Some(held) => supplier.require(&held).await?,
                None => stated(id).await?,
            };
            recorded(current, None).await
        }
        (_, Some(held), _) => {
            let found = supplier.require(&held).await?;
            Ok((Recorded { identity: found.identity.clone(), ..held }, found))
        }
        (_, None, Some((former, left))) => recorded(left, Some(former)).await,
        (Origin::Adopt(Adoption { id, mark }), None, None) => recorded(step.adopt(supplier, id, *mark).await?, request).await,
        (Origin::Create, None, None) => recorded(create(step).await?, request).await,
    }
}

impl Suppliers<'_> {
    pub(crate) async fn perform(&self, step: &mut Step<'_, Address, DeploymentError>, login: Option<&zirbana_ssh::Client>) -> Result<Outputs, DeploymentError> {
        let Connections { project, environment, operator, .. } = *self.connections;
        let (address, action, state) = (&step.change.address, step.change.action, self.state);
        let accounts = match (address.segments(), action) {
            (_, Action::Remove) if state.is_borrowed(address) => return Ok(Outputs::default()),
            ([.., Segment::Queue(_) | Segment::Stream(_)], _) => return Ok(Outputs::default()),
            ([Segment::Route(_)], Action::Remove) => return Box::pin(dns::withdraw(operator, |machine| self.dockers.get(machine), self.claim, step, state)).await,
            ([Segment::Machine(_)], _) if action != Action::Remove => &operator.accounts,
            ([Segment::App(_), Segment::Process(_)], _) => {
                let Some(Attempt::Started(run)) = step.receipt()? else { return Err(refused(address, "has not started. Run `apply` to continue it")) };
                let docker = run.machine.as_ref().and_then(|machine| self.dockers.get(machine)).ok_or_else(|| refused(address, "ran on a machine that is unavailable"))?;
                return Box::pin(task::resume(docker, run, step)).await;
            }
            _ => operator.supplier_accounts().await?,
        };
        let topology = Topology { backend: self.backend, environment, accounts, ingress: self.ingress };
        let leaving = || state.removable(address)?.ok_or_else(|| refused(address, "has no recorded native identity"));
        match (address.segments(), action) {
            ([Segment::Network(_), ..], Action::Remove) => Box::pin(topology.retire(step, state)).await,
            ([Segment::Machine(name), Segment::Forwarding], _) if topology.gateways().all(|(gateway, _)| gateway != name) => Box::pin(topology.retire(step, state)).await,
            ([Segment::Network(_), ..] | [Segment::Machine(_), Segment::Forwarding], _) => Box::pin(topology.converge(login, step, state)).await,
            ([asset @ (Segment::Disk(_) | Segment::Snapshot(_) | Segment::Address(_) | Segment::Image(_)), part @ ..], _) => {
                let asset = AssetWork::open(&asset.clone().into(), environment, accounts, Identities::of(state, step)).await?;
                match (part, action) {
                    ([], Action::Remove) => Box::pin(asset.remove(&leaving()?, step)).await,
                    ([], _) => Box::pin(asset.acquire(state, step)).await,
                    ([Segment::Attachment, Segment::Release], _) => Box::pin(asset.release_disk(self.connections, state, step)).await,
                    (_, Action::Remove) => Box::pin(asset.detach(step)).await,
                    (..) => Box::pin(asset.attach(step)).await,
                }
            }
            ([Segment::Machine(_)], Action::Remove) => {
                let request = serde_path_to_error::deserialize::<_, zirbana::machine::Retirement>(&step.request.work)?;
                Box::pin(servers::retire(accounts, &request.capacity, request.storage, &leaving()?, step)).await
            }
            ([Segment::Machine(name)], _) => {
                let machine = environment.machines.iter().find(|machine| machine.id.name() == name).ok_or_else(|| refused(address, "has no recorded declaration"))?;
                Box::pin(servers::converge(self.connections, machine, &topology, step, state)).await
            }
            ([Segment::Instance(_), Segment::Runtime], Action::Remove) => Box::pin(hosted::remove(accounts, &leaving()?, step, state)).await,
            ([Segment::Instance(_), Segment::Runtime], _) => Box::pin(hosted::acquire(self, step)).await,
            ([Segment::Zone(_)], Action::Remove) => Box::pin(dns::release(accounts, step, state)).await,
            ([Segment::Zone(_)], _) => Box::pin(dns::acquire(accounts, step, state)).await,
            ([Segment::Zone(_), Segment::Tunnel], Action::Remove) => Box::pin(edge::remove((environment, project), accounts, self.dockers.values(), &leaving()?, step)).await,
            ([Segment::Zone(_), Segment::Tunnel], _) => Box::pin(edge::create(environment, accounts, step, state)).await,
            ([Segment::Route(_)], _) => Box::pin(dns::confirm(accounts, step)).await,
            ([Segment::Instance(_), Segment::Backup], _) => Box::pin(continuity::restoration::fulfil(accounts, step)).await,
            ([.., Segment::Backup], _) => {
                let settled = Box::pin(continuity::settle((self.backend, environment.id.name()), accounts, self.claim, address, &step.request)).await?;
                settled.ok_or_else(|| refused(address, "stored no archive, so its request is closed. Run `backup create` to capture the database again"))
            }
            _ => Err(refused(address, "names nothing a supplier holds")),
        }
    }
}
