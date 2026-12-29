use core::iter::once;
use core::num::NonZero;

use bytesize::ByteSize;
use futures::StreamExt;
use futures::future::{OptionFuture, join};
use itertools::Itertools;
use jiff::Timestamp;
use serde_json::{Value, json};
use zirbana::machine::assets::{self, AddressFamily, Asset, DiskPlacement, ReservedAddress};
use zirbana::quantities::Size;
use zirbana::reference::{self, Id, Kind, Origin, Segment};
use zirbana::{environment::Environment, machine::Machine};
use zirbana_accounts::{Lookup, ObjectReference, Observation, ProviderError, SyncStatus, is_same};
use zirbana_compute::addresses::{self, Address};
use zirbana_compute::disks::{self, Disk, DiskKind, Image, Snapshot};
use zirbana_compute::machines::{self, PowerState};
use zirbana_compute::quotas::{Order, Quota};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::supplier::Native;

use self::attachments::{Departure, Place, Position, server_name};
use crate::accounts::compute::{kind, provider};
use crate::accounts::providers::{self, Account, ComputeResource};
use crate::accounts::suppliers::{Identities, obtain};
use crate::accounts::{Accounts, AssetDetails};
use crate::changes::{DesiredAction, DesiredChange, acquisition_action, overlay, resource_settings};
use crate::errors::refused;
use crate::plan::inventory::each;
use crate::{DeploymentError, state};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod attachments;
pub(crate) mod filesystems;

// --- [VALUES] --------------------------------------------------------------------------

const OBSERVED: &str = "observed";

// --- [TYPES] ---------------------------------------------------------------------------

macro_rules! supplied {
    ($work:expr, $supplier:ident => $use:expr) => { supplied!($work, $supplier => $use; Disk, Snapshot, Address, Image) };
    ($work:expr, $supplier:ident => $use:expr; $($kind:ident),+) => {
        match $work.place.asset {
            $(Asset::$kind(_) => {
                let $supplier = $work.account.storage::<$kind>()?;
                $use
            })+
        }
    };
}

pub(crate) struct AssetWork<'definition> {
    place: Place<'definition>,
    scope: &'definition Machine,
    environment: &'definition Environment,
    accounts: Accounts,
    account: Account,
    source: Option<ObjectReference>,
    object: Option<ObjectReference>,
}

impl<'definition> AssetWork<'definition> {
    pub(crate) async fn open(address: &reference::Address, environment: &'definition Environment, accounts: &Accounts, identities: Identities<'_>) -> Result<Self, DeploymentError> {
        let declared = |wanted: &reference::Address| environment.assets().find(|asset| asset.address() == *wanted).ok_or_else(|| refused(address, "its declared source asset is missing"));
        let asset = declared(address)?;
        let located = asset.dependency().filter(|_| asset.machine().is_none()).map_or(Ok(asset), |source| declared(&source))?;
        let scope = located.machine().and_then(|id| environment.machines.iter().find(|machine| machine.id == *id));
        let scope = scope.ok_or_else(|| refused(address, "the asset has no configured provider location"))?;
        let place = Place::of(asset, identities)?;
        let source = asset.dependency().map(|source| identities.held(&source)).transpose()?.flatten();
        let object = identities.acquired(address, asset.origin(), provider(&scope.capacity))?;
        let unplaced = object.is_none().then(|| unplaced(asset, scope)).flatten();
        unplaced.map_or(Ok(()), |reason| Err(refused(address, reason)))?;
        let accounts = accounts.scope(located.credential_scope().or_else(|| scope.capacity.credential_scope()));
        let followed = place.server.as_ref().filter(|_| object.is_none() && follows_server(asset, scope));
        let locating = followed.map(async |server| Ok::<_, DeploymentError>(accounts.compute(&scope.capacity, Some(&server.identity.id)).await?.machines().require(server).await?.location));
        let location = OptionFuture::from(locating).await.transpose()?;
        let placement = match located {
            Asset::Disk(disk) => disk.placement.clone(),
            Asset::Address(reserved) => reserved.resource_group.clone().map(DiskPlacement::ResourceGroup),
            Asset::Image(_) | Asset::Snapshot(_) => None,
        };
        let account = accounts.placed(&scope.capacity, scope.origin.id(), placement.as_ref(), location.as_ref()).await?;
        Ok(Self { place, scope, environment, accounts, account, source, object })
    }

    fn refuse(&self, reason: impl Into<String>) -> DeploymentError { refused(&self.place.address, reason) }

    // --- [OBJECTS]

    pub(crate) fn provider(&self) -> zirbana_accounts::Provider { self.account.machines().provider() }

    fn is_new(&self) -> bool { self.object.is_none() && self.place.asset.origin().id().is_none() }

    fn object(&self) -> Result<&ObjectReference, DeploymentError> { self.object.as_ref().ok_or_else(|| self.refuse("has no recorded native identity")) }

    fn server(&self) -> Result<&ObjectReference, DeploymentError> { self.place.server.as_ref().ok_or_else(|| self.refuse("its machine has no verified provider allocation")) }

    async fn machine(&self, declared: &Machine, server: &ObjectReference) -> Result<Observation<machines::Machine>, DeploymentError> {
        Ok(self.accounts.compute(&declared.capacity, Some(&server.identity.id)).await?.machines().require(server).await?)
    }

    fn require_stopped(&self, machine: &Observation<machines::Machine>, reason: &str) -> Result<(), DeploymentError> {
        (machine.observed.power == PowerState::Stopped).ok_or_else(|| self.refuse(reason))
    }

    pub(crate) async fn recorded(&self, object: &ObjectReference) -> Result<Option<Observation<AssetDetails>>, DeploymentError> {
        Ok(supplied!(self, supplier => supplier.recorded(object).await?.map(|found| found.map(AssetDetails::from))))
    }

    async fn current(&self) -> Result<Observation<AssetDetails>, DeploymentError> { Ok(supplied!(self, supplier => supplier.require(self.object()?).await?.map(AssetDetails::from))) }

    pub(crate) async fn guest_disk(&self) -> Result<filesystems::GuestDisk, DeploymentError> {
        let machine = self.machine(self.scope, self.server()?).await?;
        let guest = filesystems::GuestDisk::of(&self.place.address, self.provider(), &self.current().await?, &machine)?;
        guest.ok_or_else(|| self.refuse("the disk has no settled attachment to its declared machine"))
    }

    // --- [REVIEW]

    async fn find(&self) -> Result<Option<Observation<AssetDetails>>, DeploymentError> {
        match (&self.object, self.place.asset.origin().id()) {
            (Some(object), _) => self.recorded(object).await,
            (None, Some(id)) => Ok(supplied!(self, supplier => supplier.read(Lookup::Id(id)).await?.map(|found| found.map(AssetDetails::from)))),
            (None, None) => Ok(None),
        }
    }

    async fn quotas(&self) -> Option<Vec<Result<Quota, ProviderError>>> {
        let read = async |order: Order<'_>| self.account.compute().quotas(order, Timestamp::now()).collect::<Vec<_>>().await;
        match self.place.asset {
            _ if !self.is_new() => None,
            Asset::Disk(disk) if let Some(Size(bytes)) = disk.size => Some(read(Order::Disk(disks::Request { bytes, kind: disk.kind.as_ref().map(kind).as_ref(), snapshot: None })).await),
            Asset::Snapshot(_) => Some(read(Order::Snapshot).await),
            Asset::Address(address) => Some(read(Order::Address(family(address))).await),
            Asset::Disk(_) | Asset::Image(_) => Some(Vec::new()),
        }
    }

    fn review(&self, found: &Observation<AssetDetails>) -> Result<Vec<reference::Address>, DeploymentError> {
        let position = self.position(&found.observed, self.place.departing());
        let is_existing = matches!(self.place.asset.origin(), Origin::Existing(_));
        let is_sized = match self.place.asset {
            Asset::Disk(disk) => self.review_disk(disk, found, position)?,
            Asset::Snapshot(_) | Asset::Address(_) | Asset::Image(_) => true,
        };
        let is_ready = found.ready && is_sized;
        let is_attached = found.ready && position == Position::Declared;
        (is_ready || !is_existing).ok_or_else(|| self.refuse("is not ready at its declared size, and `existing` never changes it. `adopt` takes it over"))?;
        (is_attached || !is_existing || self.place.asset.attachment().is_none())
            .ok_or_else(|| self.refuse("is not attached to its declared machine, and `existing` never changes it. `adopt` takes it over"))?;
        let is_recorded = self.place.recorded.as_ref().is_some_and(|attached| {
            self.place.asset.attachment() == Some(&attached.machine) && self.place.server.as_ref() == Some(&attached.object) && attached.interface == self.attached_interface(&found.observed)
        });
        let object = (is_ready && self.object.is_some()).then(|| self.place.address.clone());
        Ok(object.into_iter().chain((is_attached && is_recorded).then(|| self.place.address.child(Segment::Attachment))).collect())
    }

    fn review_disk(&self, declared: &assets::Disk, found: &Observation<AssetDetails>, position: Position) -> Result<bool, DeploymentError> {
        let AssetDetails::Disk(disk) = &found.observed else { return Err(self.refuse("the supplier did not report a disk")) };
        let provider = self.provider();
        let is_existing = matches!(declared.origin, Origin::Existing(_));
        let zones = found.location.zone.as_deref().zip(self.scope.capacity.provider_scope().and_then(|scope| scope.location.zone()));
        zones.filter(|(zone, wanted)| !declared.detached && !is_same(provider, zone, wanted)).map_or(Ok(()), |(zone, wanted)| {
            let reason = format!("is in zone `{zone}`, and {} is declared in `{wanted}`. Set `on` to a machine in the zone of the disk, or declare another disk from a snapshot", self.scope.id);
            Err(self.refuse(reason))
        })?;
        let held = disk.attached.iter().map(|held| server_name(&held.machine, held.interface.as_deref())).join(" and to ");
        match position {
            Position::Former if is_existing => Err(self.refuse(format!("is attached to {held}, and `existing` leaves it there. Use `adopt` to move it"))),
            Position::Free | Position::Declared | Position::Former => Ok(()),
            Position::Elsewhere if is_existing && declared.detached && self.place.departing().is_none() => Ok(()),
            Position::Elsewhere | Position::Several => {
                let recorded = self.place.recorded.as_ref().map(|recorded| (server_name(&recorded.object.identity.id, recorded.interface.as_deref()), &recorded.machine));
                let advice = recorded.map_or_else(
                    || "no earlier `apply` found it there. Set `on` to that machine, or detach it first".to_owned(),
                    |(server, machine)| format!("the last `apply` recorded it on {server} of {machine}. Attach it there alone, or detach it first"),
                );
                Err(self.refuse(format!("is attached to {held}, and {advice}")))
            }
        }?;
        let capabilities = self.account.storage::<Disk>()?.capabilities();
        match declared.size.filter(|_| !is_existing).map(|Size(bytes)| (bytes, disk.growth(bytes, capabilities))) {
            Some((wanted, SyncStatus::Refused(reason))) => {
                let size = disk.bytes.map_or_else(|| "a size its supplier does not report".to_owned(), |bytes| ByteSize(bytes).to_string());
                Err(self.refuse(format!("has {size} and declares {}: {reason}", ByteSize(wanted.get()))))
            }
            Some((_, SyncStatus::Synced | SyncStatus::OutOfSync | SyncStatus::Progressing)) | None => Ok(()),
        }?;
        let kinds = declared.kind.as_ref().map(kind).zip(disk.kind.as_ref()).filter(|(wanted, held)| {
            !is_same(provider, &wanted.name, &held.name) || [(wanted.iops, held.iops), (wanted.throughput, held.throughput)].into_iter().any(|(wanted, held)| wanted.is_some() && wanted != held)
        });
        kinds.map_or(Ok(()), |(_, DiskKind { name, iops, throughput })| {
            let rates = [("iops", iops), ("throughput", throughput)].into_iter().filter_map(|(rate, count)| Some(format!(", {rate} {}", count.as_ref()?)));
            Err(self.refuse(format!("is of kind `{name}`{}, and a disk keeps its kind. Declare that one, or another disk from a snapshot", rates.format(""))))
        })?;
        Ok(declared.size.is_none_or(|Size(wanted)| disk.bytes.is_some_and(|held| held >= wanted.get())))
    }

    // --- [CHANGES]

    pub(crate) async fn acquire(&self, state: &state::Snapshot, step: &mut Step<'_, reference::Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let source = || self.source.as_ref().ok_or_else(|| self.refuse("its source is not ready"));
        let ordered = step.request.work.get("size").map(serde_path_to_error::deserialize::<_, Size>).transpose()?;
        let (object, found) = match self.place.asset {
            Asset::Disk(disk) =>
                self.obtained::<Disk>(step, async |ordering| {
                    let bytes = ordered.ok_or_else(|| self.refuse("a new disk needs a size"))?.0;
                    let snapshot = disk.snapshot.as_ref().map(|_| source()).transpose()?;
                    Ok(ordering.create(self.account.storage()?, disks::Request { bytes, kind: disk.kind.as_ref().map(kind).as_ref(), snapshot }).await?)
                })
                .await?,
            Asset::Snapshot(_) =>
                self.obtained::<Snapshot>(step, async |ordering| Ok(ordering.create(self.account.storage()?, &self.account.storage::<Disk>()?.require(source()?).await?).await?)).await?,
            Asset::Address(address) =>
                self.obtained::<Address>(step, async |ordering| {
                    let machine = OptionFuture::from(self.place.server.as_ref().map(|server| self.machine(self.scope, server))).await.transpose()?;
                    Ok(ordering.create(self.account.storage()?, addresses::Request { family: family(address), machine: machine.as_ref() }).await?)
                })
                .await?,
            Asset::Image(_) =>
                self.obtained::<Image>(step, async |ordering| {
                    let machine = self.machine(self.scope, self.server()?).await?;
                    self.require_stopped(&machine, "capture requires the recorded source machine to be stopped")?;
                    Ok(ordering.create(self.account.storage()?, &machine).await?)
                })
                .await?,
        };
        self.review(&found)?;
        let origin = self.place.asset.origin();
        let found = match (origin, ordered.filter(|_| !self.is_new())) {
            (Origin::Existing(_), _) | (_, None) => found,
            (_, Some(Size(bytes))) => step.change(self.account.storage::<Disk>()?, &object, disks::Change::Grow(bytes), None).await?.map(AssetDetails::from),
        };
        let outputs = state::object(step, &object, origin)?.with(OBSERVED, &found.observed)?;
        match self.place.asset {
            Asset::Disk(_) => filesystems::Initialization::record(state, &object, step, outputs),
            Asset::Snapshot(_) | Asset::Address(_) | Asset::Image(_) => Ok(outputs),
        }
    }

    async fn obtained<T: Native + ComputeResource>(
        &self,
        step: &mut Step<'_, reference::Address, DeploymentError>,
        create: impl AsyncFnOnce(&mut Step<'_, reference::Address, DeploymentError>) -> Result<Observation<T>, DeploymentError>,
    ) -> Result<(ObjectReference, Observation<AssetDetails>), DeploymentError>
    where
        AssetDetails: From<T>,
    {
        let (object, found) = obtain(self.account.storage::<T>()?, self.place.asset.origin(), self.object.clone(), step, create).await?;
        Ok((object, found.map(AssetDetails::from)))
    }

    pub(crate) async fn remove(&self, object: &ObjectReference, step: &mut Step<'_, reference::Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        supplied!(self, supplier => step.remove(supplier, object).await?);
        Ok(Outputs::default())
    }
}

pub(crate) struct Observed {
    pub found: Option<Observation<AssetDetails>>,
    pub standing: Result<Vec<reference::Address>, DeploymentError>,
    pub quotas: Option<Vec<Result<Quota, ProviderError>>>,
}

impl Observed {
    async fn read(asset: Asset<'_>, environment: &Environment, accounts: &Accounts, state: &state::Snapshot) -> Result<Self, DeploymentError> {
        let address = asset.address();
        let work = AssetWork::open(&address, environment, accounts, state.into()).await?;
        let undeclared = match asset {
            Asset::Disk(disk) if disk.filesystem.is_none() && !disk.detached => work.place.recorded.as_ref(),
            Asset::Disk(_) | Asset::Snapshot(_) | Asset::Address(_) | Asset::Image(_) => None,
        };
        let mount = undeclared.map(|attached| attached.mount(state, &address)).transpose()?.flatten();
        mount.is_none().ok_or_else(|| refused(&address, "a recorded filesystem stays mounted until its disk is detached"))?;
        let (found, quotas) = join(work.find(), work.quotas()).await;
        let found = found?;
        let standing = found.as_ref().map_or_else(|| Ok(Vec::new()), |found| work.review(found));
        Ok(Self { found, standing, quotas })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECLARATIONS]

pub(crate) fn reserved<'stated>(environment: &'stated Environment, machine: &'stated Id<{ Kind::Machine }>) -> impl Iterator<Item = reference::Address> + 'stated {
    environment.assets().filter(move |asset| matches!(asset, Asset::Address(_)) && asset.attachment() == Some(machine)).map(Asset::address)
}

fn follows_server(asset: Asset<'_>, machine: &Machine) -> bool {
    matches!(asset, Asset::Disk(disk) if !disk.detached && disk.origin == Origin::Create)
        && providers::Place::of_capacity(&machine.capacity, machine.origin.id()).is_some_and(providers::Place::follows_server)
}

fn unplaced(asset: Asset<'_>, machine: &Machine) -> Option<&'static str> {
    let Asset::Disk(assets::Disk { origin: Origin::Create, placement, detached, .. }) = asset else { return None };
    match providers::Place::of_capacity(&machine.capacity, machine.origin.id())? {
        providers::Place::Incus { pool: None, .. } if placement.is_none() => Some("a new Incus disk needs a storage pool on the machine or disk"),
        providers::Place::Digitalocean { region: None } if *detached => Some("a detached DigitalOcean disk needs a region on its machine"),
        providers::Place::Aws { zone: None, .. } if *detached => Some("a detached AWS disk needs a zone on its machine"),
        _ => None,
    }
}

const fn family(address: &ReservedAddress) -> addresses::AddressFamily<'static> {
    match address.family {
        AddressFamily::Ipv4 => addresses::AddressFamily::Ipv4,
        AddressFamily::Ipv6 => addresses::AddressFamily::Ipv6(None),
    }
}

// --- [PLANS]

pub(crate) fn changes(asset: Asset<'_>, environment: &Environment, state: &state::Snapshot) -> Result<Vec<DesiredChange>, DeploymentError> {
    let address = asset.address();
    let attachment = address.child(Segment::Attachment);
    let departure = Departure::of(&Place::of(asset, state.into())?, state)?.map(serde_json::to_value).transpose()?;
    let departure = departure.map(|work| DesiredChange::new(attachment.child(Segment::Release), DesiredAction::Recorded, work).needing([address.clone()]));
    let needed = once(address).chain(departure.iter().map(|change| change.address.clone())).collect::<Vec<_>>();
    let attached = match asset.attachment() {
        Some(machine) => Some(DesiredChange::new(attachment, DesiredAction::Supplied(Action::Update), serde_json::to_value(machine)?).needing(needed).needing([machine.into()])),
        None if state.record(&attachment).is_some_and(|record| !record.is_vacant()) => Some(DesiredChange::new(attachment, DesiredAction::Withdrawn, Value::Null).needing(needed)),
        None => None,
    };
    let filesystem = match asset {
        Asset::Disk(disk) => filesystems::change(disk)?,
        Asset::Snapshot(_) | Asset::Address(_) | Asset::Image(_) => None,
    };
    Ok(once(acquisition(asset, environment, state)?).chain(attached).chain(departure).chain(filesystem).collect())
}

fn acquisition(asset: Asset<'_>, environment: &Environment, state: &state::Snapshot) -> Result<DesiredChange, DeploymentError> {
    let machine = asset.machine().and_then(|id| environment.machines.iter().find(|machine| machine.id == *id));
    let location = machine.and_then(|machine| machine.capacity.provider_scope());
    let work = overlay(resource_settings(&asset, &["id", "aliases", "protect"])?, json!({ "location": serde_json::to_value(location)? }));
    let ordering = DesiredChange::new(asset.address(), DesiredAction::Supplied(acquisition_action(asset.origin())), work).needing(asset.dependency());
    let previous = state.record(&asset.address()).and_then(|record| record.current.as_ref());
    let server = machine.filter(|machine| follows_server(asset, machine)).map(|machine| reference::Address::from(&machine.id));
    Ok(ordering.needing(server.filter(|server| previous.is_none_or(|order| order.dependencies.contains(server)))))
}

// --- [OBSERVATION]

pub(crate) fn details(state: &state::Snapshot, asset: &reference::Address) -> Result<Option<AssetDetails>, DeploymentError> { state.output(asset, OBSERVED) }

pub(crate) async fn observe(environment: &Environment, accounts: &Accounts, state: &state::Snapshot, bound: NonZero<usize>) -> Vec<(reference::Address, Result<Observed, DeploymentError>)> {
    each(environment.assets(), bound, async |asset| (asset.address(), Observed::read(asset, environment, accounts, state).await)).await
}
