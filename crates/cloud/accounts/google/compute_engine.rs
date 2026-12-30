use std::error::Report;

use async_trait::async_trait;
use futures::{StreamExt, TryFutureExt, TryStreamExt, stream, stream::BoxStream};
use google_cloud_compute_v1::{client, model};
use google_cloud_gax::error::Error;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::mutations::{Mutation, mutations};
use super::{Client, PROVIDER, Project, Service, items, optional, reasons};
use crate::errors::{ProviderError, present};
use crate::natives::{Kind, Natives};
use crate::operations::Operation;
use crate::orders::Submission;
use crate::resource::{self, Lookup, Observation, Owner};

// --- [VALUES] --------------------------------------------------------------------------

pub const NAME_PREFIX: &str = "resource";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Location<Place = String> {
    Global,
    Region(Place),
    Zone(Place),
}

impl<'place> Location<&'place str> {
    #[must_use]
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

#[async_trait]
pub trait Native: Sized + Send + 'static {
    const COLLECTION: &'static str;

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

    fn observation<T>(&self, ready: bool, observed: T) -> Result<Observation<T>, ProviderError>;

    fn list(project: &Project, filter: Option<String>) -> BoxStream<'_, Result<Self, ProviderError>>;

    async fn read(project: &Project, path: Path<'_>) -> Result<Option<Self>, ProviderError>;

    async fn insert(self, project: &Project, path: Path<'_>) -> Result<Operation, ProviderError>;

    async fn mark(self, project: &Project, path: Path<'_>, owner: Uuid) -> Result<Operation, ProviderError>;

    async fn delete(project: &Project, path: Path<'_>) -> Result<Operation, ProviderError>;
}

macro_rules! mutation {
    ($client:ident $module:ident ($place:ident $($field:ident)?) $($call:ident $request:ident),+) => {
        mutations!(|self, project| self.set_project(&project.id), client::$client, concat!("compute.", stringify!($module)), Service::Compute(Location::$place$((self.$field.clone()))?), is_unready,
            $($call model::$module::$request),+);
    };
}

macro_rules! with_location {
    ($request:expr, (Global)) => { $request };
    ($request:expr, ($place:ident $field:ident)) => { $request.${concat(set_, $field)}($field) };
}

macro_rules! listing {
    ($client:ident, $project:ident, $filter:ident, $module:ident) => {
        items($client.list().set_project(&$project.id).set_or_clear_filter($filter).by_item()).map_err(ProviderError::sdk(PROVIDER, concat!("call compute.", stringify!($module), ".list")))
    };
    ($client:ident, $project:ident, $filter:ident, $module:ident, $field:ident) => {{
        const CALL: &str = concat!("call compute.", stringify!($module), ".aggregated_list");
        let pages = items($client.aggregated_list().set_project(&$project.id).set_or_clear_filter($filter).by_item()).map_err(ProviderError::sdk(PROVIDER, CALL));
        let rows = pages.map_ok(|(place, held)| {
            let warning = held.warning.filter(|warning| warning.code.as_ref().and_then(|code| code.name()) != Some("NO_RESULTS_ON_PAGE")).and_then(|warning| warning.message);
            let unread = warning.map(|reason| Err(ProviderError::unread(place)(ProviderError::sdk(PROVIDER, CALL)(reason))));
            stream::iter(held.$module.into_iter().map(Ok).chain(unread))
        });
        rows.try_flatten()
    }};
}

macro_rules! resource_identity {
    ($native:ident name $($field:ident)?) => {
        $native.name.as_deref()$(.filter(|_| $native.$field.is_some()))?.or_else(|| $native.self_link.as_deref().map(resource_path))
    };
    ($native:ident labels $($field:ident)?) => { (resource_identity!($native name $($field)?), Owner::among(&$native.labels)) };
    ($native:ident labels_after_insert $($field:ident)?) => {
        (resource_identity!($native name $($field)?), Owner::among_or(&$native.labels, || Owner::named(NAME_PREFIX, $native.name.as_deref()?)))
    };
    ($native:ident description $($field:ident)?) => { ($native.self_link.as_deref().map(resource_path), described($native.description.as_deref())) };
}

macro_rules! implement_resources {
    ($($native:ident $mark:ident $name:ident of $own:ident $collection:ident ($($place:ident $field:ident)?) {
        $($at:pat => $client:ident $module:ident $scope:tt ($($labels:ident on $labeled:ident)?) [$($call:ident $request:ident),*];)+
    })+) => {$(
        $(mutation!($client $module $scope insert InsertRequest, delete DeleteRequest $(, $call $request)*);)+

        #[async_trait]
        impl Native for model::$native {
            const COLLECTION: &'static str = stringify!($collection);

            $(fn place<'place>(project: &'place Project, location: &'place resource::Location) -> Result<Location<&'place str>, ProviderError> {
                ${concat($field, _of)}(project, location).map(Location::$place)
            })?

            fn observation<T>(&self, ready: bool, observed: T) -> Result<Observation<T>, ProviderError> {
                let (id, owner) = resource_identity!(self $mark $($field)?);
                let location = resource::Location { $($field: last(self.$field.as_deref()),)? ..resource::Location::default() };
                observation(self.name.as_deref(), (id, self.id), location, owner, ready, observed)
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
    Address labels_after_insert address of Addresses addresses (Region region) {
        Location::Global => GlobalAddresses global_addresses (Global) (GlobalSetLabelsRequest on resource) [set_labels SetLabelsRequest];
        Location::Region(region) => Addresses addresses (Region region) (RegionSetLabelsRequest on resource) [set_labels SetLabelsRequest];
    }
    Disk labels disk of Disks disks (Zone zone) {
        Location::Region(region) => RegionDisks region_disks (Region region) (RegionSetLabelsRequest on resource) [resize ResizeRequest, set_labels SetLabelsRequest];
        Location::Zone(zone) => Disks disks (Zone zone) (ZoneSetLabelsRequest on resource) [resize ResizeRequest, set_labels SetLabelsRequest];
    }
    Firewall description firewall of Firewalls firewalls () { Location::Global => Firewalls firewalls (Global) () [update UpdateRequest]; }
    Image labels image of Images images () { Location::Global => Images images (Global) (GlobalSetLabelsRequest on resource) [set_labels SetLabelsRequest]; }
    Instance labels instance of Instances instances (Zone zone) {
        Location::Zone(zone) => Instances instances (Zone zone) (InstancesSetLabelsRequest on instance) [
            add_access_config AddAccessConfigRequest, attach_disk AttachDiskRequest, delete_access_config DeleteAccessConfigRequest, detach_disk DetachDiskRequest, resume ResumeRequest,
            set_disk_auto_delete SetDiskAutoDeleteRequest, set_labels SetLabelsRequest, set_machine_type SetMachineTypeRequest, set_metadata SetMetadataRequest,
            set_tags SetTagsRequest, start StartRequest, stop StopRequest, update UpdateRequest, update_network_interface UpdateNetworkInterfaceRequest
        ];
    }
    Network description network of Networks networks () { Location::Global => Networks networks (Global) () [add_peering AddPeeringRequest, patch PatchRequest, remove_peering RemovePeeringRequest]; }
    Route description route of Routes routes () { Location::Global => Routes routes (Global) () []; }
    Router description router of Routers routers (Region region) { Location::Region(region) => Routers routers (Region region) () [patch PatchRequest]; }
    Snapshot labels snapshot of Snapshots snapshots () { Location::Global => Snapshots snapshots (Global) (GlobalSetLabelsRequest on resource) [set_labels SetLabelsRequest]; }
    Subnetwork description subnetwork of Subnetworks subnetworks (Region region) { Location::Region(region) => Subnetworks subnetworks (Region region) () [patch PatchRequest]; }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PROJECTS]

#[async_trait]
impl<N: Native> Natives<N> for Project {
    type Endpoint = &'static str;

    fn rows(&self, _: &'static str, _: Option<Lookup<'_>>) -> BoxStream<'_, Result<N, ProviderError>> { N::list(self, None) }

    async fn fetch(&self, _: &'static str, id: &str) -> Result<Option<N>, ProviderError> {
        match N::path(self, &self.location, id) {
            Ok(path) => N::read(self, path).await,
            Err(_) if !id.contains('/') => PROVIDER.unique(id, N::list(self, Some(format!("name = {id:?}"))).try_collect::<Vec<_>>().await?),
            Err(error) => Err(error),
        }
    }

    fn id(&self, prefix: &'static str, owner: Uuid) -> Result<Option<String>, ProviderError> { Ok(Some(Owner::name(prefix, owner))) }

    async fn tag<T: Sync>(&self, _: &'static str, found: &Observation<T>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let path = N::at(self, found)?;
        let native = found.confirm(PROVIDER, identified::<N>(self, path).await?)?.observed;
        native.mark(self, path, owner).await.map(Some)
    }

    async fn erase<T: Sync>(&self, _: &'static str, found: &Observation<T>, _: Uuid) -> Result<Option<Operation>, ProviderError> { present(N::delete(self, N::at(self, found)?).await) }
}

impl Project {
    pub async fn insert<T: Kind<Self>, N: Native>(&self, request: &T::Request<'_>, owner: Uuid, body: N) -> Result<Submission, ProviderError>
    where Self: Natives<T::Native> {
        let id = T::id(self, request, owner)?.ok_or_else(|| PROVIDER.uncreatable(owner))?;
        let operation = body.insert(self, N::path(self, &self.location, &id)?).await?;
        Ok(Submission::new(id, operation))
    }
}

// --- [RESOURCES]

fn is_unready(error: &ProviderError) -> bool {
    let is_peering = || Report::new(error).to_string().contains("There is a peering operation in progress");
    error.status() == Some(StatusCode::BAD_REQUEST) && (reasons(error).any(|reason| reason == "resourceNotReady") || is_peering())
}

pub(super) async fn operation(client: &Client, project: String, location: Location, name: &str) -> Result<Result<model::Operation, Error>, ProviderError> {
    Ok(match location {
        Location::Global => client.open(client::GlobalOperations::builder()).await?.get().set_project(project).set_operation(name).send().await,
        Location::Region(region) => client.open(client::RegionOperations::builder()).await?.get().set_project(project).set_region(region).set_operation(name).send().await,
        Location::Zone(zone) => client.open(client::ZoneOperations::builder()).await?.get().set_project(project).set_zone(zone).set_operation(name).send().await,
    })
}

#[must_use]
pub fn resource_path(link: &str) -> &str {
    ["https://compute.googleapis.com/compute/v1/", "https://www.googleapis.com/compute/v1/"].into_iter().find_map(|prefix| link.strip_prefix(prefix)).unwrap_or(link)
}

fn observation<T>(name: Option<&str>, identity: (Option<&str>, Option<u64>), location: resource::Location, owner: Option<Owner>, ready: bool, observed: T) -> Result<Observation<T>, ProviderError> {
    let (name, (id, immutable)) = name.zip(identity.0.zip(identity.1)).ok_or_else(|| ProviderError::incomplete(PROVIDER, name.unwrap_or("a Compute Engine resource")))?;
    let location = resource::Location { region: location.region(PROVIDER).map(str::to_owned), ..location };
    Ok(Observation { name: Some(name.to_owned()), location, ..Observation::new(id, immutable.to_string(), owner, ready, observed) })
}

pub async fn identified<N: Native>(project: &Project, path: Path<'_>) -> Result<Option<Observation<N>>, ProviderError> {
    N::read(project, path).await?.map(|native| native.observation(true, ()).map(|found| found.map(|()| native))).transpose()
}

pub async fn current<'found, N: Native, T: Sync>(project: &'found Project, found: &'found Observation<T>) -> Result<(Path<'found>, N), ProviderError> {
    let path = N::at(project, found)?;
    Ok((path, found.confirm(PROVIDER, identified(project, path).await?)?.observed))
}

#[must_use]
pub fn marks(owner: Uuid) -> [(String, String); 1] { [(Owner::KEY.to_owned(), owner.to_string())] }

#[must_use]
pub fn described(description: Option<&str>) -> Option<Owner> { description?.parse().ok().map(Owner::Request) }

pub fn zone_of<'place>(project: &'place Project, location: &'place resource::Location) -> Result<&'place str, ProviderError> {
    location.zone.as_deref().or(project.location.zone.as_deref()).ok_or_else(|| PROVIDER.refuse(&project.id, "the resource needs a zone"))
}

pub fn region_of<'place>(project: &'place Project, location: &'place resource::Location) -> Result<&'place str, ProviderError> {
    location.region(PROVIDER).or_else(|| project.location.region(PROVIDER)).ok_or_else(|| PROVIDER.refuse(&project.id, "the resource needs a region"))
}

#[must_use]
pub fn last(link: Option<&str>) -> Option<String> { link?.rsplit('/').next().filter(|name| !name.is_empty()).map(str::to_owned) }
