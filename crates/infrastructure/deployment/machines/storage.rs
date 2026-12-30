use core::iter;
use core::num::NonZero;
use std::collections::BTreeSet;

use bytesize::ByteSize;
use futures::StreamExt;
use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::Timestamp;
use serde::Serialize;
use zirbana::environment::Environment;
use zirbana::machine::Machine;
use zirbana::machine::assets::{self, AddressFamily, Asset, DiskPlacement, DiskSnapshot, ReservedAddress};
use zirbana::quantities::Size;
use zirbana::reference::{self, Id, Kind, Origin, Segment};
use zirbana_accounts::{Lookup, ObjectReference, Observation, Provider, ProviderError, SyncStatus, quotas::Quota};
use zirbana_compute::addresses::{self, Address};
use zirbana_compute::disks::{self, Disk, Image, Snapshot};
use zirbana_compute::machines::{self, PowerState};
use zirbana_compute::quotas::{CurrentDisk, DiskOrder, Order};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Record;
use zirbana_provisioning::supplier::Native;
use zirbana_volumes::mounts::DiskFilesystem;

use self::attachments::Place;
use crate::accounts::compute::{kind, located, provider};
use crate::accounts::providers::{self, Account, ComputeResource};
use crate::accounts::{Accounts, AssetDetails};
use crate::changes::comparison::{Field, Reading};
use crate::changes::observation::{ObservedState, ResourceObservation};
use crate::changes::{DesiredAction, DesiredChange, acquisition_action};
use crate::errors::refused;
use crate::host::boxed;
use crate::machines::connections::Connections;
use crate::plan::inventory::each;
use crate::state::Identities;
use crate::state::work::storage::{self, AddressDetails, DiskDetails, ImageDetails, ProviderScope, SnapshotDetails};
use crate::state::work::{Infrastructure, Resource, Settled, Supplied, Work};
use crate::{DeploymentError, state};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod attachments;
pub(crate) mod filesystems;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ASSETS]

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
    site: &'definition Machine,
    environment: &'definition Environment,
    accounts: Accounts,
    account: Account,
    source: Option<ObjectReference>,
    object: Option<ObjectReference>,
}

impl<'definition> AssetWork<'definition> {
    pub(crate) async fn open(address: &reference::Address, environment: &'definition Environment, accounts: &Accounts, identities: Identities<'_>) -> Result<Self, DeploymentError> {
        let asset = environment.assets().find(|asset| asset.address() == *address).ok_or_else(|| refused(address, "is not declared"))?;
        let (located, site) = located(asset, environment).ok_or_else(|| unlocated(address))?;
        let object = identities.acquired(address, asset.origin(), provider(&site.capacity))?;
        let unplaced = unplaced(asset, site).filter(|_| object.is_none());
        unplaced.map_or(Ok(()), |reason| Err(refused(address, reason)))?;
        let (place, source) = (Place::of(asset, identities), asset.dependency().and_then(|source| identities.object(&source).cloned()));
        let accounts = accounts.scope(located.credential_scope().or_else(|| site.capacity.credential_scope()));
        let followed = place.server.as_ref().filter(|_| object.is_none() && follows_server(asset, site));
        let locating = followed.map(async |server| Ok::<_, DeploymentError>(accounts.compute(&site.capacity, Some(&server.identity.id)).await?.machines().require(server).await?.location));
        let location = OptionFuture::from(locating).await.transpose()?;
        let placement = match located {
            Asset::Disk(disk) => disk.placement.clone(),
            Asset::Address(reserved) => reserved.resource_group.clone().map(DiskPlacement::ResourceGroup),
            Asset::Image(_) | Asset::Snapshot(_) => None,
        };
        let account = accounts.placed(&site.capacity, site.origin.id(), placement.as_ref(), location.as_ref()).await?;
        Ok(Self { place, site, environment, accounts, account, source, object })
    }

    fn refuse(&self, reason: impl Into<String>) -> DeploymentError { refused(&self.place.address, reason) }

    // --- [OBJECTS]

    pub(crate) fn provider(&self) -> Provider { self.account.machines().provider() }

    fn is_new(&self) -> bool { self.object.is_none() && self.place.asset.origin().id().is_none() }

    fn object(&self) -> Result<&ObjectReference, DeploymentError> { self.object.as_ref().ok_or_else(|| self.refuse("has no recorded native identity")) }

    fn source(&self) -> Result<&ObjectReference, DeploymentError> { self.source.as_ref().ok_or_else(|| self.refuse("its source is not ready")) }

    fn server(&self) -> Result<&ObjectReference, DeploymentError> { self.place.server.as_ref().ok_or_else(|| self.refuse("its machine has no verified provider allocation")) }

    async fn machine(&self) -> Result<Observation<machines::Machine>, DeploymentError> {
        let server = self.server()?;
        Ok(self.accounts.compute(&self.site.capacity, Some(&server.identity.id)).await?.machines().require(server).await?)
    }

    pub(crate) async fn recorded(&self, object: &ObjectReference) -> Result<Option<Observation<AssetDetails>>, DeploymentError> {
        Ok(supplied!(self, supplier => supplier.recorded(object).await?.map(|found| found.map(AssetDetails::from))))
    }

    async fn current(&self) -> Result<Observation<AssetDetails>, DeploymentError> { Ok(supplied!(self, supplier => supplier.require(self.object()?).await?.map(AssetDetails::from))) }

    async fn find(&self) -> Result<Option<Observation<AssetDetails>>, DeploymentError> {
        match (&self.object, self.place.asset.origin().id()) {
            (Some(object), _) => self.recorded(object).await,
            (None, Some(id)) => Ok(supplied!(self, supplier => supplier.read(Lookup::Id(id)).await?.map(|found| found.map(AssetDetails::from)))),
            (None, None) => Ok(None),
        }
    }

    // --- [REVIEW]

    fn require_ready(&self, is_ready: bool) -> Result<BTreeSet<String>, String> {
        match (is_ready, self.place.asset.origin()) {
            (true, _) => Ok(BTreeSet::new()),
            (false, Origin::Existing(_)) => Err("is not ready, and `existing` never changes it. `adopt` takes it over".to_owned()),
            (false, Origin::Create | Origin::Adopt(_)) => Ok(BTreeSet::from(["ready".to_owned()])),
        }
    }

    fn review(&self, found: &Observation<AssetDetails>) -> Result<BTreeSet<String>, String> {
        let differing = match (self.place.asset, &found.observed) {
            (Asset::Disk(declared), AssetDetails::Disk(disk)) => self.review_disk(declared, disk)?,
            _ => None,
        };
        let unrecorded = self.object.is_none().then_some("object");
        Ok(self.require_ready(found.ready)?.into_iter().chain(unrecorded.into_iter().chain(differing).map(str::to_owned)).collect())
    }

    fn review_disk(&self, declared: &assets::Disk, disk: &Disk) -> Result<Option<&'static str>, String> {
        let observed = disk.kind.as_ref().filter(|observed| declared.kind.as_ref().is_some_and(|declared| !observed.meets(self.provider(), &kind(declared))));
        observed.map_or(Ok(()), |observed| Err(format!("is of kind {observed}, and a disk keeps its kind. Declare that one, or another disk from a snapshot")))?;
        let Some(Size(bytes)) = declared.size else { return Ok(None) };
        let capabilities = self.account.storage::<Disk>().map_err(|error| error.to_string())?.capabilities();
        match (disk.growth(bytes, capabilities), &declared.origin) {
            (_, Origin::Existing(_)) if disk.bytes.is_none_or(|current| current < bytes.get()) => Err("is not at its declared size, and `existing` never changes it. `adopt` takes it over".to_owned()),
            (_, Origin::Existing(_)) | (SyncStatus::Synced, _) => Ok(None),
            (SyncStatus::Refused(reason), _) => {
                let size = disk.bytes.map_or_else(|| "a size its supplier does not report".to_owned(), |bytes| ByteSize(bytes).to_string());
                Err(format!("has {size} and declares {}: {reason}", ByteSize(bytes.get())))
            }
            (SyncStatus::OutOfSync | SyncStatus::Progressing, _) => Ok(Some("bytes")),
        }
    }

    async fn quotas(&self, found: Option<&Observation<AssetDetails>>) -> Option<Vec<Result<Quota, ProviderError>>> {
        let read = async |order: Order<'_>| self.account.compute().quotas(order, Timestamp::now()).collect::<Vec<_>>().await;
        match (self.place.asset, found) {
            (Asset::Disk(disk), Some(Observation { identity, observed: AssetDetails::Disk(observed), .. })) => {
                let Size(bytes) = disk.size.filter(|_| !matches!(disk.origin, Origin::Existing(_)))?;
                let current = CurrentDisk { id: &identity.id, bytes: observed.bytes.filter(|current| *current < bytes.get())? };
                Some(read(Order::Disk(DiskOrder { bytes, kind: observed.kind.as_ref(), current: Some(current) })).await)
            }
            _ if !self.is_new() => None,
            (Asset::Disk(disk), _) if let Some(Size(bytes)) = disk.size => Some(read(Order::Disk(DiskOrder { bytes, kind: disk.kind.as_ref().map(kind).as_ref(), .. })).await),
            (Asset::Disk(_), _) => Some(Vec::new()),
            (Asset::Snapshot(_), _) => Some(read(Order::Snapshot).await),
            (Asset::Image(_), _) => Some(read(Order::Image).await),
            (Asset::Address(address), _) => Some(read(Order::Address(family(address))).await),
        }
    }

    // --- [CHANGES]

    async fn acquire(&self, state: &state::Snapshot, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        match self.place.asset {
            Asset::Disk(disk) => self.acquire_disk(disk, state, step).await,
            Asset::Snapshot(_) => {
                let create = async |step: &mut Step<'_, _, _>| Ok(step.create(self.account.storage()?, &self.account.storage::<Disk>()?.require(self.source()?).await?).await?);
                self.obtain::<Snapshot, storage::Snapshot, _>(state, step, create, |observed| SnapshotDetails { observed }).await
            }
            Asset::Address(address) => {
                let create = async |step: &mut Step<'_, _, _>| {
                    let machine = OptionFuture::from(self.place.server.is_some().then(|| self.machine())).await.transpose()?;
                    Ok(step.create(self.account.storage()?, addresses::Request { family: family(address), machine: machine.as_ref() }).await?)
                };
                self.obtain::<Address, storage::ReservedAddress, _>(state, step, create, |observed| AddressDetails { ip: observed.ip }).await
            }
            Asset::Image(_) => {
                let create = async |step: &mut Step<'_, _, _>| {
                    let machine = self.machine().await?;
                    (machine.observed.power == PowerState::Stopped).ok_or_else(|| self.refuse("is captured from a stopped machine. Stop its machine first"))?;
                    Ok(step.create(self.account.storage()?, &machine).await?)
                };
                self.obtain::<Image, storage::Image, _>(state, step, create, |observed| ImageDetails { observed }).await
            }
        }
    }

    async fn obtain<T: Native + ComputeResource, K: Resource<Outputs = Supplied<Details>, Secrets = ()>, Details>(
        &self,
        state: &state::Snapshot,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
        create: impl AsyncFnOnce(&mut Step<'_, Infrastructure, DeploymentError>) -> Result<(ObjectReference, Observation<T>), DeploymentError>,
        describe: impl FnOnce(T) -> Details,
    ) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let origin = self.place.asset.origin();
        let (object, found) = state.obtain(self.account.storage::<T>()?, origin, step, create).await?;
        self.require_ready(found.ready).map_err(|reason| self.refuse(reason))?;
        Ok(K::complete(Supplied::new(step.outputs_of::<K>(), object, origin, describe(found.observed)), ()))
    }

    async fn acquire_disk(&self, declared: &assets::Disk, state: &state::Snapshot, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (supplier, origin) = (self.account.storage::<Disk>()?, &declared.origin);
        let size = storage::Disk::work(&step.change.work).and_then(|order| order.size);
        let create = async |step: &mut Step<'_, Infrastructure, DeploymentError>| {
            let Size(bytes) = size.ok_or_else(|| self.refuse("a new disk needs a size"))?;
            let snapshot = declared.snapshot.as_ref().map(|_| self.source()).transpose()?;
            Ok(step.create(supplier, disks::Request { bytes, kind: declared.kind.as_ref().map(kind).as_ref(), snapshot }).await?)
        };
        let (object, found) = state.obtain(supplier, origin, step, create).await?;
        self.require_ready(found.ready).and_then(|_| self.review_disk(declared, &found.observed)).map_err(|reason| self.refuse(reason))?;
        let found = match size.filter(|_| !self.is_new() && !matches!(origin, Origin::Existing(_))) {
            Some(Size(bytes)) => step.change(supplier, &object, disks::Change::Grow(bytes), None).await?,
            None => found,
        };
        let details = DiskDetails { bytes: found.observed.bytes, kind: found.observed.kind, initialization: self.initialization(&object, state, step) };
        Ok(storage::Disk::complete(Supplied::new(step.outputs_of::<storage::Disk>(), object, origin, details), ()))
    }

    fn initialization(&self, object: &ObjectReference, state: &state::Snapshot, step: &Step<'_, Infrastructure, DeploymentError>) -> Option<DiskFilesystem> {
        let recorded = step.outputs_of::<storage::Disk>().and_then(|disk| disk.details.initialization).filter(|filesystem| Some(filesystem.uuid) == object.owner);
        let ordered = || {
            let mut requests = iter::once(&*step.request).chain(state.record(&self.place.address).into_iter().flat_map(Record::requests));
            let request = requests.find(|request| Some(request.id) == object.owner && request.action == Action::Create)?;
            let order = storage::Disk::work(&request.work).filter(|order| order.snapshot.is_none())?;
            Some(DiskFilesystem { uuid: request.id, format: filesystems::format(order.filesystem?) })
        };
        recorded.or_else(ordered)
    }

    pub(crate) async fn remove(&self, object: &ObjectReference, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        supplied!(self, supplier => step.remove(supplier, object).await?);
        Ok(Outputs::default())
    }

    pub(crate) async fn release(&self, object: &ObjectReference, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        supplied!(self, supplier => step.release(supplier, object).await?);
        Ok(())
    }
}

// --- [OBSERVATIONS]

pub(crate) struct Observed<'definition> {
    pub(crate) found: Option<Observation<AssetDetails>>,
    pub(crate) quotas: Option<Vec<Result<Quota, ProviderError>>>,
    pub(crate) parts: Vec<(reference::Address, ResourceObservation)>,
    work: AssetWork<'definition>,
}

impl<'definition> Observed<'definition> {
    async fn read(asset: Asset<'definition>, environment: &'definition Environment, accounts: &Accounts, state: &state::Snapshot) -> Result<Self, DeploymentError> {
        let work = AssetWork::open(&asset.address(), environment, accounts, state.into()).await?;
        let found = work.find().await?;
        let quotas = work.quotas(found.as_ref()).await;
        let parts = match &found {
            Some(found) => iter::once(work.observation(found, state)).chain(work.attachment(found)).chain(filesystems::undeclared(&work.place, state)).collect(),
            None => vec![(asset.address(), work.absence())],
        };
        Ok(Self { found, quotas, parts, work })
    }
}

impl AssetWork<'_> {
    fn absence(&self) -> ResourceObservation {
        let recorded = self.object.as_ref().map(|object| format!("{} is gone at its supplier. Once its declaration is out, `destroy` drops its record", object.identity.id));
        let gone = recorded.or_else(|| self.place.asset.origin().id().map(|id| format!("{id} is gone at its supplier")));
        gone.map_or_else(|| ObservedState::Absent.into(), |reason| ResourceObservation::lost(ObservedState::Unread(reason)))
    }

    fn observation(&self, found: &Observation<AssetDetails>, state: &state::Snapshot) -> (reference::Address, ResourceObservation) {
        let address = &self.place.address;
        let identity = compared("identity", [None, state.object(address).map(|object| &object.identity), Some(&found.identity)]);
        let details = match (self.place.asset, &found.observed) {
            (Asset::Disk(declared), AssetDetails::Disk(disk)) => {
                let recorded = state.outputs::<storage::Disk>(address).map(|disk| &disk.details);
                let declared_kind = declared.kind.as_ref().map(kind);
                let kinds = [declared_kind.as_ref(), recorded.and_then(|disk| disk.kind.as_ref()), disk.kind.as_ref()];
                vec![
                    compared("bytes", [declared.size.map(|Size(bytes)| bytes.get()), recorded.and_then(|disk| disk.bytes), disk.bytes]),
                    compared("kind", kinds.map(|kind| kind.map(|kind| &kind.name))),
                    compared("iops", kinds.map(|kind| kind.and_then(|kind| kind.iops))),
                    compared("throughput", kinds.map(|kind| kind.and_then(|kind| kind.throughput))),
                ]
            }
            (_, AssetDetails::Address(reserved)) => vec![compared("ip", [None, state.outputs::<storage::ReservedAddress>(address).and_then(|reserved| reserved.details.ip), reserved.ip])],
            (_, AssetDetails::Snapshot(snapshot)) => {
                let recorded = state.outputs::<storage::Snapshot>(address).map(|snapshot| &snapshot.details.observed);
                vec![
                    compared("bytes", [None, recorded.and_then(|recorded| recorded.bytes), snapshot.bytes]),
                    compared("kind", [None, recorded.and_then(|recorded| recorded.kind.as_ref()), snapshot.kind.as_ref()]),
                    compared("source", [None, recorded.and_then(|recorded| recorded.source.as_ref()), snapshot.source.as_ref()]),
                ]
            }
            (_, AssetDetails::Image(image)) => {
                let recorded = state.outputs::<storage::Image>(address).map(|image| &image.details.observed);
                vec![
                    compared("architecture", [None, recorded.and_then(|recorded| recorded.architecture.as_ref()), image.architecture.as_ref()]),
                    compared("minimumDiskBytes", [None, recorded.and_then(|recorded| recorded.minimum_disk_bytes), image.minimum_disk_bytes]),
                ]
            }
            (Asset::Snapshot(_) | Asset::Address(_) | Asset::Image(_), AssetDetails::Disk(_)) => Vec::new(),
        };
        (address.clone(), observation(self.review(found), identity.into_iter().chain(details.into_iter().flatten())))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECLARATIONS]

pub(crate) fn reserved<'environment>(environment: &'environment Environment, machine: &'environment Id<{ Kind::Machine }>) -> impl Iterator<Item = reference::Address> + 'environment {
    environment.assets().filter(move |asset| matches!(asset, Asset::Address(_)) && asset.attachment() == Some(machine)).map(Asset::address)
}

fn unlocated(address: &reference::Address) -> DeploymentError { refused(address, "names no machine whose account and location it shares") }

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
    let place = Place::of(asset, state.into());
    let attachments = attachments::changes(&place, state);
    let filesystem = match asset {
        Asset::Disk(disk) => filesystems::change(disk),
        Asset::Snapshot(_) | Asset::Address(_) | Asset::Image(_) => None,
    };
    Ok(iter::once(acquisition(asset, environment, state)?).chain(attachments).chain(filesystem).collect())
}

fn acquisition(asset: Asset<'_>, environment: &Environment, state: &state::Snapshot) -> Result<DesiredChange, DeploymentError> {
    let address = asset.address();
    let (placed, site) = located(asset, environment).ok_or_else(|| unlocated(&address))?;
    let location = site.capacity.provider_scope().ok_or_else(|| unlocated(&address))?.location.into();
    let scope = ProviderScope { credential: placed.credential_scope().or_else(|| site.capacity.credential_scope()).cloned(), location };
    let previous = state.record(&address).and_then(|record| record.current.as_ref());
    let server = follows_server(asset, site).then(|| reference::Address::from(&site.id)).filter(|server| previous.is_none_or(|order| order.dependencies.contains(server)));
    Ok(DesiredChange::new(address, DesiredAction::Supplied(acquisition_action(asset.origin())), order(asset, scope)).needing(asset.dependency()).needing(server))
}

fn order(asset: Asset<'_>, scope: ProviderScope) -> Work {
    let origin = asset.origin().clone();
    match asset {
        Asset::Disk(assets::Disk { size, kind, snapshot, filesystem, placement, .. }) =>
            storage::Disk { scope, size: *size, kind: kind.clone(), snapshot: snapshot.clone(), filesystem: *filesystem, placement: placement.clone(), origin }.into(),
        Asset::Snapshot(DiskSnapshot { source, .. }) => storage::Snapshot { source: source.clone(), scope, origin }.into(),
        Asset::Address(ReservedAddress { family, resource_group, .. }) => storage::ReservedAddress { scope, family: *family, resource_group: resource_group.clone(), origin }.into(),
        Asset::Image(assets::Image { machine, .. }) => storage::Image { machine: machine.clone(), scope, origin }.into(),
    }
}

// --- [OBSERVATION]

pub(crate) async fn observe<'definition>(
    environment: &'definition Environment,
    accounts: &Accounts,
    state: &state::Snapshot,
    bound: NonZero<usize>,
) -> Vec<(reference::Address, Result<Observed<'definition>, DeploymentError>)> {
    each(environment.assets(), bound, async |asset| (asset.address(), Observed::read(asset, environment, accounts, state).await)).await
}

fn observation(reviewed: Result<BTreeSet<String>, String>, fields: impl IntoIterator<Item = Field>) -> ResourceObservation {
    let state = reviewed.map_or_else(ObservedState::Unread, ObservedState::from);
    ResourceObservation { state, fields: [(None, fields.into_iter().collect_vec())].into(), .. }
}

fn compared<T: Serialize>(name: &str, readings: [Option<T>; 3]) -> Option<Field> { Field::compared(name, readings.map(Reading::known)) }

// --- [STEPS]

pub(crate) async fn perform(connections: &Connections<'_>, state: &state::Snapshot, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
    let Connections { environment, operator, .. } = *connections;
    let address = &step.change.address;
    let asset = AssetWork::open(&address.root().clone().into(), environment, operator.supplier_accounts().await?, Identities::of(state, step)).await?;
    match (address.segments(), step.change.action) {
        ([_, Segment::Attachment], Action::Remove) => boxed(|| asset.detach(step)).await,
        (_, Action::Remove) => {
            let object = state.removable(address).ok_or_else(|| refused(address, "has no recorded native identity"))?;
            boxed(|| asset.remove(object, step)).await
        }
        ([_, Segment::Attachment], _) => boxed(|| asset.attach(step)).await,
        ([_, Segment::Attachment, Segment::Release], _) => boxed(|| asset.leave(connections, state, step)).await,
        _ => boxed(|| asset.acquire(state, step)).await,
    }
}
