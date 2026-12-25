use core::error;

use async_trait::async_trait;
use futures::stream::BoxStream;
use futures::{StreamExt, TryFutureExt, TryStreamExt, stream};
use google_cloud_compute_v1::model::operation::Status;
use google_cloud_compute_v1::{client, model};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::errors::{ProviderError, Refusal};
use crate::google::{self, Client, Project, Service, items, optional, write_error};
use crate::kind::Natives;
use crate::provider::{Operation, Progress, Provider, Submission};
use crate::resource::{self, Lookup, Observation, Owner};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Location {
    Global,
    Region(String),
    Zone(String),
}

#[derive(Debug, Clone, Copy)]
pub struct Path<'path> {
    pub place: &'path str,
    pub name: &'path str,
}

#[async_trait]
pub trait Mutation: Sized + Send {
    async fn submit(self, project: &Project) -> Result<Operation, ProviderError>;
}

#[async_trait]
pub trait Native: Sized + Send + 'static {
    const COLLECTION: &'static str;

    fn place<'place>(_: &'place Project, _: &'place resource::Location) -> Result<&'place str, ProviderError> { Ok("") }

    fn path<'path>(project: &'path Project, location: &'path resource::Location, id: &'path str) -> Result<Path<'path>, ProviderError> {
        let is_own = |held: &str, collection: &str| held == project.id && collection == Self::COLLECTION;
        match *resource_path(id).split('/').collect::<Vec<_>>() {
            [name] => Ok(Path { place: Self::place(project, location)?, name }),
            ["projects", held, "global", collection, name] if is_own(held, collection) => Ok(Path { place: "", name }),
            ["projects", held, "regions" | "zones", place, collection, name] if is_own(held, collection) => Ok(Path { place, name }),
            _ => Err(PROVIDER.refuse(id, "it is in another project or of another kind")),
        }
    }

    fn at<'found, T>(project: &'found Project, found: &'found Observation<T>) -> Result<Path<'found>, ProviderError> { Self::path(project, &found.location, &found.identity.id) }

    fn observation<T>(&self, ready: bool, observed: T) -> Result<Observation<T>, ProviderError>;

    fn list(project: &Project, filter: Option<String>) -> BoxStream<'_, Result<Self, ProviderError>>;

    async fn read(project: &Project, path: Path<'_>) -> Result<Option<Self>, ProviderError>;

    fn insert(self, path: Path<'_>) -> impl Mutation;

    fn mark(self, path: Path<'_>, owner: Uuid) -> Result<impl Mutation, ProviderError>;

    fn delete(path: Path<'_>) -> impl Mutation;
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
        native.mark(path, owner)?.submit(self).await.map(Some)
    }

    async fn erase<T: Sync>(&self, _: &'static str, found: &Observation<T>, _: Uuid) -> Result<Option<Operation>, ProviderError> { N::delete(N::at(self, found)?).submit(self).await.map(Some) }
}

impl Project {
    pub async fn insert<N: Native>(&self, id: String, body: N) -> Result<Submission, ProviderError> {
        let operation = body.insert(N::path(self, &self.location, &id)?).submit(self).await?;
        Ok(Submission::new(id, operation))
    }
}

// --- [CALLS] ---------------------------------------------------------------------------

macro_rules! mutation {
    ($client:ident $module:ident ($place:ident $($field:ident)?) $call:ident $request:ident $($anonymous:ident)?) => {
        #[async_trait]
        impl Mutation for model::$module::$request {
            async fn submit(self, project: &Project) -> Result<Operation, ProviderError> {
                let location = Location::$place$((self.$field.clone()))?;
                let call = project.client.open(client::$client::builder()).await?.$call().with_request(identified!(self $($anonymous)?).set_project(&project.id));
                submitted(&project.id, &location, call.send().await.map_err(write_error(concat!("call compute.", stringify!($module), ".", stringify!($call))))?)
            }
        }
    };
}

macro_rules! identified {
    ($request:ident) => {
        $request.set_request_id(Uuid::new_v4())
    };
    ($request:ident anonymous) => {
        $request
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

macro_rules! owned {
    ($module:ident $name:ident [$($field:ident)?] $labels:ident on $labeled:ident) => {
        fn observation<T>(&self, ready: bool, observed: T) -> Result<Observation<T>, ProviderError> {
            let owner = Owner::among(self.labels.iter().map(|(key, value)| (key.as_str(), value.as_str())));
            observation(self.name.as_deref(), (self.name.as_deref(), self.id), location!(self $($field)?), owner, ready, observed)
        }

        fn mark(self, path: Path<'_>, owner: Uuid) -> Result<impl Mutation, ProviderError> {
            let body = model::$labels::new().set_or_clear_label_fingerprint(self.label_fingerprint).set_labels(self.labels.into_iter().chain(marks(owner)));
            Ok(model::$module::SetLabelsRequest::new().${concat(set_, $labeled)}(path.name).set_body(body)$(.${concat(set_, $field)}(path.place))?)
        }
    };
    ($module:ident $name:ident [$($field:ident)?]) => {
        fn observation<T>(&self, ready: bool, observed: T) -> Result<Observation<T>, ProviderError> {
            observation(self.name.as_deref(), (self.self_link.as_deref().map(resource_path), self.id), location!(self $($field)?), described(self.description.as_deref()), ready, observed)
        }

        fn mark(self, path: Path<'_>, _: Uuid) -> Result<impl Mutation, ProviderError> { Err::<model::$module::InsertRequest, _>(PROVIDER.unmarkable(path.name)) }
    };
}

macro_rules! location {
    ($native:ident $($field:ident)?) => { resource::Location { $($field: last($native.$field.as_deref()),)? ..resource::Location::default() } };
}

macro_rules! resources {
    ($($client:ident $module:ident $native:ident $name:ident $place:tt [$($field:ident)?] ($($labels:ident on $labeled:ident)?) { $($call:ident $request:ident $($anonymous:ident)?),* })+) => {$(
        $(mutation!($client $module $place $call $request $($anonymous)?);)*
        mutation!($client $module $place insert InsertRequest);
        mutation!($client $module $place delete DeleteRequest);

        #[async_trait]
        impl Native for model::$native {
            const COLLECTION: &'static str = stringify!($module);

            owned!($module $name [$($field)?] $($labels on $labeled)?);

            $(fn place<'place>(project: &'place Project, location: &'place resource::Location) -> Result<&'place str, ProviderError> { ${concat($field, _of)}(project, location) })?

            fn list(project: &Project, filter: Option<String>) -> BoxStream<'_, Result<Self, ProviderError>> {
                let listed = async move {
                    let client = project.client.open(client::$client::builder()).await?;
                    Ok(listing!(client, project, filter, $module $(, $field)?))
                };
                listed.try_flatten_stream().boxed()
            }

            async fn read(project: &Project, path: Path<'_>) -> Result<Option<Self>, ProviderError> {
                let call = project.client.open(client::$client::builder()).await?.get().set_project(&project.id).${concat(set_, $name)}(path.name);
                optional(call$(.${concat(set_, $field)}(path.place))?.send().await, concat!("call compute.", stringify!($module), ".get"))
            }

            fn insert(self, path: Path<'_>) -> impl Mutation { model::$module::InsertRequest::new().set_body(self.set_name(path.name))$(.${concat(set_, $field)}(path.place))? }

            fn delete(path: Path<'_>) -> impl Mutation { model::$module::DeleteRequest::new().${concat(set_, $name)}(path.name)$(.${concat(set_, $field)}(path.place))? }
        }
    )+};
}

resources! {
    Addresses addresses Address address (Region region) [region] (RegionSetLabelsRequest on resource) { set_labels SetLabelsRequest }
    Disks disks Disk disk (Zone zone) [zone] (ZoneSetLabelsRequest on resource) { resize ResizeRequest, set_labels SetLabelsRequest }
    Firewalls firewalls Firewall firewall (Global) [] () { update UpdateRequest }
    Images images Image image (Global) [] (GlobalSetLabelsRequest on resource) { set_labels SetLabelsRequest anonymous }
    Instances instances Instance instance (Zone zone) [zone] (InstancesSetLabelsRequest on instance) {
        add_access_config AddAccessConfigRequest, attach_disk AttachDiskRequest, delete_access_config DeleteAccessConfigRequest, detach_disk DetachDiskRequest,
        set_disk_auto_delete SetDiskAutoDeleteRequest, set_labels SetLabelsRequest, set_machine_type SetMachineTypeRequest, set_tags SetTagsRequest, start StartRequest, stop StopRequest,
        update UpdateRequest
    }
    Networks networks Network network (Global) [] () { add_peering AddPeeringRequest, remove_peering RemovePeeringRequest }
    Routes routes Route route (Global) [] () {}
    Snapshots snapshots Snapshot snapshot (Global) [] (GlobalSetLabelsRequest on resource) { set_labels SetLabelsRequest anonymous }
    Subnetworks subnetworks Subnetwork subnetwork (Region region) [region] () {}
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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

pub fn submitted(project: &str, location: &Location, answer: model::Operation) -> Result<Operation, ProviderError> {
    let answer = answer.to_result().map_err(ProviderError::sdk(PROVIDER, "complete the Compute Engine operation"))?;
    google::submitted(project, &Service::Compute(location.clone()), answer.name)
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
