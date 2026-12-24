#![expect(clippy::empty_enums, reason = "Serde derives an enum of its fields for a record that takes no option")]

use core::fmt;
use core::num::NonZero;
use std::collections::BTreeMap;

use itertools::Itertools;
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;

use crate::app::App;
use crate::decoding::{Distinct, OneOrDistinct};
use crate::environment::Environment;
use crate::errors::{Refusal, Site, Subject, repeated};
use crate::names::VariableName;
use crate::provider::{ObjectStorage, aws, azure, digitalocean, google};
use crate::reference::{Address, Id, Kind, Origin, ProcessReference, ResourceOptions, Segment};
use crate::schema::{Annotation, builder};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema, derive_more::Display)]
#[schemars(description = "Resource category used to declare or place service instances. PostgreSQL hosts queues, so queues have no separate category.")]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Self-hosted service implementation that replaces the default for its category.")]
#[serde(rename_all = "lowercase")]
pub enum SelfHostedService {
    #[schemars(description = "Use Redis for cache and durable key-value storage.")]
    Redis,
    #[schemars(description = "RustFS object storage. Self-hosted deployment with RustFS is unavailable.")]
    Rustfs,
}

// --- [HOSTED]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[schemars(description = "Hosted service for a resource category. Regional offerings specify their own provider and region.")]
#[serde(deny_unknown_fields)]
#[expect(clippy::empty_enum_variants_with_brackets, reason = "A unit variant serializes to a bare word, which no option can join")]
pub enum HostedService {
    #[serde(rename = "aws.rds")]
    #[schemars(transform = builder(&[]))]
    AwsRds(aws::Rds),
    #[serde(rename = "azure.flexibleServer")]
    #[schemars(transform = builder(&[]))]
    AzurePostgres(azure::FlexibleServer),
    #[serde(rename = "google.cloudSql")]
    #[schemars(transform = builder(&[]))]
    GoogleCloudSql(google::CloudSql),
    #[serde(rename = "digitalocean.postgres")]
    #[schemars(transform = builder(&[]))]
    DigitaloceanPostgres(digitalocean::Postgres),
    #[serde(rename = "aws.objectStorage")]
    #[schemars(description = "Amazon S3 for app object storage. Provisioning is unavailable.", transform = builder(&[]))]
    AwsObjectStorage(ObjectStorage),
    #[serde(rename = "digitalocean.spaces")]
    #[schemars(description = "DigitalOcean Spaces for app object storage. Provisioning is unavailable.", transform = builder(&[]))]
    DigitaloceanSpaces(ObjectStorage),
    #[serde(rename = "cloudflare.objectStorage")]
    #[schemars(description = "Cloudflare R2 for app object storage. Provisioning is unavailable.", transform = builder(&[]))]
    CloudflareR2 {},
    #[serde(rename = "doppler.project")]
    #[schemars(description = "A Doppler project named for the backend with one config per environment.", transform = builder(&[]))]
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

impl fmt::Display for HostedService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AwsRds(spec) => write!(f, "aws.rds {} in {}", spec.class, spec.region),
            Self::AzurePostgres(spec) => write!(f, "azure.flexibleServer {}/{} in {}/{}", spec.tier, spec.size, spec.subscription, spec.region),
            Self::GoogleCloudSql(spec) => write!(f, "google.cloudSql {} in {}/{}", spec.tier, spec.project, spec.region),
            Self::DigitaloceanPostgres(spec) => write!(f, "digitalocean.postgres {} in {}", spec.size, spec.region),
            Self::AwsObjectStorage(spec) => write!(f, "aws.objectStorage in {}", spec.region),
            Self::DigitaloceanSpaces(spec) => write!(f, "digitalocean.spaces in {}", spec.region),
            Self::CloudflareR2 {} => f.write_str("cloudflare.objectStorage"),
            Self::DopplerProject {} => f.write_str("doppler.project"),
        }
    }
}

// --- [INSTANCES]

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Named service instance. Assign resources to it with `serves` and select its machine with a placement rule.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "instance", module: "zirbana", positional: vec!["service", "id"] })]
pub struct Instance {
    #[schemars(description = "Resource category this instance serves, such as `postgres` or `bucket`.")]
    pub service: ResourceKind,
    #[schemars(description = "Unique instance name within its environment. The serialized ID starts with `instance:`.")]
    #[schemars(transform = Annotation::Identity)]
    pub id: Id<{ Kind::Instance }>,
    #[schemars(description = "Requested major version. Self-hosted instances support the pinned catalog major. Managed PostgreSQL uses a version available from its provider.")]
    pub major: Option<NonZero<u16>> = None,
    #[schemars(description = "Apps and named queues assigned to this instance. Omit to accept requests in this category without an explicit assignment. Named queues \
        with their own database can be assigned to PostgreSQL.")]
    #[schemars(transform = Annotation::Reference(vec!["app", "queue"]))]
    #[serde_as(as = "Option<Distinct>")]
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

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Placement rule for a workload or service instance, including its eligible machines and replica count.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "place", module: "zirbana", positional: vec!["workload"] })]
pub struct Place {
    #[schemars(description = "Process, container, daemon, named instance, or resource category to place.")]
    pub workload: Workload,
    #[schemars(description = "Eligible machines. Omit to use every machine in the environment.")]
    #[serde_as(as = "Option<OneOrDistinct>")]
    #[serde(default)]
    pub on: Option<NEVec<Id<{ Kind::Machine }>>> = None,
    #[schemars(description = "Copies of a continuous process. Defaults to 1. Other workloads support one copy. Hosted services manage their own replicas.")]
    #[serde(default)]
    pub replicas: Replicas = Replicas::Count(NonZero::<u16>::MIN),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema, derive_more::Display)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase", expecting = "expected a count above zero, or `each`")]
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
    let at = Site::from(Subject::Local).key("instances");
    let hosted = instances.iter().enumerate().filter(|(_, instance)| instance.hosted.is_some()).map(|(index, _)| at.index(index).key("hosted").refuse("an instance on this computer runs here"));
    let serving = served(&at, instances, |serve| match serve.segments() {
        [Segment::App(_)] if apps.iter().all(|app| Address::from(&app.id) != *serve) => Some(format!("`{serve}` is not declared")),
        _ => unrequested(apps, serve),
    });
    serving.into_iter().chain(hosted).collect()
}

fn unrequested<'app>(apps: impl IntoIterator<Item = &'app App>, serve: &Address) -> Option<String> {
    let queued = |app: &App| app.resources.iter().any(|(key, request)| request.queue_role().is_some() && request.address(&app.id, key) == *serve);
    match serve.segments() {
        [Segment::App(_)] => None,
        [Segment::Queue(_)] => (!apps.into_iter().any(queued)).then(|| format!("no app requests `{serve}`")),
        _ => Some(format!("an instance serves apps and named queues, and `{serve}` is neither")),
    }
}

fn served(at: &Site, instances: &[Instance], refusal: impl Fn(&Address) -> Option<String>) -> Vec<Refusal> {
    let refusal = &refusal;
    let refused = instances.iter().enumerate().flat_map(|(index, instance)| {
        let serves = at.index(index).key("serves");
        instance.serves.iter().flatten().enumerate().filter_map(move |(slot, serve)| Some(serves.index(slot).refuse(refusal(serve)?)))
    });
    refused.collect()
}

pub(crate) fn check(root: &Site, environment: &Environment, apps: &[App], declared: &BTreeMap<&Id<{ Kind::App }>, Option<&App>>) -> Vec<Refusal> {
    let (instances, places) = (root.key("instances"), root.key("place"));
    let serving = served(&instances, &environment.instances, |serve| match serve.segments() {
        [Segment::App(app)] => Id::try_from(app.clone()).map_err(|invalid| invalid.to_string()).and_then(|app| environment.app(declared, &app).map(drop)).err(),
        _ => unrequested(apps.iter().filter(|app| environment.runs(&app.id)), serve).map(|reason| format!("{reason} in `{}`", environment.id)),
    });
    let absent = |found: bool, id: &dyn fmt::Display| (!found).then(|| format!("`{}` holds no `{id}`", environment.id));
    let unhosted = environment.instances.iter().enumerate().filter_map(|(index, instance)| {
        let offering = instance.hosted.as_ref().filter(|offering| offering.serves() != ServiceKind::from(instance.service).server())?;
        Some(instances.index(index).key("hosted").refuse(format!("{offering} does not serve `{}`", instance.service)))
    });
    let volumes = environment.instances.iter().enumerate().filter_map(|(index, instance)| {
        let volume = instance.volume.as_ref()?;
        Some(instances.index(index).key("volume").refuse(absent(environment.volumes.iter().any(|held| held.id == *volume), volume)?))
    });
    let placing = environment.place.iter().enumerate().flat_map(|(index, Place { workload, on, .. })| {
        let at = places.index(index);
        let missing = match workload {
            Workload::Service(_) => None,
            Workload::Declared(address) => match address.segments() {
                [Segment::App(_), Segment::Process(_)] =>
                    ProcessReference::try_from(address).map_err(|invalid| invalid.to_string()).and_then(|reference| environment.process(declared, &reference).map(drop)).err(),
                [Segment::Container(name)] => absent(environment.containers.iter().any(|held| held.id.name() == name), address),
                [Segment::Daemon(name)] => absent(environment.daemons.iter().any(|held| held.id.name() == name), address),
                [Segment::Instance(name)] => absent(environment.instances.iter().any(|held| held.id.name() == name), address),
                _ => Some(format!("`{address}` is no process, container, daemon or instance")),
            },
        };
        let misplaced = on.iter().flatten().filter_map(|id| absent(environment.machines.iter().any(|machine| machine.id == *id), id)).map(|reason| at.key("on").refuse(reason));
        missing.map(|reason| at.key("workload").refuse(reason)).into_iter().chain(misplaced).collect_vec()
    });
    let twice = repeated(environment.place.iter().enumerate().map(|(index, row)| (&row.workload, places.index(index))), |workload| format!("{workload} is placed more than once"));
    serving.into_iter().chain(unhosted).chain(volumes).chain(placing).chain(twice).collect()
}
