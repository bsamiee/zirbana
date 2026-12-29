use core::iter;

use futures::future::{OptionFuture, join_all};
use serde::{Deserialize, Serialize};
use zirbana::environment::Environment;
use zirbana::machine::Machine;
use zirbana::machine::assets::{Asset, DiskSlot};
use zirbana::names::Name;
use zirbana::project::{Rename, Renames};
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana_accounts::{Location, ObjectReference, Observation, Provider};
use zirbana_compute::addresses::{self, Former};
use zirbana_compute::disks::{self, Disk, Placement};
use zirbana_compute::machines::{self, Power, PowerState};
use zirbana_machine::mounts::Mount;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;

use super::AssetWork;
use crate::DeploymentError;
use crate::accounts::AssetDetails;
use crate::accounts::providers::Account;
use crate::accounts::suppliers::Identities;
use crate::errors::refused;
use crate::machines::aliases::Aliases;
use crate::machines::connections::Connections;
use crate::plan::inventory::Inventory;
use crate::state::Snapshot;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const ATTACHMENT: &str = "attachment";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PLACES]

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Attached {
    pub(crate) machine: Id<{ Kind::Machine }>,
    pub(crate) object: ObjectReference,
    pub(crate) interface: Option<String>,
}

impl Rename for Attached {
    fn renamed(self, renames: &Renames) -> Self { Self { machine: self.machine.renamed(renames), ..self } }
}

impl Attached {
    pub(crate) fn recorded(asset: &Address, state: &Snapshot) -> Result<Option<Self>, DeploymentError> { state.output(&asset.child(Segment::Attachment), ATTACHMENT) }

    fn at<'place>(&'place self, machine: &'place Observation<machines::Machine>) -> Placement<'place> { Placement { machine, interface: self.interface.as_deref() } }

    fn is_on(&self, server: &ObjectReference) -> bool {
        let ObjectReference { identity, account, scope, .. } = &self.object;
        (identity, account, scope) == (&server.identity, &server.account, &server.scope)
    }
}

pub(crate) struct Place<'definition> {
    pub(super) asset: Asset<'definition>,
    pub(super) address: Address,
    pub(super) interface: Option<String>,
    pub(super) server: Option<ObjectReference>,
    pub(super) recorded: Option<Attached>,
}

impl<'definition> Place<'definition> {
    pub(crate) fn of(asset: Asset<'definition>, identities: Identities<'_>) -> Result<Self, DeploymentError> {
        let address = asset.address();
        let server = machine(asset).map(|machine| identities.held(&machine.into())).transpose()?.flatten();
        let recorded = Attached::recorded(&address, identities.state)?;
        Ok(Self { asset, address, interface: interface(asset), server, recorded })
    }

    pub(crate) fn on(&self) -> Option<&'definition Name> { machine(self.asset).map(Id::name) }

    pub(crate) fn former(&self) -> Option<&Name> { self.recorded.as_ref().map(|attached| attached.machine.name()) }

    pub(crate) fn left(&self) -> Option<&Name> { self.departing().map(|attached| attached.machine.name()) }

    pub(crate) fn meets(&self, other: &Self) -> bool {
        let machines = [other.on(), other.former()];
        self.on().into_iter().chain(self.former()).any(|machine| machines.contains(&Some(machine)))
    }

    pub(super) fn at<'place>(&'place self, machine: &'place Observation<machines::Machine>) -> Placement<'place> { Placement { machine, interface: self.interface.as_deref() } }

    pub(super) fn departing(&self) -> Option<&Attached> {
        let stays = |attached: &Attached| machine(self.asset) == Some(&attached.machine) || self.server.as_ref().is_some_and(|server| attached.is_on(server));
        self.recorded.as_ref().filter(|attached| !stays(attached))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Position {
    Free,
    Declared,
    Former,
    Elsewhere,
    Several,
}

// --- [DEPARTURES]

#[derive(Serialize, Deserialize)]
pub(crate) struct Departure {
    pub(super) attachment: Attached,
    mount: Option<Mount>,
}

impl Rename for Departure {
    fn renamed(self, renames: &Renames) -> Self { Self { attachment: self.attachment.renamed(renames), ..self } }
}

impl Departure {
    pub(super) fn of(place: &Place<'_>, state: &Snapshot) -> Result<Option<Self>, DeploymentError> {
        let (Asset::Disk(disk), Some(attachment)) = (place.asset, place.departing()) else { return Ok(None) };
        let is_managed = attachment.object.owner.is_some() && !matches!(disk.origin, Origin::Existing(_));
        let mount = attachment.mount(state, &place.address)?.filter(|_| is_managed);
        Ok(Some(Self { attachment: attachment.clone(), mount }))
    }
}

struct Source<'known> {
    machine: &'known Machine,
    account: Account,
    server: Observation<machines::Machine>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECLARATIONS]

fn machine(asset: Asset<'_>) -> Option<&Id<{ Kind::Machine }>> {
    match asset {
        Asset::Image(image) => Some(&image.machine),
        Asset::Address(_) | Asset::Disk(_) | Asset::Snapshot(_) => asset.attachment(),
    }
}

pub(crate) fn interface(asset: Asset<'_>) -> Option<String> {
    match asset {
        Asset::Disk(disk) => disk.slot.as_ref().map(|slot| match slot {
            DiskSlot::Device(name) => name.to_string(),
            DiskSlot::Lun(index) => index.to_string(),
        }),
        Asset::Address(address) => address.interface.as_ref().map(ToString::to_string),
        Asset::Snapshot(_) | Asset::Image(_) => None,
    }
}

pub(super) fn server_name(server: &str, interface: Option<&str>) -> String { interface.map_or_else(|| format!("server `{server}`"), |interface| format!("server `{server}` at `{interface}`")) }

// --- [REVIEW]

pub(super) fn accepts(disk: &Address, provider: Provider, found: &Observation<AssetDetails>, location: &Location, place: Placement<'_>) -> Result<(), DeploymentError> {
    let AssetDetails::Disk(observed) = &found.observed else { return Err(refused(disk, "the supplier did not report a disk")) };
    place.accepts(provider, observed, &found.identity, location).map_err(|reason| refused(disk, reason.to_string()))
}

pub(crate) async fn stopped_source(
    asset: Asset<'_>,
    connections: &Connections<'_>,
    state: &Snapshot,
    found: &Observation<AssetDetails>,
    inventory: &Inventory,
) -> Result<Option<Name>, DeploymentError> {
    let Asset::Disk(_) = asset else { return Ok(None) };
    let work = AssetWork::open(&asset.address(), connections.environment, &connections.operator.accounts, state.into()).await?;
    let server = |name: &Name| inventory.machines.get(name)?.server.as_ref();
    work.review_target(found, work.place.on().and_then(server))?;
    let Some(departure) = Departure::of(&work.place, state)? else { return Ok(None) };
    let source = work.source(&departure, found, connections, state).await?;
    let Departure { attachment: Attached { machine, object, .. }, mount } = departure;
    let current = server(machine.name()).filter(|server| server.identity == object.identity);
    Ok(source.and(mount).and(current).map(|_| machine.into()))
}

impl AssetWork<'_> {
    pub(super) fn position(&self, observed: &AssetDetails, former: Option<&Attached>) -> Position {
        let provider = self.provider();
        let is_at = |(machine, interface): (&str, Option<&str>)| match observed {
            AssetDetails::Address(address) => address.is_at(provider, machine, interface),
            AssetDetails::Disk(_) | AssetDetails::Snapshot(_) | AssetDetails::Image(_) => observed.attachments().iter().any(|held| held.is_at(provider, machine, interface)),
        };
        let server = self.place.server.as_ref().map(|server| server.identity.id.as_str()).or_else(|| self.scope.origin.id());
        let declared = self.place.asset.attachment().and(server).map(|machine| (machine, self.place.interface.as_deref()));
        let former = former.map(|former| (former.object.identity.id.as_str(), former.interface.as_deref()));
        match (observed, observed.attachments()) {
            (_, []) => Position::Free,
            (AssetDetails::Disk(_), [_, _, ..]) => Position::Several,
            _ if declared.is_some_and(is_at) => Position::Declared,
            _ if former.is_some_and(is_at) => Position::Former,
            _ => Position::Elsewhere,
        }
    }

    pub(super) fn attached_interface(&self, observed: &AssetDetails) -> Option<String> {
        match observed {
            AssetDetails::Disk(disk) => disk.attached.first()?.interface.clone(),
            AssetDetails::Address(_) | AssetDetails::Snapshot(_) | AssetDetails::Image(_) => self.place.interface.clone(),
        }
    }

    fn review_target(&self, found: &Observation<AssetDetails>, target: Option<&Observation<machines::Machine>>) -> Result<(), DeploymentError> {
        target.map_or(Ok(()), |machine| accepts(&self.place.address, self.provider(), found, &found.location, self.place.at(machine)))
    }

    async fn source<'known>(
        &'known self,
        Departure { attachment, mount }: &Departure,
        found: &Observation<AssetDetails>,
        connections: &Connections<'_>,
        state: &'known Snapshot,
    ) -> Result<Option<Source<'known>>, DeploymentError> {
        let position = self.position(&found.observed, Some(attachment));
        let (Position::Former, Origin::Create | Origin::Adopt(_)) = (position, self.place.asset.origin()) else { return Ok(None) };
        let Attached { machine: id, object, .. } = attachment;
        let undeclared = || {
            let server = &object.identity.id;
            self.refuse(format!("is still attached to server `{server}` of {id}, which is no longer declared. Stop the server if it still runs, detach the disk at the supplier, then repeat `apply`"))
        };
        let mut machines = self.environment.machines.iter().chain(state.declared.iter().flat_map(|recorded| &recorded.machines));
        let machine = machines.find(|machine| machine.id == *id).ok_or_else(undeclared)?;
        let account = self.accounts.compute(&machine.capacity, Some(&object.identity.id)).await?;
        let server = account.machines().require(object).await?;
        accepts(&self.place.address, self.provider(), found, &server.location, attachment.at(&server))?;
        match (server.observed.power, mount) {
            (PowerState::Stopped, _) => (),
            (_, None) => return Err(self.refuse(format!("stop {id} before detaching its disk"))),
            (_, Some(_)) if server.observed.ephemeral_data => return Err(self.refuse(format!("stopping {id} can discard its local storage. Stop it after preserving that data"))),
            (_, Some(_)) => Aliases::read(connections, state).await?.exclusive(id.name(), &machine.capacity, object)?,
        }
        Ok(Some(Source { machine, account, server }))
    }
}

// --- [CHANGES]

impl AssetWork<'_> {
    pub(crate) async fn attach(&self, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let (object, server) = (self.object()?, self.server()?);
        let machine = self.machine(self.scope, server).await?;
        let interface = match self.place.asset {
            _ if object.owner.is_none() => {
                let found = self.current().await?;
                self.review(&found)?;
                self.attached_interface(&found.observed)
            }
            Asset::Address(_) => {
                self.reassign(step, Some(&machine)).await?;
                self.place.interface.clone()
            }
            Asset::Disk(_) => {
                let attached = step.change(self.account.storage::<Disk>()?, object, disks::Change::Attach(self.place.at(&machine)), None).await?;
                self.attached_interface(&attached.observed.into())
            }
            Asset::Snapshot(_) | Asset::Image(_) => return Err(self.refuse("the asset cannot attach to a machine")),
        };
        Ok(Outputs::default().with(ATTACHMENT, &Attached { machine: self.scope.id.clone(), object: server.clone(), interface })?)
    }

    pub(crate) async fn detach(&self, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        if let (Asset::Address(_), Some(ObjectReference { owner: Some(_), .. })) = (self.place.asset, &self.object) {
            self.reassign(step, None).await?;
        }
        Ok(Outputs::default())
    }

    async fn reassign(&self, step: &mut Step<'_, Address, DeploymentError>, target: Option<&Observation<machines::Machine>>) -> Result<(), DeploymentError> {
        let (addresses, object) = (self.account.storage::<addresses::Address>()?, self.object()?);
        let reading = self.place.recorded.as_ref().map(async |former| {
            let declared = self.environment.machines.iter().find(|declared| declared.id == former.machine).unwrap_or(self.scope);
            let account = self.accounts.compute(&declared.capacity, Some(&former.object.identity.id)).await?;
            Ok::<_, DeploymentError>((former, account.machines().recorded(&former.object).await?))
        });
        let former = OptionFuture::from(reading).await.transpose()?;
        let former = former.as_ref().map(|(former, server)| server.as_ref().map_or(Former::Gone(&former.object.identity.id), |server| Former::Machine(former.at(server))));
        for change in addresses::Change::between(self.provider(), addresses.capabilities(), former, target.map(|machine| self.place.at(machine))) {
            step.change(addresses, object, change, None).await?;
        }
        Ok(())
    }

    pub(crate) async fn release_disk(&self, connections: &Connections<'_>, state: &Snapshot, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let departure = serde_path_to_error::deserialize::<_, Departure>(&step.request.work)?;
        let found = self.current().await?;
        let Some(Source { machine, account, server }) = self.source(&departure, &found, connections, state).await? else { return self.review(&found).map(|_| Outputs::default()) };
        let target = self.place.asset.attachment().map(async |_| self.machine(self.scope, self.server()?).await);
        self.review_target(&found, OptionFuture::from(target).await.transpose()?.as_ref())?;
        if let (Some(mount), PowerState::Running) = (&departure.mount, server.observed.power) {
            let connection = Box::pin(step.bounded(connections.open_server(machine, &server, state))).await??;
            step.bounded(mount.disable(&connection.into())).await??;
        }
        let stopped = step.change(account.machines(), &departure.attachment.object, machines::Change::Power(Power::Off), None).await?;
        self.require_stopped(&stopped, "the source machine must be stopped before detaching its disk")?;
        step.change(self.account.storage::<Disk>()?, self.object()?, disks::Change::Detach(departure.attachment.at(&stopped)), None).await?;
        Ok(Outputs::default())
    }
}

// --- [HOSTS]

pub(crate) async fn clean_departed(environment: &Environment, state: &Snapshot, host: &Id<{ Kind::Machine }>, connection: &zirbana_machine::Machine) -> Result<(), DeploymentError> {
    let Some(server) = state.held(&host.into())? else { return Ok(()) };
    let releasing = environment.disks.iter().map(async |disk| {
        let place = Place::of(Asset::Disk(disk), state.into())?;
        let left = place.departing().filter(|left| left.machine == *host && left.object == server);
        let mount = left.map(|left| left.mount(state, &place.address)).transpose()?.flatten();
        OptionFuture::from(mount.map(async |mount| mount.release(connection).await)).await.transpose()?;
        Ok::<_, DeploymentError>(())
    });
    let outcomes = iter::zip(&environment.disks, join_all(releasing).await);
    DeploymentError::all(outcomes.filter_map(|(disk, outcome)| Some(outcome.err()?.at(&disk.id))))
}
