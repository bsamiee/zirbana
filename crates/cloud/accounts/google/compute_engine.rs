use async_trait::async_trait;
use futures::{StreamExt, TryFutureExt, TryStreamExt, stream, stream::BoxStream};
use google_cloud_compute_v1::{client, model};
use google_cloud_gax::error::Error;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::mutations::{Mutation, mutations};
use super::{Client, PROVIDER, Project, Service, items, located, optional, pages};
use crate::errors::{ProviderError, Status};
use crate::natives::{Kind, Natives};
use crate::operations::{Operation, gone};
use crate::orders::{Guarantees, Idempotency, Submission};
use crate::polling::uncontended;
use crate::resource::{self, Condition, Lookup, Observation, Owner, Ownership};
use crate::supplier::Scope;

// --- [VALUES] --------------------------------------------------------------------------

const NAME_PREFIX: &str = "resource";

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait Native: Clone + Send + Sync + 'static {
    const COLLECTION: &'static str;
    const OWNERSHIP: Ownership;

    fn place<'place>(_: &'place Project, _: &'place resource::Location) -> Result<Location<&'place str>, ProviderError> { Ok(Location::Global) }

    fn path<'path>(project: &'path Project, location: &'path resource::Location, id: &'path str) -> Result<Path<'path>, ProviderError> {
        let matches_resource = |project_id: &str, collection: &str| project_id == project.id && collection == Self::COLLECTION;
        match *resource_path(id).split('/').collect::<Vec<_>>() {
            [name] => Ok(Path { place: Self::place(project, location)?, name }),
            ["projects", project_id, "global", collection, name] if matches_resource(project_id, collection) => Ok(Path { place: Location::Global, name }),
            ["projects", project_id, "regions", region, collection, name] if matches_resource(project_id, collection) => Ok(Path { place: Location::Region(region), name }),
            ["projects", project_id, "zones", zone, collection, name] if matches_resource(project_id, collection) => Ok(Path { place: Location::Zone(zone), name }),
            _ => Err(PROVIDER.refuse(id, "it is in another project or of another kind")),
        }
    }

    fn at<'found, T>(project: &'found Project, found: &'found Observation<T>) -> Result<Path<'found>, ProviderError> { Self::path(project, &found.location, &found.identity.id) }
    fn condition(&self) -> Condition { Condition::Ready }
    fn observation<T>(&self, condition: Condition, observed: T) -> Result<Observation<T>, ProviderError>;
    fn list(project: &Project, filter: Option<String>) -> BoxStream<'_, Result<Self, ProviderError>>;
    async fn read(project: &Project, path: Path<'_>) -> Result<Option<Self>, ProviderError>;
    async fn insert(self, project: &Project, path: Path<'_>) -> Result<Operation, ProviderError>;
    async fn mark(self, project: &Project, path: Path<'_>, owner: Uuid) -> Result<Operation, ProviderError>;
    async fn delete(project: &Project, path: Path<'_>) -> Result<Operation, ProviderError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Location<Place = String> {
    Global,
    Region(Place),
    Zone(Place),
}

impl<'place> Location<&'place str> {
    pub const fn name(self) -> &'place str {
        match self {
            Self::Global => "",
            Self::Region(name) | Self::Zone(name) => name,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Path<'path> {
    pub place: Location<&'path str>,
    pub name: &'path str,
}

impl Path<'_> {
    fn misplaced<T>(self) -> Result<T, ProviderError> { Err(PROVIDER.refuse(self.name, "its kind has no such place")) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PROJECTS]

impl Project {
    pub async fn insert<T: Kind<Self>, N: Native>(&self, request: &T::Request<'_>, owner: Uuid, body: N) -> Result<Submission, ProviderError>
    where Self: Natives<T::Native> {
        Natives::<N>::submit(self, (), T::id(self, request, owner)?, owner, body).await
    }

    pub async fn revise<N: Native, T: Sync, Sent>(&self, found: &Observation<T>, change: impl Fn(N) -> Sent + Send + Sync) -> Result<Operation, ProviderError>
    where Sent: Future<Output = Result<Operation, ProviderError>> + Send {
        let path = N::at(self, found)?;
        let send = async || change(found.confirm(PROVIDER, identified::<N>(self, path).await?)?.observed).await;
        uncontended(self.limits(), Status::Changed, send).await
    }
}

impl<N: Native> Natives<N> for Project {
    type Order = N;

    fn guarantees((): ()) -> Guarantees { Guarantees { ownership: N::OWNERSHIP, idempotency: Idempotency::Name } }
    fn rows(&self, (): (), _: Option<Lookup<'_>>) -> BoxStream<'_, Result<N, ProviderError>> { N::list(self, None) }

    async fn fetch(&self, (): (), id: &str) -> Result<Option<N>, ProviderError> {
        match N::path(self, &self.location, id) {
            Ok(path) => N::read(self, path).await,
            Err(_) if !id.contains('/') => PROVIDER.unique(id, N::list(self, Some(format!("name = {id:?}"))).try_collect::<Vec<_>>().await?),
            Err(error) => Err(error),
        }
    }

    fn id(&self, (): (), owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(Owner::name(NAME_PREFIX, owner))) }

    async fn submit(&self, (): (), id: Option<String>, owner: Uuid, body: N) -> Result<Submission, ProviderError> {
        let path = N::path(self, &self.location, id.as_deref().ok_or_else(|| PROVIDER.uncreatable(owner))?)?;
        let operation = body.insert(self, path).await?;
        Ok(Submission { id, operation })
    }

    async fn tag<T: Sync>(&self, (): (), found: &Observation<T>, owner: Uuid) -> Result<Operation, ProviderError> {
        let path = N::at(self, found)?;
        self.revise(found, |native: N| native.mark(self, path, owner)).await
    }

    async fn erase<T: Sync>(&self, (): (), found: &Observation<T>, _: Uuid) -> Result<Operation, ProviderError> { gone(N::delete(self, N::at(self, found)?).await) }
}

// --- [NATIVES]

macro_rules! mutation {
    ($client:ident $module:ident ($place:ident $($field:ident)?) $($call:ident $request:ident),+) => {
        mutations!(|self, project| self.set_project(&project.id), client::$client, concat!("compute.", stringify!($module)), Service::Compute(Location::$place$((self.$field.clone()))?),
            $($call model::$module::$request),+);
    };
}

macro_rules! with_location {
    ($request:expr, (Global)) => { $request };
    ($request:expr, ($place:ident $field:ident)) => { $request.${concat(set_, $field)}($field) };
}

macro_rules! listing {
    ($client:ident, $project:ident, $filter:ident, $module:ident) => {
        items($client.list().set_project(&$project.id).set_or_clear_filter($filter).by_item())
    };
    ($client:ident, $project:ident, $filter:ident, $module:ident, $field:ident) => {{
        let unread = |place: String, reason: String| Err(ProviderError::unread(place)(ProviderError::sdk(PROVIDER, concat!("list ", stringify!($module)))(reason)));
        let answers = pages($client.aggregated_list().set_project(&$project.id).set_or_clear_filter($filter).by_page());
        let rows = answers.map_ok(move |page| {
            let places = page.items.into_iter().flat_map(move |(place, held)| {
                let warning = held.warning.filter(|warning| warning.code.as_ref().and_then(|code| code.name()) != Some("NO_RESULTS_ON_PAGE")).and_then(|warning| warning.message);
                held.$module.into_iter().map(Ok).chain(warning.map(|reason| unread(place, reason)))
            });
            stream::iter(places.chain(page.unreachables.into_iter().map(move |place| unread(place, "Google Cloud did not reach it".to_owned()))))
        });
        rows.try_flatten()
    }};
}

macro_rules! resource_identity {
    ($native:ident Writable $($field:ident)?) => {
        (
            $native.name.as_deref()$(.filter(|_| $native.$field.is_some()))?.or_else(|| $native.self_link.as_deref().map(resource_path)),
            Owner::among_or(&$native.labels, || Owner::named(NAME_PREFIX, $native.name.as_deref()?)),
        )
    };
    ($native:ident ReadOnly $($field:ident)?) => { ($native.self_link.as_deref().map(resource_path), described($native.description.as_deref())) };
}

macro_rules! implement_resources {
    ($($native:ident $ownership:ident $name:ident of $own:ident $collection:ident ($($place:ident $field:ident $(or $wider:ident)?)?)
        $(ready $($ready:ident)|+ $(, failed $failed:ident, leaving $leaving:ident)?)? {
        $($at:pat => $client:ident $module:ident $scope:tt ($($labels:ident on $labeled:ident)?) [$($call:ident $request:ident),*];)+
    })+) => {$(
        $(mutation!($client $module $scope insert InsertRequest, delete DeleteRequest $(, $call $request)*);)+

        #[async_trait]
        impl Native for model::$native {
            const COLLECTION: &'static str = stringify!($collection);
            const OWNERSHIP: Ownership = Ownership::$ownership;

            $(fn place<'place>(project: &'place Project, location: &'place resource::Location) -> Result<Location<&'place str>, ProviderError> {
                location.$field.as_deref().map_or_else(|| project.$field(), Ok).map(Location::$place)
            })?

            $(fn condition(&self) -> Condition {
                match self.status {
                    Some($(model::$name::Status::$ready)|+) => Condition::Ready,
                    $(Some(model::$name::Status::$failed) => Condition::Failed(concat!("Compute Engine failed to make this ", stringify!($name)).to_owned()),
                    Some(model::$name::Status::$leaving) => Condition::Leaving,)?
                    Some(_) | None => Condition::Pending,
                }
            })?

            fn observation<T>(&self, condition: Condition, observed: T) -> Result<Observation<T>, ProviderError> {
                let (id, owner) = resource_identity!(self $ownership $($field)?);
                let (name, location) = (self.name.as_deref(), located(resource::Location { $($field: last(self.$field.as_deref()), $($wider: last(self.$wider.as_deref()),)?)? .. }));
                let (name, (id, immutable)) = name.zip(id.zip(self.id)).ok_or_else(|| ProviderError::incomplete(PROVIDER, name.unwrap_or("a Compute Engine resource")))?;
                Ok(Observation { name: Some(name.to_owned()), location, ..Observation::new(id, immutable.to_string(), owner, condition, observed) })
            }

            fn list(project: &Project, filter: Option<String>) -> BoxStream<'_, Result<Self, ProviderError>> {
                let listed = async move {
                    let client = project.client.open(client::$own::builder()).await?;
                    Ok(listing!(client, project, filter, $collection $(, $field)?))
                };
                listed.try_flatten_stream().boxed()
            }

            async fn read(project: &Project, path: Path<'_>) -> Result<Option<Self>, ProviderError> {
                match path.place {
                    $($at => {
                        let call = project.client.open(client::$client::builder()).await?.get().set_project(&project.id).${concat(set_, $name)}(path.name);
                        optional(with_location!(call, $scope).send().await, concat!("call compute.", stringify!($module), ".get"))
                    })+
                    _ => path.misplaced(),
                }
            }

            async fn insert(self, project: &Project, path: Path<'_>) -> Result<Operation, ProviderError> {
                match path.place {
                    $($at => with_location!(model::$module::InsertRequest::new().set_body(self.set_name(path.name)), $scope).submit(project).await,)+
                    _ => path.misplaced(),
                }
            }

            async fn mark(self, project: &Project, path: Path<'_>, owner: Uuid) -> Result<Operation, ProviderError> {
                match (path.place, project, marks(owner)) {
                    $($(($at, project, own) => {
                        let body = model::$labels::new().set_or_clear_label_fingerprint(self.label_fingerprint).set_labels(self.labels.into_iter().chain(own));
                        with_location!(model::$module::SetLabelsRequest::new().${concat(set_, $labeled)}(path.name).set_body(body), $scope).submit(project).await
                    })?)+
                    _ => Err(PROVIDER.unmarkable(path.name)),
                }
            }

            async fn delete(project: &Project, path: Path<'_>) -> Result<Operation, ProviderError> {
                match path.place {
                    $($at => with_location!(model::$module::DeleteRequest::new().${concat(set_, $name)}(path.name), $scope).submit(project).await,)+
                    _ => path.misplaced(),
                }
            }
        }
    )+};
}

implement_resources! {
    Address Writable address of Addresses addresses (Region region) ready Reserved | InUse {
        Location::Global => GlobalAddresses global_addresses (Global) (GlobalSetLabelsRequest on resource) [set_labels SetLabelsRequest];
        Location::Region(region) => Addresses addresses (Region region) (RegionSetLabelsRequest on resource) [set_labels SetLabelsRequest];
    }
    Disk Writable disk of Disks disks (Zone zone or region) ready Ready, failed Failed, leaving Deleting {
        Location::Region(region) => RegionDisks region_disks (Region region) (RegionSetLabelsRequest on resource) [resize ResizeRequest, set_labels SetLabelsRequest];
        Location::Zone(zone) => Disks disks (Zone zone) (ZoneSetLabelsRequest on resource) [resize ResizeRequest, set_labels SetLabelsRequest];
    }
    Firewall ReadOnly firewall of Firewalls firewalls () { Location::Global => Firewalls firewalls (Global) () [update UpdateRequest]; }
    Image Writable image of Images images () ready Ready, failed Failed, leaving Deleting {
        Location::Global => Images images (Global) (GlobalSetLabelsRequest on resource) [set_labels SetLabelsRequest];
    }
    Instance Writable instance of Instances instances (Zone zone) {
        Location::Zone(zone) => Instances instances (Zone zone) (InstancesSetLabelsRequest on instance) [
            add_access_config AddAccessConfigRequest, attach_disk AttachDiskRequest, delete_access_config DeleteAccessConfigRequest, detach_disk DetachDiskRequest, resume ResumeRequest,
            set_disk_auto_delete SetDiskAutoDeleteRequest, set_labels SetLabelsRequest, set_machine_type SetMachineTypeRequest, set_metadata SetMetadataRequest,
            set_tags SetTagsRequest, start StartRequest, stop StopRequest, update UpdateRequest, update_network_interface UpdateNetworkInterfaceRequest
        ];
    }
    Network ReadOnly network of Networks networks () { Location::Global => Networks networks (Global) () [add_peering AddPeeringRequest, patch PatchRequest, remove_peering RemovePeeringRequest]; }
    Route ReadOnly route of Routes routes () { Location::Global => Routes routes (Global) () []; }
    Router ReadOnly router of Routers routers (Region region) { Location::Region(region) => Routers routers (Region region) () [patch PatchRequest]; }
    Snapshot Writable snapshot of Snapshots snapshots () ready Ready, failed Failed, leaving Deleting {
        Location::Global => Snapshots snapshots (Global) (GlobalSetLabelsRequest on resource) [set_labels SetLabelsRequest];
    }
    Subnetwork ReadOnly subnetwork of Subnetworks subnetworks (Region region) { Location::Region(region) => Subnetworks subnetworks (Region region) () [patch PatchRequest]; }
}

// --- [RESOURCES]

pub fn resource_path(link: &str) -> &str {
    ["https://compute.googleapis.com/compute/v1/", "https://www.googleapis.com/compute/v1/"].into_iter().find_map(|prefix| link.strip_prefix(prefix)).unwrap_or(link)
}

pub async fn identified<N: Native>(project: &Project, path: Path<'_>) -> Result<Option<Observation<N>>, ProviderError> {
    N::read(project, path).await?.map(|native| native.observation(Condition::Ready, ()).map(|found| found.map(|()| native))).transpose()
}

pub fn marks(owner: Uuid) -> [(String, String); 1] { [(Owner::KEY.to_owned(), owner.to_string())] }
pub fn last(link: Option<&str>) -> Option<String> { link?.rsplit('/').next().filter(|name| !name.is_empty()).map(str::to_owned) }

pub(super) async fn operation(client: &Client, project: String, location: Location, name: &str) -> Result<Result<model::Operation, Error>, ProviderError> {
    Ok(match location {
        Location::Global => client.open(client::GlobalOperations::builder()).await?.get().set_project(project).set_operation(name).send().await,
        Location::Region(region) => client.open(client::RegionOperations::builder()).await?.get().set_project(project).set_region(region).set_operation(name).send().await,
        Location::Zone(zone) => client.open(client::ZoneOperations::builder()).await?.get().set_project(project).set_zone(zone).set_operation(name).send().await,
    })
}

fn described(description: Option<&str>) -> Option<Owner> { description?.parse().ok().map(Owner::Request) }
