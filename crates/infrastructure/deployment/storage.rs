use core::{net::IpAddr, num::NonZero};

use futures::future::{OptionFuture, join};
use futures::{TryStreamExt, stream};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::json;
use zirbana::machine::assets::{AddressFamily, Asset, DiskPlacement, DiskSlot, ReservedAddress};
use zirbana::project::{Rename, Renames};
use zirbana::reference::{self, Id, Kind, Origin, Segment};
use zirbana::{environment::Environment, machine::Machine};
use zirbana::{names::Name, quantities::Size};
use zirbana_accounts::{Lookup, Observation, ProviderError, Recorded, Standing, is_same};
use zirbana_compute::addresses::{self, Address};
use zirbana_compute::disks::{self, Disk, Image, Placement, Snapshot};
use zirbana_compute::machines::{self, Power, PowerState};
use zirbana_compute::quotas::{Order, Quota};
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_provisioning::supplier::Native;

use crate::accounts::compute::{kind, provider};
use crate::accounts::providers::{Account, ComputeResource};
use crate::accounts::{Accounts, AssetDetails, providers};
use crate::changes::{DesiredAction, DesiredChange, acquisition_action, overlay, resource_settings};
use crate::inventory::{Inventory, each};
use crate::machines::connections::Connections;
use crate::suppliers::{Identities, obtain};
use crate::{DeploymentError, state};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod filesystems;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const ATTACHMENT: &str = "attachment";
pub(crate) const OBSERVED: &str = "observed";

// --- [TYPES] ---------------------------------------------------------------------------

macro_rules! supplied {
    ($work:expr, $supplier:ident => $use:expr) => { supplied!($work, $supplier => $use; Disk, Snapshot, Address, Image) };
    ($work:expr, $supplier:ident => $use:expr; $($kind:ident),+) => {
        match $work.asset {
            $(Asset::$kind(_) => {
                let $supplier = $work.provider.storage::<$kind>()?;
                $use
            })+
        }
    };
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Attached {
    machine: Id<{ Kind::Machine }>,
    pub(crate) object: Recorded,
    pub(crate) interface: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Departure {
    attachment: Attached,
    stops_machine: bool,
}

impl Rename for Attached {
    fn renamed(self, renames: &Renames) -> Self { Self { machine: self.machine.renamed(renames), ..self } }
}

impl Rename for Departure {
    fn renamed(self, renames: &Renames) -> Self { Self { attachment: self.attachment.renamed(renames), ..self } }
}

pub(crate) struct Place<'definition> {
    pub on: Option<&'definition Name>,
    pub from: Option<Name>,
}

impl<'definition> Place<'definition> {
    pub(crate) fn of(asset: Asset<'definition>, state: &state::Snapshot) -> Result<Self, DeploymentError> {
        Ok(Self { on: target(asset).map(Id::name), from: attached(&asset.address(), state)?.map(|held| held.machine.name().clone()) })
    }

    pub(crate) fn left(&self) -> Option<&Name> { self.from.as_ref().filter(|from| self.on != Some(*from)) }

    pub(crate) fn meets(&self, other: &Self) -> bool {
        let machines = [other.on, other.from.as_ref()];
        self.on.into_iter().chain(&self.from).any(|machine| machines.contains(&Some(machine)))
    }
}

pub(crate) struct Observed {
    pub found: Option<Observation<AssetDetails>>,
    pub standing: Vec<reference::Address>,
    pub quotas: Option<Vec<Result<Quota, ProviderError>>>,
    pub refused: Option<DeploymentError>,
}

pub(crate) struct AssetWork<'definition> {
    asset: Asset<'definition>,
    scope: &'definition Machine,
    accounts: Accounts,
    provider: Account,
    source: Option<Recorded>,
    holder: Option<Recorded>,
    held: Option<Recorded>,
    previous: Option<Attached>,
    environment: &'definition Environment,
}

impl<'definition> AssetWork<'definition> {
    pub(crate) async fn open(address: &reference::Address, environment: &'definition Environment, accounts: &Accounts, identities: Identities<'_>) -> Result<Self, DeploymentError> {
        let declared = |wanted: &reference::Address| environment.assets().find(|held| held.address() == *wanted).ok_or_else(|| refused(address, "its declared source asset is missing"));
        let asset = declared(address)?;
        let placed = asset.dependency().filter(|_| asset.machine().is_none()).map_or(Ok(asset), |source| declared(&source))?;
        let scope = placed.machine().and_then(|id| environment.machines.iter().find(|machine| machine.id == *id));
        let scope = scope.ok_or_else(|| refused(address, "the asset has no configured provider location"))?;
        let placement = match placed {
            Asset::Disk(disk) => disk.placement.clone(),
            Asset::Address(reserved) => reserved.resource_group.clone().map(DiskPlacement::ResourceGroup),
            Asset::Image(_) | Asset::Snapshot(_) => None,
        };
        let accounts = accounts.scope(placed.credential_scope().or_else(|| scope.capacity.credential_scope()));
        let source = asset.dependency().map(|origin| identities.held(&origin)).transpose()?.flatten();
        let holder = target(asset).map(|machine| identities.held(&machine.into())).transpose()?.flatten();
        let held = identities.acquired(address, asset.origin(), provider(&scope.capacity))?;
        let missing = match (asset, &held) {
            (Asset::Disk(disk), None) if disk.origin == Origin::Create => match providers::Place::of_capacity(&scope.capacity, scope.origin.id()) {
                Some(providers::Place::Incus { pool: None, .. }) if disk.placement.is_none() => Some("a new Incus disk needs a storage pool on the machine or disk"),
                Some(providers::Place::Digitalocean { region: None }) if disk.detached => Some("a detached DigitalOcean disk needs a region on its machine"),
                Some(providers::Place::Aws { zone: None, .. }) if disk.detached => Some("a detached AWS disk needs a zone on its machine"),
                _ => None,
            },
            _ => None,
        };
        missing.map_or(Ok(()), |reason| Err(refused(address, reason)))?;
        let locate = holder.as_ref().filter(|_| held.is_none() && follows_server(asset, scope));
        let location = OptionFuture::from(locate.map(async |machine| {
            let account = accounts.compute(&scope.capacity, Some(&machine.identity.id)).await?;
            Ok::<_, DeploymentError>(account.machines().require(machine).await?.location)
        }))
        .await
        .transpose()?;
        let provider = accounts.placed(&scope.capacity, scope.origin.id(), placement.as_ref(), location.as_ref()).await?;
        let previous = attached(address, identities.state)?;
        Ok(Self { asset, scope, accounts, provider, source, holder, held, previous, environment })
    }

    fn refuse(&self, reason: impl Into<String>) -> DeploymentError { refused(&self.asset.address(), reason) }

    pub(crate) fn provider(&self) -> zirbana_accounts::Provider { self.provider.machines().provider() }

    fn is_same(&self, left: &str, right: &str) -> bool { is_same(self.provider(), left, right) }

    fn destination(&self) -> Option<&str> { self.holder.as_ref().map(|held| held.identity.id.as_str()).or_else(|| self.scope.origin.id()) }

    pub(crate) async fn guest_disk(&self) -> Result<filesystems::GuestDisk, DeploymentError> {
        let disk = self.provider.storage::<Disk>()?.require(self.object()?).await?;
        let holder = self.holder.as_ref().ok_or_else(|| self.refuse("the filesystem needs an attached machine"))?;
        let machine = self.machine(self.scope, holder).await?;
        filesystems::GuestDisk::of(&self.asset.address(), self.provider.machines().provider(), &disk.identity, disk.name.as_deref(), &disk.observed, &machine)?
            .ok_or_else(|| self.refuse("the disk has no settled attachment to its declared machine"))
    }

    // --- [OBSERVATION]

    async fn look(&self) -> Result<Option<Observation<AssetDetails>>, DeploymentError> {
        Ok(match (&self.held, self.asset.origin().id()) {
            (Some(held), _) => self.recorded(held).await?,
            (None, Some(id)) => supplied!(self, supplier => supplier.read(Lookup::Id(id)).await?.map(|found| found.map(AssetDetails::from))),
            (None, None) => None,
        })
    }

    fn admit(&self, found: &Observation<AssetDetails>) -> Result<(), DeploymentError> {
        let existing = matches!(self.asset.origin(), Origin::Existing(_));
        let ready = || existing.then(|| self.usable(found)).transpose().map(drop);
        let Asset::Disk(disk) = self.asset else { return ready() };
        let AssetDetails::Disk(observed) = &found.observed else { return Err(self.refuse("the supplier did not report a disk")) };
        let provider = self.provider();
        let available_zone = found.location.zone.as_deref();
        let wanted_zone = self.scope.capacity.provider_scope().and_then(|scope| scope.location.zone());
        let suitable = available_zone.zip(wanted_zone).is_none_or(|(available, wanted)| is_same(provider, available, wanted));
        (disk.detached || suitable).ok_or_else(|| self.refuse("the disk and its declared machine are in different zones"))?;
        let moving = self.previous.as_ref().filter(|previous| self.asset.attachment() != Some(&previous.machine));
        match observed.attached.as_slice() {
            [] => (),
            [held] if moving.is_some_and(|previous| held.is_at(provider, &previous.object.identity.id, previous.interface.as_deref())) =>
                (!existing).ok_or_else(|| self.refuse("`existing` leaves this attachment in place. Use `adopt` to move it"))?,
            [held] if !disk.detached && self.destination().is_some_and(|id| held.is_at(provider, id, interface(self.asset).as_deref())) => (),
            [_] if disk.detached && moving.is_none() && existing => (),
            [_] => return Err(self.refuse("the disk is attached to another machine or interface. Restore its recorded attachment or detach it first")),
            _ => return Err(self.refuse("the disk is attached to several machines")),
        }
        match disk.size.filter(|_| !existing).map(|Size(bytes)| observed.growth(bytes, provider)) {
            Some(Standing::Refused(reason)) => return Err(self.refuse(reason.to_string())),
            Some(Standing::Settled | Standing::Differs | Standing::Underway) | None => (),
        }
        let is_of_kind = disk.kind.as_ref().map(kind).zip(observed.kind.as_ref()).is_none_or(|(stated, held)| {
            self.is_same(&stated.name, &held.name) && [(stated.iops, held.iops), (stated.throughput, held.throughput)].into_iter().all(|(stated, held)| stated.is_none() || stated == held)
        });
        is_of_kind.ok_or_else(|| self.refuse("has another `kind`, which stays as it was ordered. Restore the former one, or declare another disk from a snapshot"))?;
        ready()
    }

    pub(crate) async fn recorded(&self, held: &Recorded) -> Result<Option<Observation<AssetDetails>>, DeploymentError> {
        Ok(supplied!(self, supplier => supplier.recorded(held).await?.map(|found| found.map(AssetDetails::from))))
    }

    async fn quotas(&self) -> Vec<Result<Quota, ProviderError>> {
        let read = async |order: Order<'_>| self.provider.compute().quotas(order, Timestamp::now()).await.unwrap_or_else(|error| vec![Err(error)]);
        match self.asset {
            Asset::Disk(disk) if let Some(Size(bytes)) = disk.size => read(Order::Disk(disks::Request { bytes, kind: disk.kind.as_ref().map(kind).as_ref(), snapshot: None })).await,
            Asset::Snapshot(_) => read(Order::Snapshot).await,
            Asset::Address(address) => read(Order::Address(family(address))).await,
            Asset::Disk(_) | Asset::Image(_) => Vec::new(),
        }
    }

    fn is_ordered(&self) -> bool { self.held.is_none() && self.asset.origin().id().is_none() }

    fn usable(&self, found: &Observation<AssetDetails>) -> Result<(), DeploymentError> {
        let is_placed = self.asset.attachment().is_none() || self.destination().is_some_and(|id| self.is_attached(found, id));
        self.is_grown(found).ok_or_else(|| self.refuse("is not ready at its declared size, and `existing` never changes it. `adopt` takes it over"))?;
        is_placed.ok_or_else(|| self.refuse("is not attached to its declared machine, and `existing` never changes it. `adopt` takes it over"))?;
        Ok(())
    }

    fn is_grown(&self, found: &Observation<AssetDetails>) -> bool {
        found.ready
            && match (self.asset, &found.observed) {
                (Asset::Disk(disk), AssetDetails::Disk(Disk { bytes, .. })) => disk.size.is_none_or(|Size(wanted)| bytes.is_some_and(|held| held >= wanted.get())),
                _ => true,
            }
    }

    fn is_attached(&self, found: &Observation<AssetDetails>, machine: &str) -> bool {
        let (provider, wanted) = (self.provider.machines().provider(), interface(self.asset));
        found.ready
            && match &found.observed {
                AssetDetails::Address(address) => address.is_at(provider, machine, wanted.as_deref()),
                observed => observed.attachments().iter().any(|held| held.is_at(provider, machine, wanted.as_deref())),
            }
    }

    fn is_placed(&self, found: &Observation<AssetDetails>) -> bool {
        self.previous.as_ref().is_some_and(|previous| {
            self.asset.attachment() == Some(&previous.machine)
                && self.holder.as_ref() == Some(&previous.object)
                && self.is_attached(found, &previous.object.identity.id)
                && previous.interface == self.attached_interface(&found.observed)
        })
    }

    fn attached_interface(&self, observed: &AssetDetails) -> Option<String> {
        match observed {
            AssetDetails::Disk(disk) => disk.attached.first()?.interface.clone(),
            _ => interface(self.asset),
        }
    }

    // --- [CHANGES]

    pub(crate) async fn acquire(&self, state: &state::Snapshot, step: &mut Step<'_, reference::Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let source = || self.source.as_ref().ok_or_else(|| self.refuse("its source is not ready"));
        let ordered = step.request.work.get("size").map(serde_path_to_error::deserialize::<_, Size>).transpose()?;
        let (held, found) = match self.asset {
            Asset::Disk(disk) =>
                self.obtained::<Disk>(step, async |ordering| {
                    let bytes = ordered.ok_or_else(|| self.refuse("a new disk needs a size"))?.0;
                    let snapshot = disk.snapshot.as_ref().map(|_| source()).transpose()?;
                    Ok(ordering.create(self.provider.storage()?, disks::Request { bytes, kind: disk.kind.as_ref().map(kind).as_ref(), snapshot }).await?)
                })
                .await?,
            Asset::Snapshot(_) =>
                self.obtained::<Snapshot>(step, async |ordering| Ok(ordering.create(self.provider.storage()?, &self.provider.storage::<Disk>()?.require(source()?).await?).await?)).await?,
            Asset::Address(address) =>
                self.obtained::<Address>(step, async |ordering| {
                    let machine = OptionFuture::from(self.holder.as_ref().map(|holder| self.machine(self.scope, holder))).await.transpose()?;
                    Ok(ordering.create(self.provider.storage()?, addresses::Request { family: family(address), machine: machine.as_ref() }).await?)
                })
                .await?,
            Asset::Image(_) =>
                self.obtained::<Image>(step, async |ordering| {
                    let holder = self.holder.as_ref().ok_or_else(|| self.refuse("the image source does not have a recorded machine allocation"))?;
                    let machine = self.machine(self.scope, holder).await?;
                    self.check_stopped(&machine, "capture requires the recorded source machine to be stopped")?;
                    Ok(ordering.create(self.provider.storage()?, &machine).await?)
                })
                .await?,
        };
        self.admit(&found)?;
        let origin = self.asset.origin();
        let found = match (origin, ordered.filter(|_| !self.is_ordered())) {
            (Origin::Existing(_), _) | (_, None) => found,
            (_, Some(_)) if matches!(found.observed, AssetDetails::Disk(Disk { bytes: None, .. })) => return Err(self.refuse("the provider did not report the recorded disk's capacity")),
            (_, Some(Size(bytes))) => step.change(self.provider.storage::<Disk>()?, &held, disks::Change::Grow(bytes), None).await?.map(AssetDetails::from),
        };
        let outputs = state::object(step, &held, origin)?.with(OBSERVED, &found.observed)?;
        match self.asset {
            Asset::Disk(_) => filesystems::record_initialization(state, &held, step, outputs),
            Asset::Snapshot(_) | Asset::Address(_) | Asset::Image(_) => Ok(outputs),
        }
    }

    async fn obtained<T: Native + ComputeResource>(
        &self,
        step: &mut Step<'_, reference::Address, DeploymentError>,
        create: impl AsyncFnOnce(&mut Step<'_, reference::Address, DeploymentError>) -> Result<Observation<T>, DeploymentError>,
    ) -> Result<(Recorded, Observation<AssetDetails>), DeploymentError>
    where
        AssetDetails: From<T>,
    {
        let (held, found) = obtain(self.provider.storage::<T>()?, self.asset.origin(), self.held.clone(), step, create).await?;
        Ok((held, found.map(AssetDetails::from)))
    }

    pub(crate) async fn attach(&self, step: &mut Step<'_, reference::Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let held = self.object()?;
        let holder = self.holder.as_ref().ok_or_else(|| self.refuse("the attachment target has no verified provider allocation"))?;
        let (machine, slot) = (self.machine(self.scope, holder).await?, interface(self.asset));
        let place = Placement { machine: &machine, interface: slot.as_deref() };
        let previous = self.previous.as_ref().filter(|previous| !self.is_same(&previous.object.identity.id, &holder.identity.id));
        let observed = match (self.asset, previous) {
            _ if held.owner.is_none() => {
                let found = self.recorded(held).await?.ok_or_else(|| self.refuse("was not found at its declared native identity"))?;
                self.admit(&found)?;
                found.observed
            }
            (Asset::Address(_), Some(previous)) if Address::moves_directly(self.provider.machines().provider()) =>
                step.change(self.provider.storage::<Address>()?, held, addresses::Change::Move { from: &previous.object.identity.id, to: place }, None).await?.observed.into(),
            (Asset::Address(_), previous) => {
                self.leave(step, previous).await?;
                step.change(self.provider.storage::<Address>()?, held, addresses::Change::Assign(place), None).await?.observed.into()
            }
            (Asset::Disk(_), _) => step.change(self.provider.storage::<Disk>()?, held, disks::Change::Attach(place), None).await?.observed.into(),
            (Asset::Snapshot(_) | Asset::Image(_), _) => return Err(self.refuse("the asset cannot attach to a machine")),
        };
        let interface = self.attached_interface(&observed);
        Ok(Outputs::default().with(ATTACHMENT, &Attached { machine: self.scope.id.clone(), object: holder.clone(), interface })?)
    }

    pub(crate) async fn detach(&self, step: &mut Step<'_, reference::Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        OptionFuture::from(matches!(self.asset, Asset::Address(_)).then(|| self.leave(step, self.previous.as_ref()))).await.transpose()?;
        Ok(Outputs::default())
    }

    async fn leave(&self, step: &mut Step<'_, reference::Address, DeploymentError>, previous: Option<&Attached>) -> Result<(), DeploymentError> {
        let Some(Attached { machine, object, interface }) = previous else { return Ok(()) };
        let held = self.object()?;
        let Some(_) = held.owner else { return Ok(()) };
        let location = self.environment.machines.iter().find(|declared| declared.id == *machine).unwrap_or(self.scope);
        let holder = self.machine(location, object).await?;
        let place = Placement { machine: &holder, interface: interface.as_deref() };
        drop(step.change(self.provider.storage::<Address>()?, held, addresses::Change::Unassign(place), None).await?);
        Ok(())
    }

    pub(crate) async fn release_disk(&self, connections: &Connections<'_>, state: &state::Snapshot, step: &mut Step<'_, reference::Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let Departure { attachment: Attached { machine, object, interface: slot }, stops_machine } = serde_path_to_error::deserialize(&step.request.work)?;
        let held = self.object()?;
        let supplier = self.provider.storage::<Disk>()?;
        let disk = supplier.require(held).await?;
        let provider = supplier.provider();
        match disk.observed.attached.as_slice() {
            [] => return Ok(Outputs::default()),
            [at] if self.asset.attachment().is_some() && self.destination().is_some_and(|id| at.is_at(provider, id, interface(self.asset).as_deref())) => return Ok(Outputs::default()),
            [at] if at.is_at(provider, &object.identity.id, slot.as_deref()) => (),
            _ => return Err(self.refuse("the disk no longer has its recorded attachment")),
        }
        held.owner.is_some().ok_or_else(|| self.refuse("`existing` leaves this attachment in place. Use `adopt` to move it"))?;
        let destination = self.asset.attachment().map(async |_| {
            let target = self.holder.as_ref().ok_or_else(|| self.refuse("the replacement machine has no verified provider allocation"))?;
            let destination = self.machine(self.scope, target).await?;
            Placement { machine: &destination, interface: interface(self.asset).as_deref() }.accepts(provider, &disk.identity, &disk.location).map_err(|reason| self.refuse(reason.to_string()))
        });
        OptionFuture::from(destination).await.transpose()?;
        let declared = self.environment.machines.iter().chain(state.declared.iter().flat_map(|recorded| &recorded.machines)).find(|declared| declared.id == machine);
        let declared = declared.ok_or_else(|| self.refuse("the recorded attachment has no source machine declaration"))?;
        let account = self.accounts.compute(&declared.capacity, Some(&object.identity.id)).await?;
        let machines = account.machines();
        let current = machines.require(&object).await?;
        let source = Placement { machine: &current, interface: slot.as_deref() };
        source.accepts(provider, &disk.identity, &current.location).map_err(|reason| self.refuse(reason.to_string()))?;
        (!stops_machine || !current.observed.ephemeral_data || current.observed.power == PowerState::Stopped)
            .ok_or_else(|| self.refuse("stopping the source machine can discard its local storage. Stop it after preserving that data"))?;
        let shutdown = stops_machine.then(async || {
            let active = current.observed.power;
            OptionFuture::from((active != PowerState::Stopped).then(|| connections.exclusive(state, machine.name(), &declared.capacity, &object))).await.transpose()?;
            let disable = (active == PowerState::Running).then(async || {
                let mount = filesystems::boot_mount(state, &self.asset.address(), &object)?.ok_or_else(|| self.refuse("the disk has no recorded mount on its source machine"))?;
                let connection = Box::pin(step.bounded(connections.open_instance(declared, &current, state.into()))).await??;
                step.bounded(mount.disable(&connection.into())).await??;
                Ok::<_, DeploymentError>(())
            });
            OptionFuture::from(disable).await.transpose()?;
            Ok::<_, DeploymentError>(step.change(machines, &object, machines::Change::Power(Power::Off), None).await?)
        });
        let holder = OptionFuture::from(shutdown).await.transpose()?.unwrap_or(current);
        self.check_stopped(&holder, "the source machine must be stopped before detaching its disk")?;
        step.change(supplier, held, disks::Change::Detach(Placement { machine: &holder, interface: slot.as_deref() }), None).await?;
        Ok(Outputs::default())
    }

    pub(crate) async fn remove(&self, held: &Recorded, step: &mut Step<'_, reference::Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        supplied!(self, supplier => step.remove(supplier, held).await?);
        Ok(Outputs::default())
    }

    // --- [HOLDERS]

    fn object(&self) -> Result<&Recorded, DeploymentError> { self.held.as_ref().ok_or_else(|| self.refuse("has no recorded native identity")) }

    async fn machine(&self, machine: &Machine, holder: &Recorded) -> Result<Observation<machines::Machine>, DeploymentError> {
        Ok(self.accounts.compute(&machine.capacity, Some(&holder.identity.id)).await?.machines().require(holder).await?)
    }

    fn check_stopped(&self, machine: &Observation<machines::Machine>, reason: &str) -> Result<(), DeploymentError> {
        (machine.observed.power == PowerState::Stopped).ok_or_else(|| self.refuse(reason))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PLACEMENT]

pub(crate) fn attached(address: &reference::Address, state: &state::Snapshot) -> Result<Option<Attached>, DeploymentError> { state.output(&address.child(Segment::Attachment), ATTACHMENT) }

pub(crate) fn attached_machine(address: &reference::Address, state: &state::Snapshot) -> Result<Option<Id<{ Kind::Machine }>>, DeploymentError> {
    attached(address, state).map(|held| held.map(|held| held.machine))
}

fn target(asset: Asset<'_>) -> Option<&Id<{ Kind::Machine }>> {
    match asset {
        Asset::Image(image) => Some(&image.machine),
        Asset::Address(_) | Asset::Disk(_) | Asset::Snapshot(_) => asset.attachment(),
    }
}

pub(crate) fn reserved<'stated>(environment: &'stated Environment, machine: &'stated Id<{ Kind::Machine }>) -> impl Iterator<Item = reference::Address> + 'stated {
    environment.assets().filter(move |asset| matches!(asset, Asset::Address(_)) && asset.attachment() == Some(machine)).map(Asset::address)
}

pub(crate) fn acquired_ip(state: &state::Snapshot, address: &reference::Address) -> Result<Option<IpAddr>, DeploymentError> {
    Ok(state.output::<AssetDetails>(address, OBSERVED)?.and_then(|held| held.ip()))
}

fn follows_server(asset: Asset<'_>, machine: &Machine) -> bool {
    matches!(asset, Asset::Disk(disk) if !disk.detached && disk.origin == Origin::Create)
        && providers::Place::of_capacity(&machine.capacity, machine.origin.id()).is_some_and(providers::Place::follows_server)
}

pub(crate) fn order(asset: Asset<'_>, environment: &Environment, state: &state::Snapshot) -> Result<DesiredChange, DeploymentError> {
    let machine = asset.machine().and_then(|id| environment.machines.iter().find(|machine| machine.id == *id));
    let location = machine.and_then(|machine| machine.capacity.provider_scope());
    let work = overlay(resource_settings(&asset, &["id", "aliases", "protect"])?, json!({ "location": serde_json::to_value(location)? }));
    let purchase = DesiredChange::new(asset.address(), DesiredAction::Supplied(acquisition_action(asset.origin())), work).needing(asset.dependency());
    let previous = state.record(&asset.address()).and_then(|record| record.standing.as_ref());
    let server = machine.filter(|machine| follows_server(asset, machine)).map(|machine| reference::Address::from(&machine.id));
    Ok(purchase.needing(server.filter(|server| previous.is_none_or(|order| order.dependencies.contains(server)))))
}

// --- [DEPARTURES]

pub(crate) fn departure(asset: Asset<'_>, state: &state::Snapshot) -> Result<Option<DesiredChange>, DeploymentError> {
    let address = asset.address();
    let Some(departure) = departure_from(asset, state)? else { return Ok(None) };
    let work = serde_json::to_value(&departure)?;
    Ok(Some(DesiredChange::new(address.child(Segment::Attachment).child(Segment::Release), DesiredAction::Recorded, work).needing([address])))
}

pub(crate) async fn stopped_source(
    asset: Asset<'_>,
    connections: &Connections<'_>,
    state: &state::Snapshot,
    observed: &Observation<AssetDetails>,
    inventory: &Inventory,
) -> Result<Option<Name>, DeploymentError> {
    let Asset::Disk(disk) = asset else { return Ok(None) };
    let environment = connections.environment;
    let address = asset.address();
    let Some(provider) = environment.machines.iter().find(|machine| machine.id == disk.on).and_then(|machine| provider(&machine.capacity)) else { return Ok(None) };
    let server = |name: &Name| inventory.machines.get(name)?.server.as_ref();
    let destination = asset.attachment().and_then(|machine| server(machine.name()));
    destination
        .map(|machine| Placement { machine, interface: interface(asset).as_deref() }.accepts(provider, &observed.identity, &observed.location))
        .transpose()
        .map_err(|reason| refused(&address, reason.to_string()))?;
    let Some(Departure { attachment, stops_machine }) = departure_from(asset, state)? else { return Ok(None) };
    let source = attachment.machine.name();
    let attached = observed.observed.attachments().iter().any(|held| held.is_at(provider, &attachment.object.identity.id, None));
    let exclusive = (attached && stops_machine).then(async || {
        let declared = environment.machines.iter().chain(state.declared.iter().flat_map(|named| &named.machines)).find(|machine| machine.id == attachment.machine);
        let declared = declared.ok_or_else(|| refused(&address, "the recorded attachment has no source machine declaration"))?;
        connections.exclusive(state, source, &declared.capacity, &attachment.object).await
    });
    OptionFuture::from(exclusive).await.transpose()?;
    let Some(machine) = server(source).filter(|machine| attached && machine.identity == attachment.object.identity) else { return Ok(None) };
    Placement { machine, interface: attachment.interface.as_deref() }.accepts(provider, &observed.identity, &machine.location).map_err(|reason| refused(&address, reason.to_string()))?;
    let stopped = machine.observed.power == PowerState::Stopped;
    (stops_machine || stopped).ok_or_else(|| refused(&address, format!("stop machine:{source} before detaching its disk")))?;
    (stopped || !machine.observed.ephemeral_data).ok_or_else(|| refused(&address, format!("stopping machine:{source} can discard its local storage. Stop it after preserving that data")))?;
    Ok(stops_machine.then(|| source.clone()))
}

fn departure_from(asset: Asset<'_>, state: &state::Snapshot) -> Result<Option<Departure>, DeploymentError> {
    let Asset::Disk(disk) = asset else { return Ok(None) };
    let address = asset.address();
    let target = asset.attachment().map(|target| state.held(&target.into())).transpose()?.flatten();
    let left = attached(&address, state)?.filter(|previous| {
        asset.attachment() != Some(&previous.machine)
            && target.as_ref().is_none_or(|target| target.identity != previous.object.identity || target.account != previous.object.account || target.scope != previous.object.scope)
    });
    left.map(|attachment| {
        let stops_machine = attachment.object.owner.is_some() && !matches!(disk.origin, Origin::Existing(_)) && filesystems::boot_mount(state, &address, &attachment.object)?.is_some();
        Ok(Departure { attachment, stops_machine })
    })
    .transpose()
}

pub(crate) async fn clean_departed(environment: &Environment, state: &state::Snapshot, host: &Id<{ Kind::Machine }>, connection: &zirbana_machine::Machine) -> Result<(), DeploymentError> {
    let Some(held) = state.held(&host.into())? else { return Ok(()) };
    let mounts = environment.assets().filter_map(|asset| {
        let departure = departure_from(asset, state).transpose()?;
        departure
            .and_then(|source| match source.attachment {
                Attached { machine, object, .. } if machine == *host && object == held => filesystems::boot_mount(state, &asset.address(), &held),
                _ => Ok(None),
            })
            .transpose()
    });
    stream::iter(mounts).try_for_each(async |mount| Ok(mount.release(connection).await?)).await
}

// --- [OBSERVATION]

pub(crate) async fn observe(environment: &Environment, accounts: &Accounts, state: &state::Snapshot, bound: NonZero<usize>) -> Vec<(reference::Address, Result<Observed, DeploymentError>)> {
    each(environment.assets(), bound, async |asset| {
        let address = asset.address();
        let read = async {
            let work = AssetWork::open(&address, environment, accounts, state.into()).await?;
            let previous_mount = work.previous.as_ref().filter(|_| matches!(asset, Asset::Disk(disk) if disk.filesystem.is_none() && !disk.detached));
            previous_mount
                .map(|previous| filesystems::boot_mount(state, &address, &previous.object))
                .transpose()?
                .flatten()
                .is_none()
                .ok_or_else(|| refused(&address, "a recorded filesystem stays mounted until its disk is detached"))?;
            let (found, quotas) = join(work.look(), OptionFuture::from(work.is_ordered().then(|| work.quotas()))).await;
            let found = found?;
            let refused = found.as_ref().map(|found| work.admit(found)).transpose().err();
            let admitted = found.as_ref().filter(|_| refused.is_none());
            let stands = admitted.filter(|disk| work.held.is_some() && work.is_grown(disk)).map(|_| address.clone());
            let placed = admitted.filter(|observed| work.is_placed(observed)).map(|_| address.child(Segment::Attachment));
            Ok(Observed { found, standing: stands.into_iter().chain(placed).collect(), quotas, refused })
        };
        (address.clone(), read.await)
    })
    .await
}

const fn family(address: &ReservedAddress) -> addresses::AddressFamily<'static> {
    match address.family {
        AddressFamily::Ipv4 => addresses::AddressFamily::Ipv4,
        AddressFamily::Ipv6 => addresses::AddressFamily::Ipv6(None),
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

pub(crate) fn refused(address: &reference::Address, reason: impl Into<String>) -> DeploymentError { DeploymentError::Resource { address: Box::new(address.clone()), reason: reason.into() } }
