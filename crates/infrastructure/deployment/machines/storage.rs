use core::fmt::Display;
use core::iter;
use std::collections::BTreeSet;
use std::sync::Arc;

use bytesize::ByteSize;
use futures::future::OptionFuture;
use jiff::Timestamp;
use serde_json::{Value, json};
use zirbana::environment::Environment;
use zirbana::machine::Machine;
use zirbana::machine::assets::{self, AddressFamily, Asset, AssetSite, DiskSnapshot, ReservedAddress};
use zirbana::provider::{ProviderAccount, ProviderScope};
use zirbana::quantities::Size;
use zirbana::reference::{self, Id, Kind, Origin};
use zirbana_accounts::{Location, ObjectReference, Observation, Provider, Resource, Supplier, SyncStatus, quotas::Quota};
use zirbana_compute::addresses::{self, Address};
use zirbana_compute::disks::{self, Disk, Image, ImageRequest, Snapshot};
use zirbana_compute::hardware::DiskKind;
use zirbana_compute::offers::{CurrentDisk, DiskOrder, Order};
use zirbana_compute::{Compute, Suppliers, machines};
use zirbana_costs::{Partial, quotes::Quote};
use zirbana_provisioning::desired::Desired;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Record;
use zirbana_volumes::mounts::DiskFilesystem;

use self::attachments::Place;
use crate::accounts::AssetDetails;
use crate::accounts::compute::{family, kind, order, provider};
use crate::changes::acquisition_action;
use crate::changes::objects::{acquired, find_supplied, review, withdraw};
use crate::changes::observation::{Field, ResourceObservation};
use crate::errors::refused;
use crate::host::each;
use crate::operator::Operator;
use crate::state::Identities;
use crate::state::work::storage::{self, DiskDetails};
use crate::state::work::{Infrastructure, Work};
use crate::{DeploymentError, state};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod attachments;
pub(crate) mod filesystems;

// --- [TYPES] ---------------------------------------------------------------------------

trait Ordered: Resource + Into<AssetDetails> {
    async fn order<Sent>(work: &AssetWork<'_>, send: impl AsyncFnOnce(Self::Request<'_>) -> Result<Sent, DeploymentError>) -> Result<Option<Sent>, DeploymentError>;

    fn change<'work>(_: &'work AssetWork<'_>, _: Self::Capabilities, _: &Self) -> Result<Option<Self::Change<'work>>, String> { Ok(None) }
}

macro_rules! supplied {
    ($work:expr, $supplier:ident => $use:expr) => { supplied!($work, $supplier => $use; Disk in disks, Snapshot in snapshots, Address in addresses, Image in images) };
    ($work:expr, $supplier:ident => $use:expr; $($kind:ident in $field:ident),+) => {
        match $work.place.asset {
            $(Asset::$kind(_) => {
                let $supplier = $work.supplier(|account| account.$field)?;
                $use
            })+
        }
    };
}

pub(crate) struct AssetWork<'definition> {
    place: Place<'definition>,
    site: &'definition Machine,
    operator: Operator<'definition>,
    account: Arc<dyn Compute>,
    source: Option<ObjectReference>,
    object: Option<ObjectReference>,
    follows_server: bool,
}

impl AssetWork<'_> {
    fn refuse(&self, reason: impl Display) -> DeploymentError { refused(&self.place.address, reason) }

    // --- [OBJECTS]

    pub(crate) fn provider(&self) -> Provider { self.account.provider() }

    fn supplier<'account, T: Resource>(&'account self, choose: impl FnOnce(Suppliers<'account>) -> Option<&'account dyn Supplier<T>>) -> Result<&'account dyn Supplier<T>, DeploymentError> {
        choose(self.account.suppliers()).ok_or_else(|| self.refuse(format_args!("{} has no {} that stands apart from a server", self.provider(), T::KIND)))
    }

    pub(crate) async fn recorded(&self, object: &ObjectReference) -> Result<Option<Observation<AssetDetails>>, DeploymentError> {
        Ok(supplied!(self, supplier => supplier.recorded(object).await?.map(|found| found.map(AssetDetails::from))))
    }

    fn object(&self) -> Result<&ObjectReference, DeploymentError> { self.object.as_ref().ok_or_else(|| self.refuse("has no recorded native identity")) }
    fn server(&self) -> Result<&ObjectReference, DeploymentError> { self.place.server.as_ref().ok_or_else(|| self.refuse("its machine has no verified provider allocation")) }

    async fn machine(&self) -> Result<Observation<machines::Machine>, DeploymentError> {
        let server = self.server()?;
        Ok(self.operator.accounts.compute(&self.site.capacity, Some(&server.identity.id)).await?.machines().require(server).await?)
    }

    async fn current(&self) -> Result<Observation<AssetDetails>, DeploymentError> { Ok(supplied!(self, supplier => supplier.require(self.object()?).await?.map(AssetDetails::from))) }

    async fn find<T: Ordered>(&self, supplier: &dyn Supplier<T>, state: &state::Snapshot) -> Result<Option<(Observation<AssetDetails>, ResourceObservation)>, DeploymentError> {
        let Place { address, asset, .. } = &self.place;
        let reviewing = state.is_new(address, asset.origin()).then(|| T::order(self, async |request| Ok(supplier.review(&request)?)));
        OptionFuture::from(reviewing).await.transpose()?;
        let found = find_supplied(supplier, self.object.as_ref(), asset.origin().id()).await?;
        Ok(found.map(|found| {
            let reviewed = self.review(supplier, &found).map(|(differing, _)| differing);
            (found.map(Into::into), reviewed.into())
        }))
    }

    // --- [REVIEW]

    fn review<T: Ordered>(&self, supplier: &dyn Supplier<T>, found: &Observation<T>) -> Result<(BTreeSet<String>, Option<T::Change<'_>>), String> {
        let change = T::change(self, supplier.capabilities(), &found.observed)?;
        let differing = change.iter().flat_map(|change| supplier.compare(found, change).differences).map(|difference| difference.field.to_string());
        Ok((review(self.place.asset.origin(), self.object.as_ref(), found, differing)?, change))
    }

    async fn limits(&self, found: Option<&Observation<AssetDetails>>) -> Option<Partial<Quota>> {
        let order = match (self.place.asset, found) {
            (Asset::Disk(disk), Some(Observation { identity, observed: AssetDetails::Disk(observed), .. })) => {
                let Size(bytes) = disk.size.filter(|_| !matches!(disk.origin, Origin::Existing(_)))?;
                let current = CurrentDisk { id: &identity.id, bytes: observed.bytes.filter(|current| *current < bytes.get())? };
                Order::Disk(DiskOrder { bytes, kind: observed.kind.clone(), current: Some(current) })
            }
            (asset, _) => order(asset).filter(|_| self.object.is_none() && asset.origin().id().is_none())?,
        };
        let quote = self.account.quote(&order, Timestamp::now()).await.unwrap_or_else(|error| Quote::unknown(&error));
        Some(quote.limits.await)
    }

    fn observation(&self, found: &Observation<AssetDetails>, reviewed: ResourceObservation, state: &state::Snapshot) -> (reference::Address, ResourceObservation) {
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
        (address.clone(), reviewed.with_fields(fields))
    }

    // --- [CHANGES]

    pub(crate) async fn acquire(self, state: &state::Snapshot, step: &mut Step<'_, Infrastructure>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let ordered = if let Asset::Disk(declared) = self.place.asset { step.change.work_of::<storage::Disk>().map(|order| order.disk(declared)) } else { None };
        let asset = ordered.as_ref().map_or(self.place.asset, Asset::Disk);
        let source = asset.dependency().and_then(|source| Identities::of(state, step).object(&source).cloned());
        let work = AssetWork { place: Place { asset, ..self.place }, source, ..self };
        let (object, found) = supplied!(work, supplier => work.obtain(supplier, state, step).await?);
        let origin = asset.origin();
        Ok(match found {
            AssetDetails::Disk(Disk { bytes, kind, .. }) => {
                let details = DiskDetails { bytes, kind, initialization: work.initialization(&object, state, step) };
                acquired::<storage::Disk, _>(step, object, origin, details)
            }
            AssetDetails::Snapshot(_) => acquired::<storage::Snapshot, _>(step, object, origin, ()),
            AssetDetails::Address(address) => acquired::<storage::ReservedAddress, _>(step, object, origin, address.ip),
            AssetDetails::Image(_) => acquired::<storage::Image, _>(step, object, origin, ()),
        })
    }

    pub(crate) async fn withdraw(&self, object: &ObjectReference, is_adopted: bool, step: &mut Step<'_, Infrastructure>) -> Result<(), DeploymentError> {
        supplied!(self, supplier => withdraw(step, supplier, object, is_adopted).await)
    }

    async fn obtain<T: Ordered>(&self, supplier: &dyn Supplier<T>, state: &state::Snapshot, step: &mut Step<'_, Infrastructure>) -> Result<(ObjectReference, AssetDetails), DeploymentError> {
        let unready = || self.refuse("what it is made from is not ready");
        let create = async |step: &mut Step<'_, Infrastructure>| {
            (self.source.is_some() || self.place.asset.dependency().is_none()).ok_or_else(unready)?;
            T::order(self, async |request| step.create(supplier, request).await).await?.ok_or_else(unready)
        };
        let change = |found: &Observation<T>| self.review(supplier, found).map(|(_, change)| change).map_err(|reason| self.refuse(reason));
        let (object, found) = state.obtain(supplier, self.place.asset.origin(), step, create, change).await?;
        Ok((object, found.observed.into()))
    }

    fn initialization(&self, object: &ObjectReference, state: &state::Snapshot, step: &Step<'_, Infrastructure>) -> Option<DiskFilesystem> {
        let recorded = step.record.outputs_of::<storage::Disk>().and_then(|disk| disk.details.initialization).filter(|filesystem| Some(filesystem.uuid) == object.owner);
        let ordered = || {
            let mut requests = iter::once(&*step.request).chain(state.record(&self.place.address).into_iter().flat_map(Record::requests));
            let request = requests.find(|request| Some(request.id) == object.owner && request.action == Action::Create)?;
            let order = request.work_of::<storage::Disk>().filter(|order| order.snapshot.is_none())?;
            Some(DiskFilesystem { uuid: request.id, format: filesystems::format(order.filesystem?) })
        };
        recorded.or_else(ordered)
    }
}

pub(crate) struct Observed<'definition> {
    pub(crate) found: Option<Observation<AssetDetails>>,
    pub(crate) limits: Option<Partial<Quota>>,
    pub(crate) parts: Vec<(reference::Address, ResourceObservation)>,
    work: AssetWork<'definition>,
}

impl<'definition> Observed<'definition> {
    async fn read(asset: Asset<'definition>, operator: &Operator<'definition>, state: &state::Snapshot) -> Result<Self, DeploymentError> {
        let work = operator.asset(&asset.address(), state.into()).await?;
        let (found, reviewed) = supplied!(work, supplier => work.find(supplier, state).await?).unzip();
        let limits = work.limits(found.as_ref()).await;
        let parts = match found.as_ref().zip(reviewed) {
            Some((found, reviewed)) => iter::once(work.observation(found, reviewed, state)).chain(work.attachment(found)).chain(filesystems::undeclared(&work.place, state)).collect(),
            None => vec![(asset.address(), ResourceObservation::absent(work.object.as_ref(), asset.origin().id()))],
        };
        Ok(Self { found, limits, parts, work })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECLARATIONS]

pub(crate) fn reserved<'environment>(environment: &'environment Environment, machine: &'environment Id<{ Kind::Machine }>) -> impl Iterator<Item = reference::Address> + 'environment {
    environment.assets().filter(move |asset| matches!(asset, Asset::Address(_)) && asset.attachment() == Some(machine)).map(Asset::address)
}

fn unlocated(address: &reference::Address) -> DeploymentError { refused(address, "names no machine whose account and location it shares") }
fn follows_server(asset: Asset<'_>, scope: ProviderScope<'_>) -> bool { asset.attachment().is_some() && !matches!(scope.account, ProviderAccount::Incus { .. }) && unplaced(asset, scope).is_some() }

fn unplaced(asset: Asset<'_>, ProviderScope { account, region, zone, placement, .. }: ProviderScope<'_>) -> Option<&'static str> {
    match (asset, account) {
        _ if *asset.origin() != Origin::Create => None,
        (Asset::Disk(_), ProviderAccount::Incus { .. }) if placement.is_none() => Some("a new Incus disk needs a storage pool on the machine or disk"),
        (Asset::Disk(assets::Disk { detached: true, .. }), ProviderAccount::Azure { .. }) => None,
        (Asset::Disk(_), ProviderAccount::Aws | ProviderAccount::Azure { .. }) if zone.is_none() => Some("a detached AWS disk needs a zone on its machine"),
        (Asset::Disk(_) | Asset::Address(_), ProviderAccount::Digitalocean) if region.is_none() => Some("a detached disk or address at DigitalOcean needs a region on its machine"),
        (Asset::Address(ReservedAddress { family: AddressFamily::Ipv6, .. }), ProviderAccount::Google { .. }) =>
            Some("a detached IPv6 address at Google Cloud needs a machine, from whose subnet it comes"),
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
    let AssetSite { machine: site, scope } = environment.asset_site(asset).ok_or_else(|| unlocated(&address))?;
    let previous = state.current(&address);
    let server = follows_server(asset, scope).then(|| reference::Address::from(&site.id)).filter(|server| previous.is_none_or(|order| order.dependencies.contains(server)));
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

// --- [ORDERS]

impl storage::Disk {
    fn disk(&self, declared: &assets::Disk) -> assets::Disk { assets::Disk { size: self.size, kind: self.kind.clone(), snapshot: self.snapshot.clone(), ..declared.clone() } }
}

impl Ordered for Disk {
    async fn order<Sent>(work: &AssetWork<'_>, send: impl AsyncFnOnce(Self::Request<'_>) -> Result<Sent, DeploymentError>) -> Result<Option<Sent>, DeploymentError> {
        let Asset::Disk(assets::Disk { size: Some(Size(bytes)), kind: declared, .. }) = work.place.asset else { return Ok(None) };
        let reading = work.source.as_ref().map(async |source| Ok::<_, DeploymentError>(work.supplier(|account| account.snapshots)?.require(source).await?));
        let (source, kind) = (OptionFuture::from(reading).await.transpose()?, declared.as_ref().map(kind));
        let request = disks::Request { bytes: *bytes, kind: kind.as_ref(), snapshot: source.as_ref() };
        send(request).await.map(Some)
    }

    fn change<'work>(work: &'work AssetWork<'_>, capabilities: Self::Capabilities, disk: &Self) -> Result<Option<Self::Change<'work>>, String> {
        let Asset::Disk(assets::Disk { kind: declared, size, origin, .. }) = work.place.asset else { return Ok(None) };
        let other = disk.kind.as_ref().filter(|observed| declared.as_ref().is_some_and(|declared| !observed.meets(&kind(declared))));
        other.map_or(Ok(()), |other| Err(format!("is of kind {other}, and a disk keeps its kind. Declare that one, or another disk from a snapshot")))?;
        let Some(Size(bytes)) = *size else { return Ok(None) };
        match (disk.growth(bytes, capabilities), disk.bytes) {
            (SyncStatus::Refused(_), Some(_)) if matches!(origin, Origin::Existing(_)) => Ok(None),
            (SyncStatus::Refused(reason), present) => {
                let present = present.map_or_else(|| "a size its supplier does not report".to_owned(), |bytes| ByteSize(bytes).to_string());
                Err(format!("has {present} and declares {}: {reason}", ByteSize(bytes.get())))
            }
            (SyncStatus::Synced | SyncStatus::OutOfSync | SyncStatus::Progressing, _) => Ok(Some(disks::Change::Grow(bytes))),
        }
    }
}

impl Ordered for Snapshot {
    async fn order<Sent>(work: &AssetWork<'_>, send: impl AsyncFnOnce(Self::Request<'_>) -> Result<Sent, DeploymentError>) -> Result<Option<Sent>, DeploymentError> {
        OptionFuture::from(work.source.as_ref().map(async |source| send(&work.supplier(|account| account.disks)?.require(source).await?).await)).await.transpose()
    }
}

impl Ordered for Address {
    async fn order<Sent>(work: &AssetWork<'_>, send: impl AsyncFnOnce(Self::Request<'_>) -> Result<Sent, DeploymentError>) -> Result<Option<Sent>, DeploymentError> {
        let Asset::Address(address) = work.place.asset else { return Ok(None) };
        let machine = OptionFuture::from(work.place.server.is_some().then(|| work.machine())).await.transpose()?;
        let request = addresses::Request { family: family(address.family), machine: machine.as_ref() };
        OptionFuture::from((machine.is_some() || !work.follows_server).then(|| send(request))).await.transpose()
    }
}

impl Ordered for Image {
    async fn order<Sent>(work: &AssetWork<'_>, send: impl AsyncFnOnce(Self::Request<'_>) -> Result<Sent, DeploymentError>) -> Result<Option<Sent>, DeploymentError> {
        OptionFuture::from(work.place.server.as_ref().map(async |_| send(ImageRequest { machine: &work.machine().await?, .. }).await)).await.transpose()
    }
}

// --- [OBSERVATION]

impl<'definition> Operator<'definition> {
    pub(crate) async fn asset(&self, address: &reference::Address, identities: Identities<'_>) -> Result<AssetWork<'definition>, DeploymentError> {
        let environment = self.environment;
        let asset = environment.asset(address).ok_or_else(|| refused(address, "is not declared"))?;
        let AssetSite { machine: site, scope } = environment.asset_site(asset).ok_or_else(|| unlocated(address))?;
        let object = identities.acquired(address, asset.origin(), provider(&site.capacity))?;
        let follows_server = follows_server(asset, scope);
        let unplaced = unplaced(asset, scope).filter(|_| object.is_none() && !follows_server);
        unplaced.map_or(Ok(()), |reason| Err(refused(address, reason)))?;
        let (place, source) = (Place::of(asset, identities), asset.dependency().and_then(|source| identities.object(&source).cloned()));
        let followed = OptionFuture::from((object.is_none() && follows_server).then(|| self.server(site, identities))).await.transpose()?.flatten();
        let Location { region, zone } = followed.as_ref().map_or(const { &Location { .. } }, |server| &server.location);
        let scope = ProviderScope { region: scope.region.or(region.as_deref()), zone: scope.zone.or(zone.as_deref()), ..scope };
        let account = self.accounts.account(scope, site.origin.id()).await?;
        Ok(AssetWork { place, site, operator: self.clone(), account, source, object, follows_server })
    }

    pub(crate) async fn observe_assets(&self, state: &state::Snapshot) -> Vec<(reference::Address, Result<Observed<'definition>, DeploymentError>)> {
        each(self.environment.assets(), self.run.parallel, async |asset| (asset.address(), Observed::read(asset, self, state).await)).await
    }
}
