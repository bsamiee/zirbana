use core::error;
use std::error::Report;

use async_trait::async_trait;
use futures::stream::BoxStream;
use futures::{StreamExt, TryFutureExt, TryStreamExt, stream};
use google_cloud_compute_v1::model::operation::Status;
use google_cloud_compute_v1::{client, model};
use google_cloud_gax::options::RequestOptionsBuilder;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::errors::{ProviderError, Refusal, present};
use crate::google::{self, Client, Project, Service, items, optional, write_error};
use crate::kind::{Kind, Natives};
use crate::provider::{Operation, Progress, Provider, Submission, uncontended};
use crate::resource::{self, Lookup, Observation, Owner};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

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

#[async_trait]
pub trait Mutation: Sized + Send {
    async fn submit(self, project: &Project) -> Result<Operation, ProviderError>;
}

#[async_trait]
pub trait Native: Sized + Send + 'static {
    const COLLECTION: &'static str;

    fn place<'place>(_: &'place Project, _: &'place resource::Location) -> Result<Location<&'place str>, ProviderError> { Ok(Location::Global) }

    fn path<'path>(project: &'path Project, location: &'path resource::Location, id: &'path str) -> Result<Path<'path>, ProviderError> {
        let is_own = |held: &str, collection: &str| held == project.id && collection == Self::COLLECTION;
        match *resource_path(id).split('/').collect::<Vec<_>>() {
            [name] => Ok(Path { place: Self::place(project, location)?, name }),
            ["projects", held, "global", collection, name] if is_own(held, collection) => Ok(Path { place: Location::Global, name }),
            ["projects", held, "regions", region, collection, name] if is_own(held, collection) => Ok(Path { place: Location::Region(region), name }),
            ["projects", held, "zones", zone, collection, name] if is_own(held, collection) => Ok(Path { place: Location::Zone(zone), name }),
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

#[async_trait]
trait Collection<N: Send + 'static> {
    async fn read(project: &Project, path: Path<'_>) -> Result<Option<N>, ProviderError>;

    async fn insert(native: N, project: &Project, path: Path<'_>) -> Result<Operation, ProviderError>;

    async fn mark(_: N, _: &Project, path: Path<'_>, _: Uuid) -> Result<Operation, ProviderError> { Err(PROVIDER.unmarkable(path.name)) }

    async fn delete(project: &Project, path: Path<'_>) -> Result<Operation, ProviderError>;
}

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
        let (path, native) = current::<N, _>(self, found).await?;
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

// --- [CALLS]

macro_rules! mutation {
    ($client:ident $module:ident ($place:ident $($field:ident)?) $call:ident $request:ident) => {
        #[async_trait]
        impl Mutation for model::$module::$request {
            async fn submit(self, project: &Project) -> Result<Operation, ProviderError> {
                let location = Location::$place$((self.$field.clone()))?;
                let (client, request) = (project.client.open(client::$client::builder()).await?, self.set_project(&project.id));
                let send = async || {
                    let sent = client.$call().with_request(request.clone()).with_idempotency(false).send().await;
                    sent.map_err(write_error(concat!("call compute.", stringify!($module), ".", stringify!($call))))
                };
                let started = uncontended(is_unready, send).await?;
                google::submitted(&project.id, &Service::Compute(location), started.name)
            }
        }
    };
}

macro_rules! listing {
    ($client:ident, $project:ident, $filter:ident, $module:ident) => {
        items($client.list().set_project(&$project.id).set_or_clear_filter($filter).by_item()).map_err(ProviderError::sdk(PROVIDER, concat!("call compute.", stringify!($module), ".list")))
    };
    ($client:ident, $project:ident, $filter:ident, $module:ident, $field:ident) => {{
        let unlisted = |reason: Box<dyn error::Error + Send + Sync>| ProviderError::sdk(PROVIDER, concat!("call compute.", stringify!($module), ".aggregated_list"))(reason);
        let pages = items($client.aggregated_list().set_project(&$project.id).set_or_clear_filter($filter).by_item());
        let rows = pages.map(move |page| match page {
            Ok((place, held)) => {
                let warning = held.warning.filter(|warning| warning.code.as_ref().and_then(|code| code.name()) != Some("NO_RESULTS_ON_PAGE")).and_then(|warning| warning.message);
                Ok(stream::iter(held.$module.into_iter().map(Ok).chain(warning.map(|reason| Err(ProviderError::unread(place)(unlisted(reason.into())))))))
            }
            Err(error) => Err(unlisted(error.into())),
        });
        rows.try_flatten()
    }};
}

macro_rules! placed {
    ($request:expr, $path:ident, (Global)) => { $request };
    ($request:expr, $path:ident, ($place:ident $field:ident)) => { $request.${concat(set_, $field)}($path.place.name()) };
}

macro_rules! collections {
    ($($client:ident $module:ident $native:ident $name:ident $place:tt ($($labels:ident on $labeled:ident)?) { $($call:ident $request:ident),* })+) => {$(
        $(mutation!($client $module $place $call $request);)*
        mutation!($client $module $place insert InsertRequest);
        mutation!($client $module $place delete DeleteRequest);

        #[async_trait]
        impl Collection<model::$native> for client::$client {
            async fn read(project: &Project, path: Path<'_>) -> Result<Option<model::$native>, ProviderError> {
                let call = project.client.open(client::$client::builder()).await?.get().set_project(&project.id).${concat(set_, $name)}(path.name);
                optional(placed!(call, path, $place).send().await, concat!("call compute.", stringify!($module), ".get"))
            }

            async fn insert(native: model::$native, project: &Project, path: Path<'_>) -> Result<Operation, ProviderError> {
                placed!(model::$module::InsertRequest::new().set_body(native.set_name(path.name)), path, $place).submit(project).await
            }

            $(async fn mark(native: model::$native, project: &Project, path: Path<'_>, owner: Uuid) -> Result<Operation, ProviderError> {
                let body = model::$labels::new().set_or_clear_label_fingerprint(native.label_fingerprint).set_labels(native.labels.into_iter().chain(marks(owner)));
                placed!(model::$module::SetLabelsRequest::new().${concat(set_, $labeled)}(path.name).set_body(body), path, $place).submit(project).await
            })?

            async fn delete(project: &Project, path: Path<'_>) -> Result<Operation, ProviderError> {
                placed!(model::$module::DeleteRequest::new().${concat(set_, $name)}(path.name), path, $place).submit(project).await
            }
        }
    )+};
}

macro_rules! served {
    ($path:ident, $own:ident $(or $place:pat => $other:ident)?, $call:ident $arguments:tt) => {
        match $path.place {
            $($place => <client::$other as Collection<Self>>::$call $arguments.await,)?
            _ => <client::$own as Collection<Self>>::$call $arguments.await,
        }
    };
}

macro_rules! identity {
    ($native:ident labels $($field:ident)?) => {
        (
            $native.name.as_deref()$(.filter(|_| $native.$field.is_some()))?.or_else(|| $native.self_link.as_deref().map(resource_path)),
            Owner::among($native.labels.iter().map(|(key, value)| (key.as_str(), value.as_str()))),
        )
    };
    ($native:ident description $($field:ident)?) => { ($native.self_link.as_deref().map(resource_path), described($native.description.as_deref())) };
}

macro_rules! resources {
    ($($native:ident $mark:ident $module:ident ($($place:ident $field:ident)?) $own:ident $(or $elsewhere:pat => $other:ident)?;)+) => {$(
        #[async_trait]
        impl Native for model::$native {
            const COLLECTION: &'static str = stringify!($module);

            $(fn place<'place>(project: &'place Project, location: &'place resource::Location) -> Result<Location<&'place str>, ProviderError> {
                ${concat($field, _of)}(project, location).map(Location::$place)
            })?

            fn observation<T>(&self, ready: bool, observed: T) -> Result<Observation<T>, ProviderError> {
                let (id, owner) = identity!(self $mark $($field)?);
                let location = resource::Location { $($field: last(self.$field.as_deref()),)? ..resource::Location::default() };
                observation(self.name.as_deref(), (id, self.id), location, owner, ready, observed)
            }

            fn list(project: &Project, filter: Option<String>) -> BoxStream<'_, Result<Self, ProviderError>> {
                let listed = async move {
                    let client = project.client.open(client::$own::builder()).await?;
                    Ok(listing!(client, project, filter, $module $(, $field)?))
                };
                listed.try_flatten_stream().boxed()
            }

            async fn read(project: &Project, path: Path<'_>) -> Result<Option<Self>, ProviderError> { served!(path, $own $(or $elsewhere => $other)?, read(project, path)) }

            async fn insert(self, project: &Project, path: Path<'_>) -> Result<Operation, ProviderError> { served!(path, $own $(or $elsewhere => $other)?, insert(self, project, path)) }

            async fn mark(self, project: &Project, path: Path<'_>, owner: Uuid) -> Result<Operation, ProviderError> {
                served!(path, $own $(or $elsewhere => $other)?, mark(self, project, path, owner))
            }

            async fn delete(project: &Project, path: Path<'_>) -> Result<Operation, ProviderError> { served!(path, $own $(or $elsewhere => $other)?, delete(project, path)) }
        }
    )+};
}

collections! {
    Addresses addresses Address address (Region region) (RegionSetLabelsRequest on resource) { set_labels SetLabelsRequest }
    Disks disks Disk disk (Zone zone) (ZoneSetLabelsRequest on resource) { resize ResizeRequest, set_labels SetLabelsRequest }
    Firewalls firewalls Firewall firewall (Global) () { update UpdateRequest }
    GlobalAddresses global_addresses Address address (Global) (GlobalSetLabelsRequest on resource) { set_labels SetLabelsRequest }
    Images images Image image (Global) (GlobalSetLabelsRequest on resource) { set_labels SetLabelsRequest }
    Instances instances Instance instance (Zone zone) (InstancesSetLabelsRequest on instance) {
        add_access_config AddAccessConfigRequest, attach_disk AttachDiskRequest, delete_access_config DeleteAccessConfigRequest, detach_disk DetachDiskRequest, resume ResumeRequest,
        set_disk_auto_delete SetDiskAutoDeleteRequest, set_labels SetLabelsRequest, set_machine_type SetMachineTypeRequest, set_tags SetTagsRequest, start StartRequest, stop StopRequest,
        update UpdateRequest, update_network_interface UpdateNetworkInterfaceRequest
    }
    Networks networks Network network (Global) () { add_peering AddPeeringRequest, remove_peering RemovePeeringRequest }
    RegionDisks region_disks Disk disk (Region region) (RegionSetLabelsRequest on resource) { resize ResizeRequest, set_labels SetLabelsRequest }
    Routers routers Router router (Region region) () { patch PatchRequest }
    Routes routes Route route (Global) () {}
    Snapshots snapshots Snapshot snapshot (Global) (GlobalSetLabelsRequest on resource) { set_labels SetLabelsRequest }
    Subnetworks subnetworks Subnetwork subnetwork (Region region) () {}
}

resources! {
    Address labels addresses (Region region) Addresses or Location::Global => GlobalAddresses;
    Disk labels disks (Zone zone) Disks or Location::Region(_) => RegionDisks;
    Firewall description firewalls () Firewalls;
    Image labels images () Images;
    Instance labels instances (Zone zone) Instances;
    Network description networks () Networks;
    Route description routes () Routes;
    Router description routers (Region region) Routers;
    Snapshot labels snapshots () Snapshots;
    Subnetwork description subnetworks (Region region) Subnetworks;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_unready(error: &ProviderError) -> bool {
    let is_told = |reason: &str| Report::new(error).to_string().contains(reason);
    error.status() == Some(StatusCode::BAD_REQUEST) && ["There is a peering operation in progress", "is not ready"].into_iter().any(is_told)
}

pub(crate) async fn progress(client: &Client, project: &str, location: Location, name: &str) -> Result<Progress, ProviderError> {
    macro_rules! read {
        ($client:ident $(, $set:ident $place:ident)?) => { client.open(client::$client::builder()).await?.get()$(.$set($place))?.set_project(project).set_operation(name).send().await };
    }
    let found = match location {
        Location::Zone(zone) => read!(ZoneOperations, set_zone zone),
        Location::Region(region) => read!(RegionOperations, set_region region),
        Location::Global => read!(GlobalOperations),
    };
    match optional(found, "read the Compute Engine operation")?.map(model::Operation::to_result) {
        None => Ok(Progress::Expired),
        Some(Err(failure)) => Ok(Progress::Failed { reason: failure.to_string() }),
        Some(Ok(model::Operation { status: Some(Status::Done), .. })) => Ok(Progress::Finished),
        Some(Ok(model::Operation { status: Some(Status::Pending | Status::Running), .. })) => Ok(Progress::Pending { after: None }),
        Some(Ok(answer)) => Err(ProviderError::sdk(PROVIDER, "read the Compute Engine operation")(format!("the status of {name} is {:?}", answer.status))),
    }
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

pub async fn current<'found, T: Native, Held>(project: &'found Project, found: &'found Observation<Held>) -> Result<(Path<'found>, T), ProviderError>
where Held: Sync {
    let id = &found.identity.id;
    let path = T::at(project, found)?;
    let native = T::read(project, path).await?.ok_or_else(|| PROVIDER.refuse(id, Refusal::Absent))?;
    (native.observation(true, ())?.identity == found.identity).then_some((path, native)).ok_or_else(|| PROVIDER.refuse(id, Refusal::Replaced))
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
