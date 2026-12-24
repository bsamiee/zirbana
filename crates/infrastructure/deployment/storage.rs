use core::num::NonZero;
use std::borrow::Cow;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zirbana::environment::Environment;
use zirbana::machine::{AddressFamily, Asset, Capacity, DiskPlacement, DiskSlot, DiskSnapshot, Machine, ProviderScope, SnapshotSource};
use zirbana::names::VariableName;
use zirbana::reference::{self, Id, Kind, Origin, Segment};
use zirbana_accounts::{Lookup, Observation, Recorded, is_same};
use zirbana_compute::addresses::{self, Address};
use zirbana_compute::disks::{self, Disk, Placement, Snapshot};
use zirbana_compute::images::Image;
use zirbana_compute::machines::{self, PowerState};
use zirbana_provisioning::execution::{Outputs, Step};

use crate::accounts::compute::{ComputeAccount, placement};
use crate::accounts::{Accounts, AssetDetails};
use crate::machines::servers::located;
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

pub(crate) struct AssetWork<'definition> {
    asset: Asset<'definition>,
    scope: &'definition Machine,
    accounts: Accounts,
    provider: ComputeAccount,
    source: Option<Recorded>,
    holder: Option<Recorded>,
    held: Option<Recorded>,
    previous: Option<Attached>,
    environment: &'definition Environment,
}

impl<'definition> AssetWork<'definition> {
    pub(crate) async fn open(address: &reference::Address, environment: &'definition Environment, accounts: &Accounts, state: &state::Snapshot) -> Result<Self, DeploymentError> {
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
        let placement = placement.or_else(|| self::placement(&scope.capacity, scope.origin.id()));
        let accounts = accounts.scope(location.credential_scope().or_else(|| scope.capacity.credential_scope()));
        let source = match asset.dependency() {
            Some(origin) => {
                let stated = declared(&origin)?;
                let (placed, machine) = host(stated)?;
                let selected = scope.capacity.provider_scope().map(|scope| ProviderScope { credential: accounts.prefix(), ..scope });
                accepts(selected, &machine.capacity, stated, placed.credential_scope()).ok_or_else(|| refuse("the source and destination have incompatible provider locations"))?;
                state.held(&origin)?
            }
            None => None,
        };
        let provider = accounts.placed(&scope.capacity, placement).await?;
        let holder = match asset {
            Asset::Image(_) => Some(&scope.id),
            _ => asset.attachment(),
        };
        let holder = holder.map(|machine| state.held(&machine.into())).transpose()?.flatten();
        let held = state.acquired(address, asset.origin())?;
        let previous = state.output(&address.child(Segment::Attachment), ATTACHMENT)?;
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
        let absent = || self.refuse("was not found at its declared native identity");
        if let origin @ Origin::Existing(id) = self.asset.origin() {
            let found = supplied!(self, supplier => supplier.read(Lookup::Id(id)).await?.map(|found| found.map(AssetDetails::from)));
            let found = self.usable(found.ok_or_else(absent)?)?;
            return Ok(state::object(&Recorded { identity: found.identity, owner: None }, origin)?.with("observed", &found.observed)?);
        }
        let found = match (&self.held, self.asset.origin().id(), self.asset) {
            (Some(held), ..) => supplied!(self, supplier => supplier.require(held).await?.map(AssetDetails::from)),
            (None, Some(id), _) => supplied!(self, supplier => {
                let found = supplier.read(Lookup::Id(id)).await?.ok_or_else(absent)?;
                step.adopt(supplier, &found.identity).await?.map(AssetDetails::from)
            }),
            (None, None, Asset::Disk(disk)) => {
                let bytes = disk.size.ok_or_else(|| self.refuse("a new disk needs a size"))?.0;
                let snapshot = disk.snapshot.as_ref().map(|_| source()).transpose()?;
                step.create(self.provider.storage::<Disk>()?, disks::Request { bytes, kind: None, snapshot: snapshot.map(|held| &held.identity) }).await?.map(AssetDetails::from)
            }
            (None, None, Asset::Snapshot(_)) => {
                let disk = self.provider.storage::<Disk>()?.require(source()?).await?;
                step.create(self.provider.storage::<Snapshot>()?, &disk).await?.map(AssetDetails::from)
            }
            (None, None, Asset::Address(address)) => {
                let family = match address.family {
                    AddressFamily::Ipv4 => addresses::AddressFamily::Ipv4,
                    AddressFamily::Ipv6 => addresses::AddressFamily::Ipv6,
                };
                let machine = OptionFuture::from(self.holder.as_ref().map(|holder| self.machine(self.target_machine(), holder))).await.transpose()?;
                step.create(self.provider.addresses()?, addresses::Request { family, machine: machine.as_ref() }).await?.map(AssetDetails::from)
            }
            (None, None, Asset::Image(_)) => {
                let holder = self.holder.as_ref().ok_or_else(|| self.refuse("the image source does not have a recorded machine allocation"))?;
                let machine = self.stopped(self.scope, holder, "capture requires the recorded source machine to be stopped").await?;
                step.create(self.provider.storage::<Image>()?, &machine).await?.map(AssetDetails::from)
            }
        };
        let owner = self.held.as_ref().map_or(Some(step.request.id), |held| held.owner);
        let held = Recorded { identity: found.identity.clone(), owner };
        let is_ordered = self.held.is_none() && self.asset.origin().id().is_none();
        let found = match self.size().filter(|_| !is_ordered) {
            Some(_) if matches!(found.observed, AssetDetails::Disk(Disk { bytes: None, .. })) => return Err(self.refuse("the provider did not report the recorded disk's capacity")),
            Some(bytes) => step.change(self.provider.storage::<Disk>()?, &held, disks::Change::Grow(bytes), None).await?.map(AssetDetails::from),
            None => found,
        };
        Ok(state::object(&held, self.asset.origin())?.with("observed", &found.observed)?)
    }

    pub(crate) async fn attach(&self, step: &mut Step<'_, reference::Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let (held, location) = (self.object()?, self.target_machine());
        let selected = self.scope.capacity.provider_scope().map(|scope| ProviderScope { credential: self.accounts.prefix(), ..scope });
        accepts(selected, &location.capacity, self.asset, None).ok_or_else(|| self.refuse("the asset and its attachment target have incompatible provider locations"))?;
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
        let observed = located(&self.accounts, &machine.capacity, (&holder.identity.id, Some(holder))).await?;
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

pub(crate) fn work(asset: Asset<'_>, environment: &Environment) -> Result<Value, serde_json::Error> {
    let location = asset.machine().and_then(|id| environment.machines.iter().find(|machine| machine.id == *id)).and_then(|machine| machine.capacity.provider_scope());
    let declared = match asset {
        Asset::Disk(disk) => serde_json::to_value(disk),
        Asset::Snapshot(snapshot) => serde_json::to_value(snapshot),
        Asset::Address(address) => serde_json::to_value(address),
        Asset::Image(image) => serde_json::to_value(image),
    }?;
    let fields = declared.as_object().into_iter().flatten().filter(|(field, _)| !["id", "aliases", "protect"].contains(&field.as_str()));
    Ok(fields.map(|(field, value)| (field.clone(), value.clone())).chain([("location".to_owned(), serde_json::to_value(location)?)]).collect())
}

pub(crate) async fn observe(
    environment: &Environment,
    accounts: &Accounts,
    state: &state::Snapshot,
    bound: NonZero<usize>,
) -> Vec<(reference::Address, Result<(Option<Observation<AssetDetails>>, Vec<reference::Address>), DeploymentError>)> {
    let observed = stream::iter(environment.assets()).map(async |asset| {
        let address = asset.address();
        let read = async {
            let work = AssetWork::open(&address, environment, accounts, state).await?;
            let found = work.look().await?;
            let stands = found.as_ref().filter(|found| work.stands(found)).map(|_| address.clone());
            let placed = found.as_ref().filter(|found| work.is_placed(found)).map(|_| address.child(Segment::Attachment));
            Ok((found, stands.into_iter().chain(placed).collect()))
        };
        (address.clone(), read.await)
    });
    observed.buffered(bound.get()).collect().await
}

fn accepts(source: Option<ProviderScope<'_>>, capacity: &Capacity, asset: Asset<'_>, credential: Option<&VariableName>) -> bool {
    source.zip(capacity.provider_scope()).is_some_and(|(source, target)| source.credential == credential.or(target.credential) && asset.compatible_with(source.location, target.location))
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
