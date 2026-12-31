use core::iter;
use std::collections::BTreeSet;

use bytesize::ByteSize;
use futures::future::OptionFuture;
use jiff::Timestamp;
use serde_json::{Value, json};
use zirbana::environment::Environment;
use zirbana::machine::Machine;
use zirbana::machine::assets::{self, Asset, AssetSite, DiskSnapshot, ReservedAddress};
use zirbana::provider::{ProviderLocation, ProviderScope};
use zirbana::quantities::Size;
use zirbana::reference::{self, Id, Kind, Origin, Segment};
use zirbana_accounts::{Location, ObjectReference, Observation, Provider, ProviderError, SyncStatus, quotas::Quota};
use zirbana_compute::addresses::{self, Address};
use zirbana_compute::disks::{self, Disk, Image, Snapshot};
use zirbana_compute::hardware::DiskKind;
use zirbana_compute::machines;
use zirbana_compute::offers::{CurrentDisk, DiskOrder, Order};
use zirbana_provisioning::desired::Desired;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Record;
use zirbana_volumes::mounts::DiskFilesystem;

use self::attachments::Place;
use crate::accounts::AssetDetails;
use crate::accounts::compute::{family, kind, order, provider};
use crate::accounts::providers::{Account, ComputeResource};
use crate::changes::acquisition_action;
use crate::changes::comparison::Field;
use crate::changes::objects::{acquired, review, withdraw};
use crate::changes::observation::ResourceObservation;
use crate::errors::refused;
use crate::host::{boxed, each};
use crate::operator::Operator;
use crate::state::work::storage::{self, DiskDetails};
use crate::state::work::{Infrastructure, Work};
use crate::state::{Identities, find_supplied};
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
    operator: Operator<'definition>,
    account: Account,
    source: Option<ObjectReference>,
    object: Option<ObjectReference>,
}

impl<'definition> Operator<'definition> {
    pub(crate) async fn asset(&self, address: &reference::Address, identities: Identities<'_>) -> Result<AssetWork<'definition>, DeploymentError> {
        let environment = self.environment;
        let asset = environment.asset(address).ok_or_else(|| refused(address, "is not declared"))?;
        let AssetSite { machine: site, scope, .. } = environment.asset_site(asset).ok_or_else(|| unlocated(address))?;
        let object = identities.acquired(address, asset.origin(), provider(&site.capacity))?;
        let unplaced = unplaced(asset, scope).filter(|_| object.is_none());
        unplaced.map_or(Ok(()), |reason| Err(refused(address, reason)))?;
        let (place, source) = (Place::of(asset, identities), asset.dependency().and_then(|source| identities.object(&source).cloned()));
        let followed = place.server.as_ref().filter(|_| object.is_none() && follows_server(asset, scope.location));
        let locating = followed.map(async |server| Ok::<_, DeploymentError>(self.accounts.compute(&site.capacity, Some(&server.identity.id)).await?.machines().require(server).await?.location));
        let observed = OptionFuture::from(locating).await.transpose()?;
        let location = observed.as_ref().map_or(scope.location, |observed| located(scope.location, observed));
        let account = self.accounts.account(ProviderScope { location, ..scope }, &site.capacity, site.origin.id()).await?;
        Ok(AssetWork { place, site, operator: self.clone(), account, source, object })
    }
}

impl AssetWork<'_> {
    fn refuse(&self, reason: impl Into<String>) -> DeploymentError { refused(&self.place.address, reason) }

    // --- [OBJECTS]

    pub(crate) fn provider(&self) -> Provider { self.account.machines().provider() }

    fn object(&self) -> Result<&ObjectReference, DeploymentError> { self.object.as_ref().ok_or_else(|| self.refuse("has no recorded native identity")) }

    fn source(&self) -> Result<&ObjectReference, DeploymentError> { self.source.as_ref().ok_or_else(|| self.refuse("its source is not ready")) }

    fn server(&self) -> Result<&ObjectReference, DeploymentError> { self.place.server.as_ref().ok_or_else(|| self.refuse("its machine has no verified provider allocation")) }

    async fn machine(&self) -> Result<Observation<machines::Machine>, DeploymentError> {
        let server = self.server()?;
        Ok(self.operator.accounts.compute(&self.site.capacity, Some(&server.identity.id)).await?.machines().require(server).await?)
    }

    pub(crate) async fn recorded(&self, object: &ObjectReference) -> Result<Option<Observation<AssetDetails>>, DeploymentError> {
        Ok(supplied!(self, supplier => supplier.recorded(object).await?.map(|found| found.map(AssetDetails::from))))
    }

    async fn current(&self) -> Result<Observation<AssetDetails>, DeploymentError> { Ok(supplied!(self, supplier => supplier.require(self.object()?).await?.map(AssetDetails::from))) }

    async fn find(&self) -> Result<Option<Observation<AssetDetails>>, DeploymentError> {
        let declared = self.place.asset.origin().id();
        Ok(supplied!(self, supplier => find_supplied(supplier, self.object.as_ref(), declared).await?.map(|found| found.map(AssetDetails::from))))
    }

    // --- [REVIEW]

    fn review(&self, found: &Observation<AssetDetails>) -> Result<BTreeSet<String>, String> {
        let differing = match (self.place.asset, &found.observed) {
            (Asset::Disk(declared), AssetDetails::Disk(disk)) => self.review_disk(declared, disk)?,
            _ => None,
        };
        review(self.place.asset.origin(), self.object.as_ref(), found, differing.map(str::to_owned))
    }

    fn review_disk(&self, declared: &assets::Disk, disk: &Disk) -> Result<Option<&'static str>, String> {
        let observed = disk.kind.as_ref().filter(|observed| declared.kind.as_ref().is_some_and(|declared| !observed.meets(&kind(declared))));
        observed.map_or(Ok(()), |observed| Err(format!("is of kind {observed}, and a disk keeps its kind. Declare that one, or another disk from a snapshot")))?;
        let Some(Size(bytes)) = declared.size else { return Ok(None) };
        let capabilities = self.account.storage::<Disk>().map_err(|error| error.to_string())?.capabilities();
        match (disk.growth(bytes, capabilities), disk.bytes) {
            (SyncStatus::Synced, _) => Ok(None),
            (SyncStatus::Refused(_), Some(_)) if matches!(declared.origin, Origin::Existing(_)) => Ok(None),
            (SyncStatus::Refused(reason), size) => {
                let size = size.map_or_else(|| "a size its supplier does not report".to_owned(), |bytes| ByteSize(bytes).to_string());
                Err(format!("has {size} and declares {}: {reason}", ByteSize(bytes.get())))
            }
            (SyncStatus::OutOfSync | SyncStatus::Progressing, _) => Ok(Some("bytes")),
        }
    }

    async fn quotas(&self, found: Option<&Observation<AssetDetails>>) -> Option<Vec<Result<Quota, ProviderError>>> {
        let order = match (self.place.asset, found) {
            (Asset::Disk(disk), Some(Observation { identity, observed: AssetDetails::Disk(observed), .. })) => {
                let Size(bytes) = disk.size.filter(|_| !matches!(disk.origin, Origin::Existing(_)))?;
                let current = CurrentDisk { id: &identity.id, bytes: observed.bytes.filter(|current| *current < bytes.get())? };
                Order::Disk(DiskOrder { bytes, kind: observed.kind.clone(), current: Some(current) })
            }
            (asset, _) => order(asset).filter(|_| self.object.is_none() && asset.origin().id().is_none())?,
        };
        Some(self.account.compute().quotas(&order, Timestamp::now()).await.unwrap_or_else(|error| vec![Err(error)]))
    }

    // --- [CHANGES]

    async fn acquire(&self, state: &state::Snapshot, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let origin = self.place.asset.origin();
        Ok(match self.place.asset {
            Asset::Disk(disk) => {
                let size = step.change.work_of::<storage::Disk>().and_then(|order| order.size);
                let create = async |step: &mut Step<'_, _, _>| {
                    let Size(bytes) = size.ok_or_else(|| self.refuse("a new disk needs a size"))?;
                    let snapshot = disk.snapshot.as_ref().map(|_| self.source()).transpose()?;
                    Ok(step.create(self.account.storage()?, disks::Request { bytes, kind: disk.kind.as_ref().map(kind).as_ref(), snapshot }).await?)
                };
                let (object, found) = self.obtain::<Disk>(state, step, create).await?;
                let due = size.filter(|Size(bytes)| !found.is_ready() || found.observed.bytes.is_some_and(|current| current < bytes.get()));
                let Disk { bytes, kind, .. } = match due {
                    Some(Size(bytes)) => step.change(self.account.storage::<Disk>()?, &object, disks::Change::Grow(bytes), None).await?.observed,
                    None => found.observed,
                };
                let details = DiskDetails { bytes, kind, initialization: self.initialization(&object, state, step) };
                acquired::<storage::Disk, _>(step, object, origin, details)
            }
            Asset::Snapshot(_) => {
                let create = async |step: &mut Step<'_, _, _>| Ok(step.create(self.account.storage()?, &self.account.storage::<Disk>()?.require(self.source()?).await?).await?);
                let (object, _) = self.obtain::<Snapshot>(state, step, create).await?;
                acquired::<storage::Snapshot, _>(step, object, origin, ())
            }
            Asset::Address(address) => {
                let create = async |step: &mut Step<'_, _, _>| {
                    let machine = OptionFuture::from(self.place.server.is_some().then(|| self.machine())).await.transpose()?;
                    Ok(step.create(self.account.storage()?, addresses::Request { family: family(address.family), machine: machine.as_ref() }).await?)
                };
                let (object, found) = self.obtain::<Address>(state, step, create).await?;
                acquired::<storage::ReservedAddress, _>(step, object, origin, found.observed.ip)
            }
            Asset::Image(_) => {
                let create = async |step: &mut Step<'_, _, _>| Ok(step.create(self.account.storage()?, &self.machine().await?).await?);
                let (object, _) = self.obtain::<Image>(state, step, create).await?;
                acquired::<storage::Image, _>(step, object, origin, ())
            }
        })
    }

    async fn obtain<T: Clone + ComputeResource + Into<AssetDetails>>(
        &self,
        state: &state::Snapshot,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
        create: impl AsyncFnOnce(&mut Step<'_, Infrastructure, DeploymentError>) -> Result<(ObjectReference, Observation<T>), DeploymentError>,
    ) -> Result<(ObjectReference, Observation<T>), DeploymentError> {
        let (object, found) = state.obtain(self.account.storage::<T>()?, self.place.asset.origin(), step, create).await?;
        self.review(&found.clone().map(Into::into)).map_err(|reason| self.refuse(reason))?;
        Ok((object, found))
    }

    fn initialization(&self, object: &ObjectReference, state: &state::Snapshot, step: &Step<'_, Infrastructure, DeploymentError>) -> Option<DiskFilesystem> {
        let recorded = step.outputs_of::<storage::Disk>().and_then(|disk| disk.details.initialization).filter(|filesystem| Some(filesystem.uuid) == object.owner);
        let ordered = || {
            let mut requests = iter::once(&*step.request).chain(state.record(&self.place.address).into_iter().flat_map(Record::requests));
            let request = requests.find(|request| Some(request.id) == object.owner && request.action == Action::Create)?;
            let order = request.work_of::<storage::Disk>().filter(|order| order.snapshot.is_none())?;
            Some(DiskFilesystem { uuid: request.id, format: filesystems::format(order.filesystem?) })
        };
        recorded.or_else(ordered)
    }

    pub(crate) async fn withdraw(&self, object: &ObjectReference, is_adopted: bool, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        supplied!(self, supplier => withdraw(step, supplier, object, is_adopted).await)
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
    async fn read(asset: Asset<'definition>, operator: &Operator<'definition>, state: &state::Snapshot) -> Result<Self, DeploymentError> {
        let work = operator.asset(&asset.address(), state.into()).await?;
        let found = work.find().await?;
        let quotas = work.quotas(found.as_ref()).await;
        let parts = match &found {
            Some(found) => iter::once(work.observation(found, state)).chain(work.attachment(found)).chain(filesystems::undeclared(&work.place, state)).collect(),
            None => vec![(asset.address(), ResourceObservation::absent(work.object.as_ref(), asset.origin().id()))],
        };
        Ok(Self { found, quotas, parts, work })
    }
}

impl AssetWork<'_> {
    fn observation(&self, found: &Observation<AssetDetails>, state: &state::Snapshot) -> (reference::Address, ResourceObservation) {
        let address = &self.place.address;
        let identity = Field::of("identity", (), state.object(address).map(|object| &object.identity), &found.identity);
        let details = match (self.place.asset, &found.observed) {
            (Asset::Disk(declared), AssetDetails::Disk(disk)) => {
                let (declared_kind, recorded) = (declared.kind.as_ref().map(kind), state.outputs::<storage::Disk>(address).map(|disk| &disk.details));
                let recorded_kind = recorded.and_then(|disk| disk.kind.as_ref());
                let part = |name: &str, read: fn(&DiskKind) -> Value| Field::of(name, declared_kind.as_ref().map(read), recorded_kind.map(read), disk.kind.as_ref().map(read));
                vec![
                    Field::of("bytes", declared.size.map(|Size(bytes)| bytes), recorded.and_then(|disk| disk.bytes), disk.bytes),
                    part("kind", |kind| json!(kind.name)),
                    part("iops", |kind| json!(kind.iops)),
                    part("throughput", |kind| json!(kind.throughput)),
                ]
            }
            (_, AssetDetails::Address(reserved)) => vec![Field::of("ip", (), state.outputs::<storage::ReservedAddress>(address).map(|reserved| reserved.details), reserved.ip)],
            (_, AssetDetails::Snapshot(_) | AssetDetails::Image(_)) | (Asset::Snapshot(_) | Asset::Address(_) | Asset::Image(_), AssetDetails::Disk(_)) => Vec::new(),
        };
        let fields = identity.into_iter().chain(details.into_iter().flatten());
        (address.clone(), ResourceObservation::from(self.review(found)).with_fields(fields))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECLARATIONS]

pub(crate) fn reserved<'environment>(environment: &'environment Environment, machine: &'environment Id<{ Kind::Machine }>) -> impl Iterator<Item = reference::Address> + 'environment {
    environment.assets().filter(move |asset| matches!(asset, Asset::Address(_)) && asset.attachment() == Some(machine)).map(Asset::address)
}

fn unlocated(address: &reference::Address) -> DeploymentError { refused(address, "names no machine whose account and location it shares") }

fn follows_server(asset: Asset<'_>, location: ProviderLocation<'_>) -> bool {
    matches!(asset, Asset::Disk(disk) if !disk.detached && disk.origin == Origin::Create)
        && matches!(location, ProviderLocation::Aws { zone: None, .. } | ProviderLocation::Azure { zone: None, .. } | ProviderLocation::Digitalocean { region: None })
}

fn located<'site>(location: ProviderLocation<'site>, observed: &'site Location) -> ProviderLocation<'site> {
    match location {
        ProviderLocation::Aws { region, zone: None } => ProviderLocation::Aws { region, zone: observed.zone.as_deref() },
        ProviderLocation::Azure { subscription, region, zone: None } => ProviderLocation::Azure { subscription, region, zone: observed.zone.as_deref() },
        ProviderLocation::Digitalocean { region: None } => ProviderLocation::Digitalocean { region: observed.region.as_deref() },
        location => location,
    }
}

const fn unplaced(asset: Asset<'_>, ProviderScope { location, placement, .. }: ProviderScope<'_>) -> Option<&'static str> {
    let Asset::Disk(assets::Disk { origin: Origin::Create, detached, .. }) = asset else { return None };
    match location {
        ProviderLocation::Incus { .. } if placement.is_none() => Some("a new Incus disk needs a storage pool on the machine or disk"),
        ProviderLocation::Digitalocean { region: None } if *detached => Some("a detached DigitalOcean disk needs a region on its machine"),
        ProviderLocation::Aws { zone: None, .. } if *detached => Some("a detached AWS disk needs a zone on its machine"),
        _ => None,
    }
}

// --- [PLANS]

pub(crate) fn changes(asset: Asset<'_>, environment: &Environment, state: &state::Snapshot) -> Result<Vec<Desired<Infrastructure>>, DeploymentError> {
    let place = Place::of(asset, state.into());
    let attachments = attachments::changes(&place, state);
    let filesystem = match asset {
        Asset::Disk(disk) => filesystems::change(disk),
        Asset::Snapshot(_) | Asset::Address(_) | Asset::Image(_) => None,
    };
    Ok(iter::once(acquisition(asset, environment, state)?).chain(attachments).chain(filesystem).collect())
}

fn acquisition(asset: Asset<'_>, environment: &Environment, state: &state::Snapshot) -> Result<Desired<Infrastructure>, DeploymentError> {
    let address = asset.address();
    let AssetSite { machine: site, scope, .. } = environment.asset_site(asset).ok_or_else(|| unlocated(&address))?;
    let previous = state.record(&address).and_then(|record| record.current.as_ref());
    let server = follows_server(asset, scope.location).then(|| reference::Address::from(&site.id)).filter(|server| previous.is_none_or(|order| order.dependencies.contains(server)));
    Ok(Desired::supplied(address, acquisition_action(asset.origin()), work(asset, json!(scope.without_placement()))).needing(asset.dependency()).needing(server))
}

fn work(asset: Asset<'_>, scope: Value) -> Work {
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

impl<'definition> Operator<'definition> {
    pub(crate) async fn observe_assets(&self, state: &state::Snapshot) -> Vec<(reference::Address, Result<Observed<'definition>, DeploymentError>)> {
        each(self.environment.assets(), self.run.parallel, async |asset| (asset.address(), Observed::read(asset, self, state).await)).await
    }
}

// --- [STEPS]

impl Operator<'_> {
    pub(crate) async fn change_asset(&self, state: &state::Snapshot, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let address = &step.change.address;
        let asset = self.asset(&address.root().clone().into(), Identities::of(state, step)).await?;
        match (address.segments(), step.change.action) {
            ([_, Segment::Attachment], Action::Remove) => boxed(|| asset.detach(step)).await,
            (_, Action::Remove) => {
                let object = state.removable(address).ok_or_else(|| refused(address, "has no recorded native identity"))?;
                boxed(|| asset.withdraw(object, false, step)).await.map(|()| Outputs::default())
            }
            ([_, Segment::Attachment], _) => boxed(|| asset.attach(step)).await,
            ([_, Segment::Attachment, Segment::Release], _) => boxed(|| asset.leave(state, step)).await,
            _ => boxed(|| asset.acquire(state, step)).await,
        }
    }
}
