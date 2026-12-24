#![expect(clippy::empty_enums, reason = "Serde derives an enum of its fields for a record that takes no option")]

use core::num::NonZero;
use std::collections::BTreeMap;

use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};

use crate::app::App;
use crate::decoding::{Either, OneOrMore};
use crate::environment::Environment;
use crate::errors::{Refusal, Site, Subject, listed, repeated};
use crate::names::VariableName;
use crate::provider::{ObjectStorage, aws, azure, digitalocean, google};
use crate::reference::{Address, Id, Kind, Origin, ProcessReference, ResourceOptions, Segment};
use crate::schema::{Annotation, builder, record, words};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, strum::VariantArray, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum ServiceKind {
    RelationalDatabase,
    ObjectStorage,
    Cache,
    KeyValue,
    Queue,
    Stream,
    Identity,
    ReverseProxy,
    Process,
    SecretStore,
}

#[words]
#[schemars(description = "Resource category used to declare or place service instances. PostgreSQL hosts queues, so queues have no separate category.")]
pub enum ResourceKind {
    #[schemars(description = "PostgreSQL.")]
    Postgres,
    #[schemars(description = "Object storage.")]
    Bucket,
    #[schemars(description = "A cache.")]
    Cache,
    #[schemars(description = "Durable key-value storage. Entries remain until deleted or expired.")]
    Kv,
    #[schemars(description = "An append-only event stream backed by PostgreSQL.")]
    Stream,
    #[schemars(description = "Identity provider for application sign-in.")]
    Identity,
}

impl ServiceKind {
    #[must_use]
    pub const fn server(self) -> Self {
        match self {
            Self::Queue | Self::Stream => Self::RelationalDatabase,
            Self::RelationalDatabase | Self::ObjectStorage | Self::Cache | Self::KeyValue | Self::Identity | Self::ReverseProxy | Self::Process | Self::SecretStore => self,
        }
    }
}

impl From<ResourceKind> for ServiceKind {
    fn from(value: ResourceKind) -> Self {
        match value {
            ResourceKind::Postgres => Self::RelationalDatabase,
            ResourceKind::Bucket => Self::ObjectStorage,
            ResourceKind::Cache => Self::Cache,
            ResourceKind::Kv => Self::KeyValue,
            ResourceKind::Stream => Self::Stream,
            ResourceKind::Identity => Self::Identity,
        }
    }
}

#[words]
#[schemars(description = "Self-hosted service implementation that replaces the default for its category.")]
pub enum SelfHostedService {
    #[schemars(description = "Use Redis for cache and durable key-value storage.")]
    Redis,
    #[schemars(description = "RustFS object storage. Self-hosted deployment with RustFS is unavailable.")]
    Rustfs,
}

// --- [HOSTED]

#[record(PartialOrd, Ord, derive_more::Display)]
#[schemars(description = "Hosted service for a resource category. Regional offerings specify their own provider and region.")]
#[expect(clippy::empty_enum_variants_with_brackets, reason = "A unit variant serializes to a bare word, which no option can join")]
pub enum HostedService {
    #[serde(rename = "aws.rds")]
    #[schemars(transform = builder(&[]))]
    #[display("aws.rds {} in {}", _0.class, _0.region)]
    AwsRds(aws::Rds),
    #[serde(rename = "azure.flexibleServer")]
    #[schemars(transform = builder(&[]))]
    #[display("azure.flexibleServer {}/{} in {}/{}", _0.tier, _0.size, _0.subscription, _0.region)]
    AzurePostgres(azure::FlexibleServer),
    #[serde(rename = "google.cloudSql")]
    #[schemars(transform = builder(&[]))]
    #[display("google.cloudSql {} in {}/{}", _0.tier, _0.project, _0.region)]
    GoogleCloudSql(google::CloudSql),
    #[serde(rename = "digitalocean.postgres")]
    #[schemars(transform = builder(&[]))]
    #[display("digitalocean.postgres {} in {}", _0.size, _0.region)]
    DigitaloceanPostgres(digitalocean::Postgres),
    #[serde(rename = "aws.objectStorage")]
    #[schemars(description = "Amazon S3 for app object storage. Provisioning is unavailable.", transform = builder(&[]))]
    #[display("aws.objectStorage in {}", _0.region)]
    AwsObjectStorage(ObjectStorage),
    #[serde(rename = "digitalocean.spaces")]
    #[schemars(description = "DigitalOcean Spaces for app object storage. Provisioning is unavailable.", transform = builder(&[]))]
    #[display("digitalocean.spaces in {}", _0.region)]
    DigitaloceanSpaces(ObjectStorage),
    #[serde(rename = "cloudflare.objectStorage")]
    #[schemars(description = "Cloudflare R2 for app object storage. Provisioning is unavailable.", transform = builder(&[]))]
    #[display("cloudflare.objectStorage")]
    CloudflareR2 {},
    #[serde(rename = "doppler.project")]
    #[schemars(description = "A Doppler project named for the backend with one config per environment.", transform = builder(&[]))]
    #[display("doppler.project")]
    DopplerProject {},
}

impl HostedService {
    #[must_use]
    pub const fn serves(&self) -> ServiceKind {
        match self {
            Self::AwsRds(_) | Self::AzurePostgres(_) | Self::GoogleCloudSql(_) | Self::DigitaloceanPostgres(_) => ServiceKind::RelationalDatabase,
            Self::AwsObjectStorage(_) | Self::DigitaloceanSpaces(_) | Self::CloudflareR2 {} => ServiceKind::ObjectStorage,
            Self::DopplerProject {} => ServiceKind::SecretStore,
        }
    }

    #[must_use]
    pub const fn credential_scope(&self) -> Option<&VariableName> {
        match self {
            Self::AwsRds(aws::Rds { credential, .. })
            | Self::AzurePostgres(azure::FlexibleServer { credential, .. })
            | Self::GoogleCloudSql(google::CloudSql { credential, .. })
            | Self::DigitaloceanPostgres(digitalocean::Postgres { credential, .. })
            | Self::AwsObjectStorage(ObjectStorage { credential, .. })
            | Self::DigitaloceanSpaces(ObjectStorage { credential, .. }) => credential.as_ref(),
            Self::CloudflareR2 {} | Self::DopplerProject {} => None,
        }
    }
}

// --- [INSTANCES]

#[record]
#[schemars(description = "Named service instance. Assign resources to it with `serves` and select its machine with a placement rule.", transform = builder(&["service", "id"]))]
pub struct Instance {
    #[schemars(description = "Resource category this instance serves, such as `postgres` or `bucket`.")]
    pub service: ResourceKind,
    pub id: Id<{ Kind::Instance }>,
    #[schemars(description = "Requested major version. Self-hosted instances support the pinned catalog major. Managed PostgreSQL uses a version available from its provider.")]
    pub major: Option<NonZero<u16>> = None,
    #[schemars(description = "Apps and named queues assigned to this instance. Omit to accept requests in this category without an explicit assignment. Named queues \
        with their own database can be assigned to PostgreSQL.", with = "Option<Vec<Address>>", length(min = 1))]
    #[schemars(transform = Annotation::Reference(vec!["app", "queue"]))]
    pub serves: Option<NEVec<Address>> = None,
    #[schemars(description = "Hosted service that runs this instance. Omit to use the environment's hosted service for the category, or its machines.")]
    pub hosted: Option<HostedService> = None,
    #[schemars(description = "Volume holding the data of a self-hosted instance. Selecting a volume is unavailable.")]
    pub volume: Option<Id<{ Kind::Volume }>> = None,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

// --- [PLACEMENT]

#[record]
#[schemars(description = "Placement rule for a workload or service instance, including its eligible machines and replica count.", transform = builder(&["workload"]))]
pub struct Place {
    #[schemars(description = "Process, container, daemon, named instance, or resource category to place.")]
    pub workload: Workload,
    #[schemars(description = "Eligible machines. Omit to use every machine in the environment.", with = "Option<Either<Id<{ Kind::Machine }>, Vec<Id<{ Kind::Machine }>>>>")]
    #[serde_as(deserialize_as = "Option<OneOrMore>")]
    pub on: Option<NEVec<Id<{ Kind::Machine }>>> = None,
    #[schemars(description = "Copies of a continuous process. Defaults to 1. Other workloads support one copy. Hosted services manage their own replicas.")]
    pub replicas: Replicas = Replicas::Count(NonZero::<u16>::MIN),
}

#[record(PartialOrd, Ord, derive_more::Display)]
#[serde(untagged, expecting = "expected a declared process, container, daemon or instance, or a service category")]
#[schemars(inline)]
pub enum Workload {
    #[display("`{_0}`")]
    Service(ResourceKind),
    #[display("`{_0}`")]
    Declared(#[schemars(transform = Annotation::Reference(vec!["process", "container", "daemon", "instance"]))] Address),
}

impl<T> From<T> for Workload
where Address: From<T>
{
    fn from(value: T) -> Self { Self::Declared(value.into()) }
}

#[record(Copy)]
#[serde(expecting = "expected a count above zero, or `each`")]
#[schemars(description = "Number of copies, or `each` for one on every eligible machine.")]
pub enum Replicas {
    Each,
    #[serde(untagged)]
    Count(NonZero<u16>),
}

impl Default for Replicas {
    fn default() -> Self { Self::Count(NonZero::<u16>::MIN) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn check_local(instances: &[Instance], apps: &[App]) -> Vec<Refusal> {
    let root = Site::from(Subject::Local);
    let hosted = root.rows("instances", instances).filter(|(_, instance)| instance.hosted.is_some()).map(|(at, _)| at.key("hosted").refuse("an instance on this computer runs here"));
    let serving = served(&root, instances, |serve| match serve.segments() {
        [Segment::App(_)] if apps.iter().all(|app| Address::from(&app.id) != *serve) => Some(format!("`{serve}` is not declared")),
        _ => unrequested(apps, serve),
    });
    serving.chain(hosted).collect()
}

fn unrequested<'app>(apps: impl IntoIterator<Item = &'app App>, serve: &Address) -> Option<String> {
    let queued = |app: &App| app.resources.iter().any(|(key, request)| request.queue_role().is_some() && request.address(&app.id, key) == *serve);
    match serve.segments() {
        [Segment::App(_)] => None,
        [Segment::Queue(_)] => (!apps.into_iter().any(queued)).then(|| format!("no app requests `{serve}`")),
        _ => Some(format!("an instance serves apps and named queues, and `{serve}` is neither")),
    }
}

fn served(root: &Site, instances: &[Instance], refusal: impl Fn(&Address) -> Option<String>) -> impl Iterator<Item = Refusal> {
    let rows = root.rows("instances", instances).flat_map(|(at, instance)| at.rows("serves", instance.serves.iter().flatten()));
    let twice = root.rows("instances", instances).flat_map(|(at, instance)| listed(&at.key("serves"), instance.serves.iter().flatten())).collect_vec();
    rows.filter_map(move |(at, serve)| Some(at.refuse(refusal(serve)?))).chain(twice)
}

pub(crate) fn check(root: &Site, environment: &Environment, apps: &[App], declared: &BTreeMap<&Id<{ Kind::App }>, Option<&App>>) -> Vec<Refusal> {
    let serving = served(root, &environment.instances, |serve| match serve.segments() {
        [Segment::App(app)] => Id::try_from(app.clone()).map_err(|invalid| invalid.to_string()).and_then(|app| environment.app(declared, &app).map(drop)).err(),
        _ => unrequested(apps.iter().filter(|app| environment.runs(&app.id)), serve).map(|reason| format!("{reason} in `{}`", environment.id)),
    });
    let instances = root.rows("instances", &environment.instances).flat_map(|(at, Instance { service, hosted, volume, .. })| {
        let unhosted = hosted.as_ref().filter(|offering| offering.serves() != ServiceKind::from(*service).server());
        let absent = volume.as_ref().and_then(|volume| environment.absent(volume));
        [unhosted.map(|offering| at.key("hosted").refuse(format!("{offering} does not serve `{service}`"))), absent.map(|reason| at.key("volume").refuse(reason))].into_iter().flatten()
    });
    let places = root.rows("place", &environment.place);
    let placing = places.clone().flat_map(|(at, Place { workload, on, .. })| {
        let missing = match workload {
            Workload::Service(_) => None,
            Workload::Declared(address) => match address.segments() {
                [Segment::App(_), Segment::Process(_)] =>
                    ProcessReference::try_from(address).map_err(|invalid| invalid.to_string()).and_then(|reference| environment.process(declared, &reference).map(drop)).err(),
                [Segment::Container(_) | Segment::Daemon(_) | Segment::Instance(_)] => environment.absent(address.clone()),
                _ => Some(format!("`{address}` is no process, container, daemon or instance")),
            },
        };
        let misplaced = on.iter().flatten().filter_map(|id| Some(at.key("on").refuse(environment.absent(id)?)));
        missing.map(|reason| at.key("workload").refuse(reason)).into_iter().chain(misplaced).chain(listed(&at.key("on"), on.iter().flatten())).collect_vec()
    });
    let twice = repeated(places.map(|(at, place)| (&place.workload, at)), |workload| format!("{workload} is placed more than once"));
    serving.chain(instances).chain(placing).chain(twice).collect()
}
