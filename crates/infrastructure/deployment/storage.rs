use core::net::IpAddr;
use core::num::NonZero;

use futures::future::{OptionFuture, join};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zirbana::environment::Environment;
use zirbana::machine::Machine;
use zirbana::machine::assets::{AddressFamily, Asset, DiskPlacement, DiskSlot, DiskSnapshot, ReservedAddress, SnapshotSource};
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{self, Id, Kind, Origin, Segment};
use zirbana_accounts::{Lookup, Observation, ProviderError, Recorded, is_same};
use zirbana_compute::addresses::{self, Address};
use zirbana_compute::disks::{self, Disk, Placement, Snapshot};
use zirbana_compute::images::Image;
use zirbana_compute::machines::{self, PowerState};
use zirbana_compute::quotas::{Order, Quota};
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_provisioning::supplier::Native;

use crate::accounts::compute::kind;
use crate::accounts::providers::{Account, Stocked};
use crate::accounts::{Accounts, AssetDetails};
use crate::changes::{joined, stated};
use crate::inventory::each;
use crate::machines::servers::located;
use crate::suppliers::{Identities, obtain};
use crate::{DeploymentError, state};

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

pub(crate) struct Observed {
    pub found: Option<Observation<AssetDetails>>,
    pub standing: Vec<reference::Address>,
    pub quotas: Option<Vec<Result<Quota, ProviderError>>>,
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
        let found = match (&self.held, self.asset.origin().id()) {
            (Some(held), _) => self.recorded(held).await?,
            (None, Some(id)) => supplied!(self, supplier => supplier.read(Lookup::Id(id)).await?.map(|found| found.map(AssetDetails::from))),
            (None, None) => None,
        };
        let is_of_kind = found.as_ref().is_none_or(|found| self.is_of_kind(found));
        is_of_kind.ok_or_else(|| self.refuse("has another `kind`, which stays as it was ordered. Restore the former one, or declare another disk from a snapshot"))?;
        match (found, self.asset.origin()) {
            (Some(found), Origin::Existing(_)) => self.usable(found).map(Some),
            (found, _) => Ok(found),
        }
    }

    pub(crate) async fn recorded(&self, held: &Recorded) -> Result<Option<Observation<AssetDetails>>, DeploymentError> {
        Ok(supplied!(self, supplier => supplier.recorded(held).await?.map(|found| found.map(AssetDetails::from))))
    }

    async fn quotas(&self) -> Vec<Result<Quota, ProviderError>> {
        let kind = if let Asset::Disk(disk) = self.asset { kind(disk) } else { None };
        let order = match self.asset {
            Asset::Disk(_) => self.size().map(|bytes| Order::Disk(disks::Request { bytes, kind: kind.as_ref(), snapshot: None })),
            Asset::Snapshot(_) => Some(Order::Snapshot),
            Asset::Address(address) => Some(Order::Address(family(address))),
            Asset::Image(_) => None,
        };
        let quotas = OptionFuture::from(order.map(|order| self.provider.stock().quotas(order, Timestamp::now()))).await;
        quotas.map_or_default(|quotas| quotas.unwrap_or_else(|error| vec![Err(error)]))
    }

    fn is_ordered(&self) -> bool { self.held.is_none() && self.asset.origin().id().is_none() }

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

    fn is_of_kind(&self, found: &Observation<AssetDetails>) -> bool {
        match (self.asset, &found.observed) {
            (Asset::Disk(disk), AssetDetails::Disk(Disk { kind: Some(held), .. })) => kind(disk).is_none_or(|stated| {
                self.is_same(&stated.name, &held.name) && [(stated.iops, held.iops), (stated.throughput, held.throughput)].into_iter().all(|(stated, held)| stated.is_none() || stated == held)
            }),
            _ => true,
        }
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

    fn is_placed(&self, found: &Observation<AssetDetails>) -> bool {
        let is_recorded = self.previous.as_ref().map(|previous| &previous.machine) == self.asset.attachment();
        is_recorded && self.holder.as_ref().is_some_and(|holder| self.is_attached(found, &holder.identity.id))
    }

    // --- [CHANGES]

    pub(crate) async fn acquire(&self, step: &mut Step<'_, reference::Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let source = || self.source.as_ref().ok_or_else(|| self.refuse("its source is not ready"));
        let ordered = step.request.work.get("size").map(serde_path_to_error::deserialize::<_, Size>).transpose()?;
        let (held, found) = match self.asset {
            Asset::Disk(disk) =>
                self.obtained::<Disk>(step, async |ordering| {
                    let bytes = ordered.ok_or_else(|| self.refuse("a new disk needs a size"))?.0;
                    let snapshot = disk.snapshot.as_ref().map(|_| source()).transpose()?.map(|held| &held.identity);
                    Ok(ordering.create(self.provider.storage()?, disks::Request { bytes, kind: kind(disk).as_ref(), snapshot }).await?)
                })
                .await?,
            Asset::Snapshot(_) =>
                self.obtained::<Snapshot>(step, async |ordering| Ok(ordering.create(self.provider.storage()?, &self.provider.storage::<Disk>()?.require(source()?).await?).await?)).await?,
            Asset::Address(address) =>
                self.obtained::<Address>(step, async |ordering| {
                    let machine = OptionFuture::from(self.holder.as_ref().map(|holder| self.machine(self.target_machine(), holder))).await.transpose()?;
                    Ok(ordering.create(self.provider.storage()?, addresses::Request { family: family(address), machine: machine.as_ref() }).await?)
                })
                .await?,
            Asset::Image(_) =>
                self.obtained::<Image>(step, async |ordering| {
                    let holder = self.holder.as_ref().ok_or_else(|| self.refuse("the image source does not have a recorded machine allocation"))?;
                    let machine = self.stopped(self.scope, holder, "capture requires the recorded source machine to be stopped").await?;
                    Ok(ordering.create(self.provider.storage()?, &machine).await?)
                })
                .await?,
        };
        let origin = self.asset.origin();
        let found = match (origin, ordered.filter(|_| !self.is_ordered())) {
            (Origin::Existing(_), _) => self.usable(found)?,
            (_, Some(_)) if matches!(found.observed, AssetDetails::Disk(Disk { bytes: None, .. })) => return Err(self.refuse("the provider did not report the recorded disk's capacity")),
            (_, Some(Size(bytes))) => step.change(self.provider.storage::<Disk>()?, &held, disks::Change::Grow(bytes), None).await?.map(AssetDetails::from),
            (_, None) => found,
        };
        Ok(state::object(step, &held, origin)?.with(OBSERVED, &found.observed)?)
    }

    async fn obtained<T: Native + Stocked>(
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
        let (held, location) = (self.object()?, self.target_machine());
        let holder = self.holder.as_ref().ok_or_else(|| self.refuse("the attachment target has no verified provider allocation"))?;
        let machine = self.machine(location, holder).await?;
        let slot = interface(self.asset);
        let attached = Attached { machine: location.id.clone(), object: holder.clone(), interface: slot.clone() };
        let place = Placement { machine: &machine, interface: slot.as_deref() };
        let previous = self.previous.as_ref().filter(|previous| !self.is_same(&previous.object.identity.id, &holder.identity.id));
        match (self.asset, previous) {
            _ if held.owner.is_none() => drop(self.look().await?.ok_or_else(|| self.refuse("was not found at its declared native identity"))?),
            (Asset::Address(_), Some(previous)) if Address::moves_directly(self.provider.machines().provider()) =>
                drop(step.change(self.provider.addresses()?, held, addresses::Change::Move { from: &previous.object.identity.id, to: place }, None).await?),
            (Asset::Address(_), previous) => {
                self.leave(step, previous).await?;
                drop(step.change(self.provider.addresses()?, held, addresses::Change::Assign(place), None).await?);
            }
            (_, previous) => {
                self.leave(step, previous).await?;
                drop(step.change(self.provider.storage::<Disk>()?, held, disks::Change::Attach(place), None).await?);
            }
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

    pub(crate) async fn remove(&self, held: &Recorded, step: &mut Step<'_, reference::Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        supplied!(self, supplier => step.remove(supplier, held).await?);
        Ok(Outputs::default())
    }

    // --- [HOLDERS]

    fn object(&self) -> Result<&Recorded, DeploymentError> { self.held.as_ref().ok_or_else(|| self.refuse("has no recorded native identity")) }

    fn target_machine(&self) -> &'definition Machine { self.asset.attachment().and_then(|wanted| self.environment.machines.iter().find(|machine| machine.id == *wanted)).unwrap_or(self.scope) }

    async fn machine(&self, machine: &Machine, holder: &Recorded) -> Result<Observation<machines::Machine>, DeploymentError> {
        located(&self.accounts, &machine.capacity, &holder.identity.id, Some(holder)).await
    }

    async fn stopped(&self, machine: &Machine, holder: &Recorded, reason: &str) -> Result<Observation<machines::Machine>, DeploymentError> {
        let observed = self.machine(machine, holder).await?;
        (observed.observed.power == PowerState::Stopped).then_some(observed).ok_or_else(|| self.refuse(reason))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const ATTACHMENT: &str = "attachment";

fn attached(address: &reference::Address, state: &state::Snapshot) -> Result<Option<Attached>, DeploymentError> { state.output(&address.child(Segment::Attachment), ATTACHMENT) }

fn target(asset: Asset<'_>) -> Option<&Id<{ Kind::Machine }>> { if let Asset::Image(_) = asset { asset.machine() } else { asset.attachment() } }

const OBSERVED: &str = "observed";

pub(crate) fn reserved<'stated>(environment: &'stated Environment, machine: &'stated Id<{ Kind::Machine }>) -> impl Iterator<Item = reference::Address> + 'stated {
    environment.assets().filter(move |asset| matches!(asset, Asset::Address(_)) && asset.attachment() == Some(machine)).map(Asset::address)
}

pub(crate) fn acquired_ip(state: &state::Snapshot, address: &reference::Address) -> Result<Option<IpAddr>, DeploymentError> {
    Ok(state.output::<AssetDetails>(address, OBSERVED)?.and_then(|held| held.ip()))
}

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

pub(crate) async fn observe(environment: &Environment, accounts: &Accounts, state: &state::Snapshot, bound: NonZero<usize>) -> Vec<(reference::Address, Result<Observed, DeploymentError>)> {
    each(environment.assets(), bound, async |asset| {
        let address = asset.address();
        let read = async {
            let work = AssetWork::open(&address, environment, accounts, state.into()).await?;
            let (found, quotas) = join(work.look(), OptionFuture::from(work.is_ordered().then(|| work.quotas()))).await;
            let found = found?;
            let stands = found.as_ref().filter(|found| work.held.is_some() && work.is_grown(found)).map(|_| address.clone());
            let placed = found.as_ref().filter(|found| work.is_placed(found)).map(|_| address.child(Segment::Attachment));
            Ok(Observed { found, standing: stands.into_iter().chain(placed).collect(), quotas })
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

fn interface(asset: Asset<'_>) -> Option<String> {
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
