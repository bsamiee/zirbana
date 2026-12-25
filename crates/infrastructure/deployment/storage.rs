use core::num::NonZero;
use std::borrow::Cow;

use futures::future::OptionFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zirbana::environment::Environment;
use zirbana::machine::Machine;
use zirbana::machine::assets::{AddressFamily, Asset, DiskPlacement, DiskSlot, DiskSnapshot, SnapshotSource};
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{self, Id, Kind, Origin, Segment};
use zirbana_accounts::{Lookup, Observation, Recorded, Supplier, is_same};
use zirbana_compute::addresses::{self, Address};
use zirbana_compute::disks::{self, Disk, Placement, Snapshot};
use zirbana_compute::images::Image;
use zirbana_compute::machines::{self, PowerState};
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_provisioning::supplier::Native;

use crate::accounts::providers::Account;
use crate::accounts::{Accounts, AssetDetails};
use crate::changes::{joined, stated};
use crate::inventory::each;
use crate::machines::servers::located;
use crate::suppliers::{Identities, obtain};
use crate::{DeploymentError, state};

// --- [TYPES] ---------------------------------------------------------------------------

macro_rules! supplied {
    ($work:expr, $supplier:ident => $use:expr) => {
        match $work.asset {
            Asset::Disk(_) => {
                let $supplier = $work.provider.storage::<Disk>()?;
                $use
            }
            Asset::Snapshot(_) => {
                let $supplier = $work.provider.storage::<Snapshot>()?;
                $use
            }
            Asset::Address(_) => {
                let $supplier = $work.provider.addresses()?;
                $use
            }
            Asset::Image(_) => {
                let $supplier = $work.provider.storage::<Image>()?;
                $use
            }
        }
    };
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Attached {
    machine: Id<{ Kind::Machine }>,
    object: Recorded,
    interface: Option<String>,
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
        let refuse = |reason: &str| refused(address, reason);
        let declared = |wanted: &reference::Address| environment.assets().find(|held| held.address() == *wanted).ok_or_else(|| refuse("its declared source asset is missing"));
        let asset = declared(address)?;
        let host = |stated: Asset<'definition>| {
            let placed = match stated {
                Asset::Snapshot(DiskSnapshot { source: SnapshotSource::Disk(disk), .. }) => declared(&disk.into())?,
                _ => stated,
            };
            let scope = placed.machine().and_then(|id| environment.machines.iter().find(|machine| machine.id == *id)).ok_or_else(|| refuse("the asset has no configured provider location"))?;
            Ok::<_, DeploymentError>((placed, scope))
        };
        let (location, scope) = host(asset)?;
        let placement = match location {
            Asset::Disk(disk) => disk.placement.clone(),
            Asset::Address(reserved) => reserved.resource_group.clone().map(DiskPlacement::ResourceGroup),
            Asset::Image(_) | Asset::Snapshot(_) => None,
        };
        let accounts = accounts.scope(location.credential_scope().or_else(|| scope.capacity.credential_scope()));
        let source = asset.dependency().map(|origin| identities.held(&origin)).transpose()?.flatten();
        let provider = accounts.placed(&scope.capacity, scope.origin.id(), placement).await?;
        let holder = target(asset).map(|machine| identities.held(&machine.into())).transpose()?.flatten();
        let held = identities.acquired(address, asset.origin())?;
        let previous = attached(address, identities.state)?;
        Ok(Self { asset, scope, accounts, provider, source, holder, held, previous, environment })
    }

    fn refuse(&self, reason: impl Into<String>) -> DeploymentError { refused(&self.asset.address(), reason) }

    fn is_same(&self, left: &str, right: &str) -> bool { is_same(self.provider.machines().provider(), left, right) }

    // --- [OBSERVATION]

    pub(crate) async fn look(&self) -> Result<Option<Observation<AssetDetails>>, DeploymentError> {
        let lookup = self.held.as_ref().map(|held| held.identity.id.as_str()).or(self.asset.origin().id());
        let Some(id) = lookup else { return Ok(None) };
        let found = supplied!(self, supplier => supplier.read(Lookup::Id(id)).await?.map(|found| found.map(AssetDetails::from)));
        let is_recorded = found.as_ref().zip(self.held.as_ref()).is_none_or(|(found, held)| found.is(self.provider.machines().provider(), &held.identity));
        is_recorded.ok_or_else(|| self.refuse("has a different native identity from the recorded one"))?;
        match (found, self.asset.origin()) {
            (Some(found), Origin::Existing(_)) => self.usable(found).map(Some),
            (found, _) => Ok(found),
        }
    }

    fn usable(&self, found: Observation<AssetDetails>) -> Result<Observation<AssetDetails>, DeploymentError> {
        let is_placed = |holder: &Recorded| self.asset.attachment().is_none() || self.is_attached(&found, &holder.identity.id);
        self.is_grown(&found).ok_or_else(|| self.refuse("is not ready at its declared size, and `existing` never changes it. `adopt` takes it over"))?;
        self.holder.as_ref().is_none_or(is_placed).ok_or_else(|| self.refuse("is not attached to its declared machine, and `existing` never changes it. `adopt` takes it over"))?;
        Ok(found)
    }

    fn size(&self) -> Option<NonZero<u64>> { if let Asset::Disk(disk) = self.asset { disk.size.map(|size| size.0) } else { None } }

    fn is_grown(&self, found: &Observation<AssetDetails>) -> bool {
        let held = if let AssetDetails::Disk(Disk { bytes, .. }) = found.observed { bytes } else { None };
        found.ready && self.size().is_none_or(|size| held.is_some_and(|held| held >= size.get()))
    }

    fn is_attached(&self, found: &Observation<AssetDetails>, machine: &str) -> bool {
        let wanted = interface(self.asset);
        let is_at = |held: &disks::Attachment| self.is_same(&held.machine, machine) && wanted.as_deref().is_none_or(|wanted| held.interface.as_deref().is_some_and(|held| self.is_same(wanted, held)));
        found.ready
            && match &found.observed {
                AssetDetails::Address(address) => address.is_at(self.provider.machines().provider(), machine, wanted.as_deref()),
                observed => observed.attachments().iter().any(is_at),
            }
    }

    pub(crate) fn stands(&self, found: &Observation<AssetDetails>) -> bool {
        let is_owned = || supplied!(self, supplier => Ok::<_, DeploymentError>(!supplier.marks()));
        let is_held = self.held.as_ref().is_some_and(|held| held.owner.is_some_and(|owner| found.is_owned_by(owner)) || found.owner.is_none() && is_owned().unwrap_or(false));
        let is_read = matches!(self.asset.origin(), Origin::Existing(_)) && self.held.is_some();
        (is_held || is_read) && self.is_grown(found)
    }

    pub(crate) fn is_placed(&self, found: &Observation<AssetDetails>) -> bool {
        let is_recorded = self.previous.as_ref().map(|previous| &previous.machine) == self.asset.attachment();
        is_recorded && self.holder.as_ref().is_some_and(|holder| self.is_attached(found, &holder.identity.id))
    }

    // --- [CHANGES]

    pub(crate) async fn acquire(&self, step: &mut Step<'_, reference::Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let source = || self.source.as_ref().ok_or_else(|| self.refuse("its source is not ready"));
        let ordered = step.request.work.get("size").map(serde_path_to_error::deserialize::<_, Size>).transpose()?;
        let (held, found) = match self.asset {
            Asset::Disk(disk) => {
                let disks = self.provider.storage::<Disk>()?;
                let create = async |ordering: &mut Step<'_, _, _>| {
                    let bytes = ordered.ok_or_else(|| self.refuse("a new disk needs a size"))?.0;
                    let snapshot = disk.snapshot.as_ref().map(|_| source()).transpose()?.map(|held| &held.identity);
                    Ok(ordering.create(disks, disks::Request { bytes, kind: None, snapshot }).await?)
                };
                self.obtained(disks, step, create).await?
            }
            Asset::Snapshot(_) => {
                let snapshots = self.provider.storage::<Snapshot>()?;
                let create = async |ordering: &mut Step<'_, _, _>| Ok(ordering.create(snapshots, &self.provider.storage::<Disk>()?.require(source()?).await?).await?);
                self.obtained(snapshots, step, create).await?
            }
            Asset::Address(address) => {
                let addresses = self.provider.addresses()?;
                let create = async |ordering: &mut Step<'_, _, _>| {
                    let family = if address.family == AddressFamily::Ipv4 { addresses::AddressFamily::Ipv4 } else { addresses::AddressFamily::Ipv6 };
                    let machine = OptionFuture::from(self.holder.as_ref().map(|holder| self.machine(self.target_machine(), holder))).await.transpose()?;
                    Ok(ordering.create(addresses, addresses::Request { family, machine: machine.as_ref() }).await?)
                };
                self.obtained(addresses, step, create).await?
            }
            Asset::Image(_) => {
                let images = self.provider.storage::<Image>()?;
                let create = async |ordering: &mut Step<'_, _, _>| {
                    let holder = self.holder.as_ref().ok_or_else(|| self.refuse("the image source does not have a recorded machine allocation"))?;
                    let machine = self.stopped(self.scope, holder, "capture requires the recorded source machine to be stopped").await?;
                    Ok(ordering.create(images, &machine).await?)
                };
                self.obtained(images, step, create).await?
            }
        };
        let origin = self.asset.origin();
        let is_ordered = self.held.is_none() && origin.id().is_none();
        let found = match (origin, ordered.filter(|_| !is_ordered)) {
            (Origin::Existing(_), _) => self.usable(found)?,
            (_, Some(_)) if matches!(found.observed, AssetDetails::Disk(Disk { bytes: None, .. })) => return Err(self.refuse("the provider did not report the recorded disk's capacity")),
            (_, Some(Size(bytes))) => step.change(self.provider.storage::<Disk>()?, &held, disks::Change::Grow(bytes), None).await?.map(AssetDetails::from),
            (_, None) => found,
        };
        Ok(state::object(&held, origin)?.with("observed", &found.observed)?)
    }

    async fn obtained<T: Native>(
        &self,
        supplier: &dyn Supplier<T>,
        step: &mut Step<'_, reference::Address, DeploymentError>,
        create: impl AsyncFnOnce(&mut Step<'_, reference::Address, DeploymentError>) -> Result<Observation<T>, DeploymentError>,
    ) -> Result<(Recorded, Observation<AssetDetails>), DeploymentError>
    where
        AssetDetails: From<T>,
    {
        let (held, found) = obtain(supplier, &self.asset.address(), self.asset.origin(), self.held.clone(), step, create).await?;
        Ok((held, found.map(AssetDetails::from)))
    }

    pub(crate) async fn attach(&self, step: &mut Step<'_, reference::Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let (held, location) = (self.object()?, self.target_machine());
        (self.accounts.prefix() == location.capacity.credential_scope()).ok_or_else(|| self.refuse("the asset and its attachment target belong to different accounts"))?;
        let holder = self.holder.as_ref().ok_or_else(|| self.refuse("the attachment target has no verified provider allocation"))?;
        let machine = self.machine(location, holder).await?;
        let slot = interface(self.asset);
        let attached = Attached { machine: location.id.clone(), object: holder.clone(), interface: slot.as_deref().map(str::to_owned) };
        if held.owner.is_none() {
            self.look().await?.ok_or_else(|| self.refuse("was not found at its declared native identity"))?;
            return Ok(Outputs::default().with(ATTACHMENT, &attached)?);
        }
        let place = Placement { machine: &machine, interface: slot.as_deref() };
        let previous = self.previous.as_ref().filter(|previous| !self.is_same(&previous.object.identity.id, &holder.identity.id));
        match (self.asset, previous) {
            (Asset::Address(_), Some(previous)) if Address::moves_directly(self.provider.machines().provider()) =>
                drop(step.change(self.provider.addresses()?, held, addresses::Change::Move { from: &previous.object.identity.id, to: place }, None).await?),
            (Asset::Address(_), previous) => {
                self.leave(step, previous).await?;
                drop(step.change(self.provider.addresses()?, held, addresses::Change::Assign(place), None).await?);
            }
            (Asset::Disk(_), previous) => {
                self.leave(step, previous).await?;
                drop(step.change(self.provider.storage::<Disk>()?, held, disks::Change::Attach(place), None).await?);
            }
            (Asset::Image(_) | Asset::Snapshot(_), _) => return Err(self.refuse("this asset cannot attach to a machine")),
        }
        Ok(Outputs::default().with(ATTACHMENT, &attached)?)
    }

    pub(crate) async fn detach(&self, step: &mut Step<'_, reference::Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        self.leave(step, self.previous.as_ref()).await.map(|()| Outputs::default())
    }

    async fn leave(&self, step: &mut Step<'_, reference::Address, DeploymentError>, previous: Option<&Attached>) -> Result<(), DeploymentError> {
        let Some(Attached { machine, object, interface }) = previous else { return Ok(()) };
        let held = self.object()?;
        if held.owner.is_none() {
            return Ok(());
        }
        let location = self.environment.machines.iter().find(|declared| declared.id == *machine).unwrap_or(self.scope);
        match self.asset {
            Asset::Address(_) => {
                let holder = self.machine(location, object).await?;
                step.change(self.provider.addresses()?, held, addresses::Change::Unassign(Placement { machine: &holder, interface: interface.as_deref() }), None).await?;
            }
            _ => {
                let holder = self.stopped(location, object, "the recorded machine must be stopped before moving its attachment").await?;
                step.change(self.provider.storage::<Disk>()?, held, disks::Change::Detach(Placement { machine: &holder, interface: interface.as_deref() }), None).await?;
            }
        }
        Ok(())
    }

    pub(crate) async fn remove(&self, step: &mut Step<'_, reference::Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let is_borrowed = self.asset.origin().id().is_some() && supplied!(self, supplier => !supplier.marks());
        (!is_borrowed).ok_or_else(|| self.refuse("the provider records no owner on it, so it stays with the account it was borrowed from"))?;
        let held = self.object()?;
        supplied!(self, supplier => step.remove(supplier, held).await?);
        Ok(Outputs::default())
    }

    // --- [HOLDERS]

    fn object(&self) -> Result<&Recorded, DeploymentError> { self.held.as_ref().ok_or_else(|| self.refuse("has no recorded native identity")) }

    fn target_machine(&self) -> &'definition Machine { self.asset.attachment().and_then(|wanted| self.environment.machines.iter().find(|machine| machine.id == *wanted)).unwrap_or(self.scope) }

    async fn machine(&self, machine: &Machine, holder: &Recorded) -> Result<Observation<machines::Machine>, DeploymentError> {
        let observed = located(&self.accounts, &machine.capacity, &holder.identity.id, Some(holder)).await?;
        let marked = self.provider.machines();
        holder.owner.is_none_or(|owner| marked.owns(&observed, Some(owner))).then_some(observed).ok_or_else(|| self.refuse("the machine belongs to another owner than its record states"))
    }

    async fn stopped(&self, machine: &Machine, holder: &Recorded, reason: &str) -> Result<Observation<machines::Machine>, DeploymentError> {
        let observed = self.machine(machine, holder).await?;
        (observed.observed.power == PowerState::Stopped).then_some(observed).ok_or_else(|| self.refuse(reason))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const ATTACHMENT: &str = "attachment";

fn attached(address: &reference::Address, state: &state::Snapshot) -> Result<Option<Attached>, DeploymentError> { state.output(&address.child(Segment::Attachment), ATTACHMENT) }

const fn target(asset: Asset<'_>) -> Option<&Id<{ Kind::Machine }>> { if let Asset::Image(_) = asset { asset.machine() } else { asset.attachment() } }

pub(crate) fn work(asset: Asset<'_>, environment: &Environment) -> Result<Value, serde_json::Error> {
    let location = asset.machine().and_then(|id| environment.machines.iter().find(|machine| machine.id == *id)).and_then(|machine| machine.capacity.provider_scope());
    let omitted = ["id", "aliases", "protect"];
    let declared = match asset {
        Asset::Disk(disk) => stated(disk, &omitted),
        Asset::Snapshot(snapshot) => stated(snapshot, &omitted),
        Asset::Address(address) => stated(address, &omitted),
        Asset::Image(image) => stated(image, &omitted),
    }?;
    Ok(joined(declared, json!({ "location": serde_json::to_value(location)? })))
}

pub(crate) async fn observe(
    environment: &Environment,
    accounts: &Accounts,
    state: &state::Snapshot,
    bound: NonZero<usize>,
) -> Vec<(reference::Address, Result<(Option<Observation<AssetDetails>>, Vec<reference::Address>), DeploymentError>)> {
    each(environment.assets(), bound, async |asset| {
        let address = asset.address();
        let read = async {
            let work = AssetWork::open(&address, environment, accounts, state.into()).await?;
            let found = work.look().await?;
            let stands = found.as_ref().filter(|found| work.stands(found)).map(|_| address.clone());
            let placed = found.as_ref().filter(|found| work.is_placed(found)).map(|_| address.child(Segment::Attachment));
            Ok((found, stands.into_iter().chain(placed).collect()))
        };
        (address.clone(), read.await)
    })
    .await
}

fn interface(asset: Asset<'_>) -> Option<Cow<'_, str>> {
    match asset {
        Asset::Disk(disk) => disk.slot.as_ref().map(|slot| match slot {
            DiskSlot::Device(name) => Cow::Borrowed(name.as_str()),
            DiskSlot::Lun(index) => Cow::Owned(index.to_string()),
        }),
        Asset::Address(address) => address.interface.as_deref().map(Cow::Borrowed),
        Asset::Snapshot(_) | Asset::Image(_) => None,
    }
}

pub(crate) fn refused(address: &reference::Address, reason: impl Into<String>) -> DeploymentError { DeploymentError::Resource { address: Box::new(address.clone()), reason: reason.into() } }
