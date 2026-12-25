#![expect(clippy::empty_enums, reason = "Serde derives an enum of its fields for a record that takes no option")]

use core::cell::LazyCell;
use core::num::NonZero;

use ipnet::IpNet;
use nonempty_collections::NEVec;

use crate::app::App;
use crate::app::process::Cpus;
use crate::decoding::{Either, OneOrMore};
use crate::environment::Scope;
use crate::errors::{Refusal, Site, grouped, listed, repeated};
use crate::names::VariableName;
use crate::network::host_bits;
use crate::provider::{ObjectStorage, ProviderName, aws, azure, digitalocean, google};
use crate::quantities::Size;
use crate::reference::{Address, Id, Kind, Origin, ProcessReference, ResourceOptions, Segment};
use crate::resource::queue::Role;
use crate::schema::{Annotation, builder, record, words};

// --- [TYPES] ---------------------------------------------------------------------------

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

#[words(derive_more::From)]
pub enum ServiceKind {
    Queue,
    Process,
    ReverseProxy,
    SecretStore,
    #[from]
    #[serde(untagged)]
    Resource(ResourceKind),
}

impl ServiceKind {
    #[must_use]
    pub const fn server(self) -> Self {
        match self {
            Self::Queue | Self::Resource(ResourceKind::Stream) => Self::Resource(ResourceKind::Postgres),
            Self::Resource(_) | Self::Process | Self::ReverseProxy | Self::SecretStore => self,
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

#[record(PartialOrd, Ord, derive_more::Display, derive_more::From)]
#[schemars(description = "Hosted service for a resource category. Regional offerings specify their own provider and region.")]
#[expect(clippy::empty_enum_variants_with_brackets, reason = "A unit variant serializes to a bare word, which no option can join")]
pub enum HostedService {
    #[serde(rename = "aws.rds")]
    #[schemars(transform = builder(&[]))]
    #[display("aws.rds {} in {}", _0.class, _0.region)]
    #[from]
    AwsRds(aws::Rds),
    #[serde(rename = "azure.flexibleServer")]
    #[schemars(transform = builder(&[]))]
    #[display("azure.flexibleServer {}/{} in {}/{}", _0.tier, _0.size, _0.subscription, _0.region)]
    #[from]
    AzurePostgres(azure::FlexibleServer),
    #[serde(rename = "google.cloudSql")]
    #[schemars(transform = builder(&[]))]
    #[display("google.cloudSql {} in {}/{}", _0.tier, _0.project, _0.region)]
    #[from]
    GoogleCloudSql(google::CloudSql),
    #[serde(rename = "digitalocean.postgres")]
    #[schemars(transform = builder(&[]))]
    #[display("digitalocean.postgres {} in {}", _0.size, _0.region)]
    #[from]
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

#[record(Copy, PartialOrd, Ord, derive_more::Display, derive_more::From)]
#[serde(expecting = "expected an IPv4 range or `runner`")]
#[schemars(description = "An IPv4 range, or `runner` for the public address of the computer that applies.")]
pub enum Admission {
    #[display("`runner`")]
    Runner,
    #[serde(untagged)]
    #[display("{_0}")]
    #[from]
    Range(IpNet),
}

impl HostedService {
    #[must_use]
    pub const fn admits(&self) -> &[Admission] {
        match self {
            Self::AzurePostgres(azure::FlexibleServer { admits, .. }) | Self::GoogleCloudSql(google::CloudSql { admits, .. }) | Self::DigitaloceanPostgres(digitalocean::Postgres { admits, .. }) =>
                admits.as_slice(),
            Self::AwsRds(_) | Self::AwsObjectStorage(_) | Self::DigitaloceanSpaces(_) | Self::CloudflareR2 {} | Self::DopplerProject {} => &[],
        }
    }

    #[must_use]
    pub const fn size(&self) -> Option<&ProviderName> {
        match self {
            Self::AwsRds(aws::Rds { class: size, .. })
            | Self::AzurePostgres(azure::FlexibleServer { size, .. })
            | Self::GoogleCloudSql(google::CloudSql { tier: size, .. })
            | Self::DigitaloceanPostgres(digitalocean::Postgres { size, .. }) => Some(size),
            Self::AwsObjectStorage(_) | Self::DigitaloceanSpaces(_) | Self::CloudflareR2 {} | Self::DopplerProject {} => None,
        }
    }

    fn check(&self, root: &Site) -> Vec<Refusal> {
        let supplier = match self {
            Self::AzurePostgres(_) => "azure.flexibleServer",
            Self::GoogleCloudSql(_) => "google.cloudSql",
            _ => "digitalocean.postgres",
        };
        let refused = root.key(supplier).rows("admits", self.admits()).filter_map(|(at, admission)| match admission {
            Admission::Range(range @ IpNet::V4(_)) => Some(at.refuse(host_bits(range)?)),
            Admission::Range(range @ IpNet::V6(_)) => Some(at.refuse(format!("a hosted database admits IPv4 ranges alone, and `{range}` is IPv6"))),
            Admission::Runner => None,
        });
        refused.collect()
    }

    #[must_use]
    pub const fn serves(&self) -> ServiceKind {
        match self {
            Self::AwsRds(_) | Self::AzurePostgres(_) | Self::GoogleCloudSql(_) | Self::DigitaloceanPostgres(_) => ServiceKind::Resource(ResourceKind::Postgres),
            Self::AwsObjectStorage(_) | Self::DigitaloceanSpaces(_) | Self::CloudflareR2 {} => ServiceKind::Resource(ResourceKind::Bucket),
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
    #[schemars(description = "Apps and named queues assigned to this instance. Omit to accept requests in this category without an explicit assignment. A PostgreSQL \
        instance takes a named queue whose receiving app has no database.", with = "Option<Vec<Address>>", length(min = 1))]
    #[schemars(transform = Annotation::Reference(vec!["app", "queue"]))]
    pub serves: Option<NEVec<Address>> = None,
    #[schemars(description = "Hosted service that runs this instance. Omit to use the hosted service of the environment or backend for the category, or a machine.")]
    pub hosted: Option<HostedService> = None,
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

// --- [PLACEMENT]

#[record]
#[schemars(description = "Placement rule for a workload or service instance, including its eligible machines, replica count and process size.", transform = builder(&["workload"]))]
pub struct Place {
    #[schemars(description = "Process, container, daemon, named instance, or resource category to place.")]
    pub workload: Workload,
    #[schemars(description = "Eligible machines. Omit to use every machine in the environment. An instance with `hosted` takes no machine.")]
    #[schemars(with = "Option<Either<Id<{ Kind::Machine }>, Vec<Id<{ Kind::Machine }>>>>")]
    #[serde_as(deserialize_as = "Option<OneOrMore>")]
    pub on: Option<NEVec<Id<{ Kind::Machine }>>> = None,
    #[schemars(description = "Copies of a continuous process. Defaults to 1. Other workloads support one copy. Hosted services manage their own replicas.")]
    pub replicas: Replicas = Replicas::Count(NonZero::<u16>::MIN),
    #[schemars(description = "Memory requested and limited per replica of a process here. Omit to use what the process states for every environment.")]
    pub memory: Option<Size> = None,
    #[schemars(description = "CPUs requested and limited per replica of a process here. Omit to use what the process states for every environment.")]
    pub cpus: Option<Cpus> = None,
    #[schemars(description = "GPUs required per replica of a process here. Omit to use what the process states for every environment.")]
    pub gpus: Option<NonZero<u16>> = None,
}

#[record(PartialOrd, Ord, derive_more::Display, derive_more::From)]
#[serde(untagged, expecting = "expected a declared process, container, daemon or instance, or a service category")]
#[schemars(inline)]
pub enum Workload {
    #[from]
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

#[record(Copy, derive_more::From)]
#[serde(expecting = "expected a count above zero, or `each`")]
#[schemars(description = "Number of copies, or `each` for one on every eligible machine.")]
pub enum Replicas {
    Each,
    #[from]
    #[serde(untagged)]
    Count(NonZero<u16>),
}

impl Default for Replicas {
    fn default() -> Self { Self::Count(NonZero::<u16>::MIN) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn check_hosted(root: &Site, hosted: &[HostedService]) -> Vec<Refusal> {
    let rows = root.rows("hosted", hosted);
    let twice = repeated(rows.clone().map(|(at, offering)| (offering.serves(), at)), |service| format!("another hosted service already supplies `{service}`"));
    twice.into_iter().chain(rows.flat_map(|(at, offering)| offering.check(&at))).collect()
}

pub(crate) fn check_instances<'app>(root: &Site, instances: &[Instance], apps: impl IntoIterator<Item = &'app App>, absent: impl Fn(&Id<{ Kind::App }>) -> Option<String>) -> Vec<Refusal> {
    let homes = LazyCell::new(move || {
        let queues = apps.into_iter().flat_map(|app| {
            app.queues().map(move |(key, role, queue)| {
                let database = app.publishing_database(key).filter(|_| role == Role::Receiver);
                (queue, database.and_then(|database| app.address(database)))
            })
        });
        grouped::<_, _, Vec<_>>(queues)
    });
    let rows = root.rows("instances", instances);
    let serving = rows.clone().flat_map(|(at, instance)| at.rows("serves", instance.serves.iter().flatten()).map(move |(at, serve)| (at, instance, serve)));
    let unserved = serving.clone().filter_map(|(at, Instance { id, service, .. }, serve)| {
        let reason = match serve.segments() {
            [Segment::App(_)] => {
                let refused = Id::<{ Kind::App }>::try_from(serve).map_or_else(|invalid| Some(invalid.to_string()), |app| absent(&app));
                refused.map(|reason| format!("{reason}, so `{id}` cannot serve it"))
            }
            [Segment::Queue(_)] if *service != ResourceKind::Postgres => Some(format!("PostgreSQL stores `{serve}`, and `{id}` serves `{service}`")),
            [Segment::Queue(_)] => match homes.get(serve).map(Vec::as_slice) {
                None => Some(format!("no app of {} requests `{serve}`, so `{id}` cannot serve it", root.subject)),
                Some([]) => None,
                Some([home, ..]) => Some(format!("`{serve}` is kept in `{home}` and goes where that app is served. Leave it out of `{id}`")),
            },
            _ => Some(format!("`{id}` can serve apps and named queues, and `{serve}` is neither")),
        };
        Some(at.refuse(reason?))
    });
    let twice = repeated(serving.map(|(at, instance, serve)| ((instance.service, serve), at)), |(service, serve)| format!("`{serve}` already has a `{service}` instance"));
    let general = rows.filter(|(_, instance)| instance.serves.is_none()).map(|(at, instance)| (instance.service, at));
    let general = repeated(general, |service| format!("another `{service}` instance already takes what no `serves` names"));
    unserved.chain(twice).chain(general).collect()
}

pub(crate) fn check(scope: &Scope<'_>) -> Vec<Refusal> {
    let Scope { site: root, environment, running, .. } = scope;
    let instances = check_instances(root, &environment.instances, running.iter().copied(), |app| scope.app(app).err());
    let mismatched = root.rows("instances", &environment.instances).filter_map(|(at, Instance { id, service, hosted, .. })| {
        let offering = hosted.as_ref().filter(|offering| offering.serves() != ServiceKind::from(*service).server())?;
        Some(at.key("hosted").refuse(format!("{offering} supplies `{}`, and `{id}` serves `{service}`", offering.serves())))
    });
    let ranges = root.rows("instances", &environment.instances).flat_map(|(at, instance)| instance.hosted.iter().flat_map(|offering| offering.check(&at.key("hosted"))).collect::<Vec<_>>());
    let places = root.rows("place", &environment.place);
    let twice = repeated(places.clone().map(|(at, place)| (&place.workload, at)), |workload| format!("another rule already places {workload}"));
    instances.into_iter().chain(mismatched).chain(ranges).chain(places.flat_map(|(at, place)| check_place(scope, &at, place))).chain(twice).collect()
}

fn check_place(scope: &Scope<'_>, at: &Site, Place { workload, on, replicas, memory, cpus, gpus }: &Place) -> Vec<Refusal> {
    let process = if let Workload::Declared(address) = workload { ProcessReference::try_from(address).ok() } else { None };
    let (unknown, is_copied) = match (workload, &process) {
        (_, Some(reference)) => match scope.process(reference) {
            Ok(found) => (None, found.is_none_or(|(_, held)| !held.run.is_task())),
            Err(reason) => (Some(reason), true),
        },
        (Workload::Service(_), None) => (None, false),
        (Workload::Declared(address), None) => match address.segments() {
            [Segment::Container(_) | Segment::Daemon(_) | Segment::Instance(_)] => (scope.absent(address.clone()), false),
            _ => (Some(format!("`{address}` is no process, container, daemon or instance")), false),
        },
    };
    let is_known = unknown.is_none();
    let copies = (is_known && !is_copied && *replicas != Replicas::default()).then(|| ("replicas", format!("{workload} runs once. A process that runs continuously can have copies")));
    let sizes = [memory.map(|_| "memory"), cpus.map(|_| "cpus"), gpus.map(|_| "gpus")].into_iter().flatten().filter(|_| is_known && process.is_none());
    let sizes = sizes.map(|field| (field, format!("a rule sizes the process of an app alone, and {workload} is none")));
    let offering = on.as_ref().and_then(|_| scope.environment.instances.iter().find(|instance| Workload::from(&instance.id) == *workload)?.hosted.as_ref());
    let supplied = offering.map(|held| ("on", format!("{held} runs {workload}, so no machine does. Leave out `on`, or `hosted` of the instance")));
    let unlocated = on.iter().flatten().filter_map(|machine| Some(("on", format!("{}, so {workload} cannot run there", scope.absent(machine)?))));
    let refused = unknown.map(|reason| ("workload", reason)).into_iter().chain(copies).chain(sizes).chain(supplied).chain(unlocated);
    refused.map(|(field, reason)| at.key(field).refuse(reason)).chain(listed(&at.key("on"), on.iter().flatten())).collect()
}
