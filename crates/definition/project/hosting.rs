use core::fmt;
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::BTreeMap;

use itertools::Itertools;
use nonempty_collections::NEVec;
use schemars::transform::Transform;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::value::{MapAccessDeserializer, SeqAccessDeserializer};
use serde::de::{Error, IntoDeserializer, MapAccess, SeqAccess, Unexpected, value};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_with::{DeserializeAs, serde_as};

use crate::app::App;
use crate::decoding::{ExternallyTagged, Tagged};
use crate::environment::Environment;
use crate::errors::{Refusal, Site, Subject, listed, repeated};
use crate::names::{Name, VariableName};
use crate::provider::{ObjectStorage, aws, azure, digitalocean, google};
use crate::reference::{Id, Kind, ProcessReference};
use crate::resource::queue::Named;
use crate::resource::{Request, shared};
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
    #[schemars(transform = Annotation::Builder { name: "redis", module: "zirbana", positional: vec![] })]
    Redis,
    #[schemars(description = "RustFS object storage. Self-hosted deployment with RustFS is unavailable.")]
    #[schemars(transform = Annotation::Builder { name: "rustfs", module: "zirbana", positional: vec![] })]
    Rustfs,
}

// --- [HOSTED]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[schemars(description = "Hosted service for a resource category. Regional offerings specify their own provider and region.")]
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
    #[serde(rename = "cloudflare.r2")]
    #[schemars(description = "Cloudflare R2 for app object storage. Provisioning is unavailable.", transform = builder(&[]))]
    CloudflareR2,
    #[serde(rename = "doppler.project")]
    #[schemars(description = "A Doppler project named for the backend with one config per environment.", transform = builder(&[]))]
    DopplerProject,
}

impl HostedService {
    #[must_use]
    pub const fn serves(&self) -> ServiceKind {
        match self {
            Self::AwsRds(_) | Self::AzurePostgres(_) | Self::GoogleCloudSql(_) | Self::DigitaloceanPostgres(_) => ServiceKind::RelationalDatabase,
            Self::AwsObjectStorage(_) | Self::DigitaloceanSpaces(_) | Self::CloudflareR2 => ServiceKind::ObjectStorage,
            Self::DopplerProject => ServiceKind::SecretStore,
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
            Self::CloudflareR2 | Self::DopplerProject => None,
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
            Self::CloudflareR2 => f.write_str("cloudflare.r2"),
            Self::DopplerProject => f.write_str("doppler.project"),
        }
    }
}

// --- [INSTANCES]

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Named service instance. Assign resources to it with `serves` and select its location with a placement rule.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "instance", module: "zirbana", positional: vec!["service", "id"] })]
pub struct Instance {
    #[schemars(description = "Resource category this instance serves, such as `postgres` or `bucket`.")]
    #[schemars(transform = Annotation::Uncalled(&Request::schema_name()))]
    pub service: ResourceKind,
    #[schemars(description = "Unique instance name within its environment. The serialized ID starts with `instance:`.")]
    #[schemars(transform = Annotation::Identity)]
    pub id: Id<{ Kind::Instance }>,
    #[schemars(description = "Requested major version. Self-hosted instances support the pinned catalog major. Managed PostgreSQL uses a version available from its provider.")]
    pub major: Option<NonZero<u16>> = None,
    #[schemars(description = "Apps and named queues assigned to this instance. Omit to accept requests in this category without an explicit assignment. Named queues \
        with their own database can be assigned to PostgreSQL.")]
    #[schemars(with = "Option<Vec<Consumer>>", length(min = 1))]
    #[serde_as(deserialize_as = "Option<crate::decoding::Distinct>")]
    pub serves: Option<NEVec<Consumer>> = None,
    #[schemars(description = "Data-transfer method when changing the instance's machine or provider. Available only in named environments.")]
    pub r#move: Option<Move> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, JsonSchema)]
#[schemars(description = "App or named queue assigned to a service instance.")]
#[schemars(inline)]
pub enum Consumer {
    #[schemars(description = "Named queue whose receiver has no PostgreSQL request. Assign the receiving app to place a queue that uses its database.")]
    #[schemars(untagged)]
    Queue(#[schemars(with = "Named")] Name),
    #[schemars(description = "App whose requests in this category use the instance.")]
    #[schemars(untagged)]
    App(Id<{ Kind::App }>),
}

impl<'de> Tagged<'de> for Consumer {
    const EXPECTED: &'static str = "an app's identity, or one key `queue` holding a named queue";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: Error {
        Id::deserialize(word.into_deserializer()).map(Self::App)
    }

    fn entries<A>(map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        Named::entries(map).map(|Named { name, retention: _ }| Self::Queue(name))
    }
}

impl<'de> Deserialize<'de> for Consumer {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: Deserializer<'de> {
        ExternallyTagged::<Self>::deserialize_as(deserializer)
    }
}

impl Serialize for Consumer {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::App(app) => app.serialize(serializer),
            Self::Queue(name) => Named::new(name.clone()).serialize(serializer),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema, derive_more::Display)]
#[schemars(description = "Data-transfer method for a stateful service changing machines or providers.")]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Move {
    #[schemars(description = "Create a physical replica of the source and promote it.")]
    Physical,
    #[schemars(description = "Replicate changes from the source through logical replication.")]
    Logical,
    #[schemars(description = "Pause writes at the source and copy its data.")]
    Copy,
    #[schemars(description = "Use the destination provider's native import operation.")]
    Import,
}

// --- [PLACEMENT]

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Placement rule for a workload or service instance, including its eligible destinations and replica count.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "place", module: "zirbana", positional: vec!["workload"] })]
pub struct Place {
    #[schemars(description = "Process, container, daemon, named instance, or resource category to place.")]
    #[serde_as(deserialize_as = "ExternallyTagged<WorkloadSelector>")]
    pub workload: WorkloadSelector,
    #[schemars(description = "Eligible machines or a hosted service in the same category. Omit to use the configured hosted service or all machines in the environment.")]
    #[serde_as(deserialize_as = "Option<ExternallyTagged<PlacementTarget>>")]
    #[serde(default)]
    pub on: Option<PlacementTarget> = None,
    #[schemars(description = "Total copies of a continuous process. Omit to run one per eligible machine. Other workloads support one copy. Hosted services manage their own replicas.")]
    pub replicas: Option<NonZero<u16>> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[serde(untagged)]
pub enum WorkloadSelector {
    #[display("{_0}")]
    Process(ProcessReference),
    #[display("`{_0}`")]
    Container(Id<{ Kind::Container }>),
    #[display("`{_0}`")]
    Daemon(Id<{ Kind::Daemon }>),
    #[display("`{_0}`")]
    Instance(Id<{ Kind::Instance }>),
    #[display("`{_0}`")]
    Service(ResourceKind),
}

impl JsonSchema for WorkloadSelector {
    fn inline_schema() -> bool { true }

    fn schema_name() -> Cow<'static, str> { "WorkloadSelector".into() }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let mut service = generator.subschema_for::<ResourceKind>();
        Annotation::Uncalled(&Request::schema_name()).transform(&mut service);
        let process = generator.subschema_for::<ProcessReference>();
        let (container, daemon, instance) =
            (generator.subschema_for::<Id<{ Kind::Container }>>(), generator.subschema_for::<Id<{ Kind::Daemon }>>(), generator.subschema_for::<Id<{ Kind::Instance }>>());
        json_schema!({ "anyOf": [process, container, daemon, instance, service] })
    }
}

impl<'de> Tagged<'de> for WorkloadSelector {
    const EXPECTED: &'static str = "a process reference, container, daemon, service instance or service category";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: Error {
        match word.split_once(':').map(|(kind, name)| (kind.parse::<Kind>(), name)) {
            Some((Ok(Kind::Container), name)) => Id::parse_name(name).map(Self::Container).map_err(E::custom),
            Some((Ok(Kind::Daemon), name)) => Id::parse_name(name).map(Self::Daemon).map_err(E::custom),
            Some((Ok(Kind::Instance), name)) => Id::parse_name(name).map(Self::Instance).map_err(E::custom),
            Some((Ok(Kind::App | Kind::Machine | Kind::Environment) | Err(_), _)) => Err(E::invalid_value(Unexpected::Str(word), &Self::EXPECTED)),
            None => ResourceKind::deserialize(word.into_deserializer()).map(Self::Service),
        }
    }

    fn entries<A>(map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        ProcessReference::deserialize(MapAccessDeserializer::new(map)).map(Self::Process)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum PlacementTarget {
    Machines(NEVec<Id<{ Kind::Machine }>>),
    Hosted(HostedService),
}

impl JsonSchema for PlacementTarget {
    fn inline_schema() -> bool { true }

    fn schema_name() -> Cow<'static, str> { "PlacementTarget".into() }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let (machine, form) = (generator.subschema_for::<Id<{ Kind::Machine }>>(), generator.subschema_for::<HostedService>());
        json_schema!({ "anyOf": [machine, { "type": "array", "items": machine, "minItems": 1 }, form] })
    }
}

impl<'de> Tagged<'de> for PlacementTarget {
    const EXPECTED: &'static str = "a machine's identity, a list of at least one, or a hosted service";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: Error {
        match word.parse::<Id<{ Kind::Machine }>>() {
            Ok(machine) => Ok(Self::Machines(NEVec::new(machine))),
            Err(refused) => match HostedService::deserialize(word.into_deserializer()) {
                Ok(form) => Ok(Self::Hosted(form)),
                Err(value::Error { .. }) => Err(E::custom(refused)),
            },
        }
    }

    fn entries<A>(map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        HostedService::deserialize(MapAccessDeserializer::new(map)).map(Self::Hosted)
    }

    fn items<A>(seq: A) -> Result<Self, A::Error>
    where A: SeqAccess<'de> {
        crate::decoding::Distinct::deserialize_as(SeqAccessDeserializer::new(seq)).map(Self::Machines)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn check_local(instances: &[Instance], apps: &[App]) -> Vec<Refusal> {
    let at = Site::from(Subject::Local).key("instances");
    let moving = instances.iter().enumerate().filter(|(_, instance)| instance.r#move.is_some()).map(|(index, _)| at.index(index).key("move").refuse("an instance on this computer never moves"));
    let serving = served(&at, instances, |serve| match serve {
        Consumer::App(id) => apps.iter().all(|app| app.id != *id).then(|| format!("`{id}` is not declared")),
        Consumer::Queue(name) => (!requested(apps, name)).then(|| format!("no app requests the queue `{name}`")),
    });
    serving.into_iter().chain(moving).collect()
}

fn requested<'app>(apps: impl IntoIterator<Item = &'app App>, name: &Name) -> bool {
    apps.into_iter().flat_map(|app| app.resources.values()).any(|request| request.queue_role().is_some() && shared(request) == Some(name))
}

fn served(at: &Site, instances: &[Instance], refusal: impl Fn(&Consumer) -> Option<String>) -> Vec<Refusal> {
    let refusal = &refusal;
    let refused = instances.iter().enumerate().flat_map(|(index, instance)| {
        let serves = at.index(index).key("serves");
        instance.serves.iter().flatten().enumerate().filter_map(move |(slot, serve)| Some(serves.index(slot).refuse(refusal(serve)?)))
    });
    refused.chain(listed(at, instances.iter().map(|instance| &instance.id))).collect()
}

pub(crate) fn check(root: &Site, environment: &Environment, apps: &[App], declared: &BTreeMap<&Id<{ Kind::App }>, Option<&App>>) -> Vec<Refusal> {
    let (instances, places) = (root.key("instances"), root.key("place"));
    let serving = served(&instances, &environment.instances, |serve| match serve {
        Consumer::App(app) => environment.app(declared, app).err(),
        Consumer::Queue(name) if requested(apps.iter().filter(|app| environment.runs(&app.id)), name) => None,
        Consumer::Queue(name) if requested(apps, name) => Some(format!("no app in `{}` requests the queue `{name}`", environment.id)),
        Consumer::Queue(name) => Some(format!("no app requests the queue `{name}`")),
    });
    let absent = |found: bool, id: &dyn fmt::Display| (!found).then(|| format!("`{}` holds no `{id}`", environment.id));
    let placing = environment.place.iter().enumerate().flat_map(|(index, Place { workload, on, replicas: _ })| {
        let at = places.index(index);
        let named = |id| environment.instances.iter().filter(move |instance| instance.id == id);
        let missing = match workload {
            WorkloadSelector::Process(reference) => environment.process(declared, reference).err(),
            WorkloadSelector::Container(id) => absent(environment.containers.iter().any(|container| container.id == *id), id),
            WorkloadSelector::Daemon(id) => absent(environment.daemons.iter().any(|daemon| daemon.id == *id), id),
            WorkloadSelector::Instance(id) => absent(named(id.clone()).next().is_some(), id),
            WorkloadSelector::Service(_) => None,
        };
        let service = match workload {
            WorkloadSelector::Service(service) => Some(*service),
            WorkloadSelector::Instance(id) => named(id.clone()).at_most_one().ok().flatten().map(|instance| instance.service),
            WorkloadSelector::Process(_) | WorkloadSelector::Container(_) | WorkloadSelector::Daemon(_) => None,
        };
        let misplaced = match on {
            Some(PlacementTarget::Machines(machines)) => machines.iter().filter_map(|id| absent(environment.machines.iter().any(|machine| machine.id == *id), id)).collect(),
            Some(PlacementTarget::Hosted(_)) if service.is_none() && matches!(workload, WorkloadSelector::Instance(_)) => Vec::new(),
            Some(PlacementTarget::Hosted(form)) if service.map(|service| ServiceKind::from(service).server()) != Some(form.serves()) => vec![format!("{form} does not serve {workload}")],
            Some(PlacementTarget::Hosted(_)) | None => Vec::new(),
        };
        let missing = missing.map(|reason| at.key("workload").refuse(reason));
        missing.into_iter().chain(misplaced.into_iter().map(move |reason| at.key("on").refuse(reason))).collect_vec()
    });
    serving
        .into_iter()
        .chain(placing)
        .chain(repeated(environment.place.iter().enumerate().map(|(index, row)| (&row.workload, places.index(index))), |workload| format!("{workload} is placed more than once")))
        .collect()
}
