#![expect(clippy::empty_enums, reason = "Serde derives an enum of its fields for a record that takes no option")]

use core::num::NonZero;
use std::borrow::Cow;
use std::collections::BTreeMap;

use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::{NEVec, NonEmptyIterator};
use schemars::JsonSchema;
use serde::de::{Error, IntoDeserializer};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, json};
use serde_untagged::UntaggedEnumVisitor;
use serde_with::DeserializeAs;
use zirbana_rollouts::autoscaling::Policy;

use crate::decoding::{Either, OneOrMore};
use crate::errors::{InvalidValue, Refusal, Site};
use crate::machine::MachineReference;
use crate::names::{Name, VariableName};
use crate::network::host_bits;
use crate::provider::{Admission, ObjectStorage, aws, azure, digitalocean, google, neon};
use crate::quantities::{Cpus, Duration, Size};
use crate::reference::{Address, Id, Kind, Origin, ResourceOptions};
use crate::resource::postgres;
use crate::schema::{Annotation, builder, record, words};
use crate::values::SettingValue;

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
    #[from]
    #[serde(untagged)]
    Resource(ResourceKind),
}

impl ServiceKind {
    #[must_use]
    pub const fn server(self) -> Self {
        match self {
            Self::Queue | Self::Resource(ResourceKind::Stream) => Self::Resource(ResourceKind::Postgres),
            Self::Resource(_) | Self::Process | Self::ReverseProxy => self,
        }
    }

    pub fn categories(self) -> impl Iterator<Item = ResourceKind> {
        let categories = [self, self.server()].into_iter().filter_map(|service| match service {
            Self::Resource(category) => Some(category),
            Self::Queue | Self::Process | Self::ReverseProxy => None,
        });
        categories.dedup()
    }
}

#[words]
#[schemars(description = "Self-hosted service implementation that replaces the default for its category.")]
pub enum SelfHostedService {
    #[schemars(description = "Use Redis for cache and durable key-value storage.")]
    Redis,
    #[schemars(description = "Use RustFS for buckets.")]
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
    #[serde(rename = "neon.postgres")]
    #[schemars(transform = builder(&[]))]
    #[display("neon.postgres {} in {}", _0.size, _0.region)]
    #[from]
    NeonPostgres(neon::Postgres),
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
}

#[derive(Debug, Clone)]
pub struct Terms<'service> {
    pub serves: ServiceKind,
    pub size: Option<Cow<'service, str>> = None,
    pub admits: Option<&'service [Admission]> = None,
    pub credential: Option<&'service VariableName> = None,
}

impl HostedService {
    #[must_use]
    pub fn terms(&self) -> Terms<'_> {
        let (postgres, bucket) = (ServiceKind::Resource(ResourceKind::Postgres), ServiceKind::Resource(ResourceKind::Bucket));
        match self {
            Self::AwsRds(aws::Rds { class, credential, .. }) => Terms { serves: postgres, size: Some(Cow::Borrowed(&**class)), credential: credential.as_ref(), .. },
            Self::AzurePostgres(azure::FlexibleServer { size, admits, credential, .. })
            | Self::GoogleCloudSql(google::CloudSql { tier: size, admits, credential, .. })
            | Self::DigitaloceanPostgres(digitalocean::Postgres { size, admits, credential, .. }) =>
                Terms { serves: postgres, size: Some(Cow::Borrowed(&**size)), admits: Some(admits.as_slice()), credential: credential.as_ref() },
            Self::NeonPostgres(neon::Postgres { size, admits, credential, .. }) =>
                Terms { serves: postgres, size: Some(Cow::Owned(size.to_string())), admits: admits.as_deref(), credential: credential.as_ref() },
            Self::AwsObjectStorage(ObjectStorage { credential, .. }) | Self::DigitaloceanSpaces(ObjectStorage { credential, .. }) => Terms { serves: bucket, credential: credential.as_ref(), .. },
            Self::CloudflareR2 {} => Terms { serves: bucket, .. },
        }
    }

    pub(crate) fn check(&self, root: &Site) -> Vec<Refusal> {
        let stated = json!(self);
        let tag = stated.as_object().into_iter().flat_map(Map::keys).map(String::as_str).collect::<Vec<_>>();
        let at = root.keys(&tag);
        let limits = if let Self::NeonPostgres(neon::Postgres { size, .. }) = self { Some(size).filter(|size| size.min > size.max) } else { None };
        let limits = limits.map(|size| at.keys(&["size", "max"]).refuse(format!("a server that starts with {} compute units cannot end at {}", size.min, size.max)));
        let refused = at.rows("admits", self.terms().admits.into_iter().flatten()).filter_map(|(at, admission)| match admission {
            Admission::Range(range @ IpNet::V4(_)) => Some(at.refuse(host_bits(range)?)),
            Admission::Range(range @ IpNet::V6(_)) => Some(at.refuse(format!("a hosted database admits IPv4 ranges alone, and `{range}` is IPv6"))),
            Admission::Runner => None,
        });
        limits.into_iter().chain(refused).collect()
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
    #[schemars(description = "Memory requested and limited for the self-hosted server. Omit for its default allocation.")]
    pub memory: Option<Size> = None,
    #[schemars(description = "CPUs requested and limited for the self-hosted server. Omit for no limit.")]
    pub cpus: Option<Cpus> = None,
    #[schemars(description = "Named volume for the self-hosted server's data directory.")]
    pub volume: Option<Id<{ Kind::Volume }>> = None,
    #[schemars(description = "More PostgreSQL servers that repeat every change of this one. One of them can take its place when it is lost, and they answer the reads of apps that state \
        `maxStaleness`. Each keeps its data on a machine of its own, so leave out `hosted` and `volume`. A development computer runs one server without them. Omit to run one server.")]
    pub standbys: Option<Standbys> = None,
    #[schemars(description = "Startup settings of the selected self-hosted engine. PostgreSQL settings replace environment values of the same name.")]
    pub settings: BTreeMap<String, SettingValue> = BTreeMap::new(),
    #[serde(flatten)]
    pub origin: Origin = Origin::Create,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

impl Instance {
    pub(crate) fn check(&self, at: &Site) -> Vec<Refusal> {
        let Self { id, service, hosted, volume, standbys, settings, .. } = self;
        let server = ServiceKind::from(*service).server();
        let is_postgres = server == ServiceKind::Resource(ResourceKind::Postgres);
        let supplied = hosted.as_ref().map(|offering| (offering, offering.terms().serves)).filter(|(_, serves)| *serves != server);
        let refused = at.faults([
            (&["hosted"], supplied.map(|(offering, serves)| format!("{offering} supplies `{serves}`, and `{id}` serves `{service}`"))),
            (&["standbys"], standbys.filter(|_| !is_postgres).map(|_| format!("PostgreSQL alone has standbys, and `{id}` serves `{service}`"))),
            (&["standbys"], standbys.and(volume.as_ref()).map(|volume| format!("each server keeps its data on a machine of its own, and `{volume}` stands on one. Leave out `standbys`, or `volume`"))),
        ]);
        let offering = hosted.iter().flat_map(|offering| offering.check(&at.key("hosted")));
        let replication = standbys.iter().flat_map(|standbys| standbys.check(&at.key("standbys")));
        let configured = is_postgres.then_some(settings).into_iter().flat_map(|settings| postgres::check_settings(at.key("settings"), settings));
        refused.chain(offering).chain(replication).chain(configured).collect()
    }
}

#[record(Copy)]
#[schemars(description = "PostgreSQL servers that repeat every change of the writer, the one server that apps write to. Each holds all of its data, on a machine of its own.")]
pub struct Standbys {
    #[schemars(description = "Number of standbys. The instance takes one machine more, for the writer.")]
    pub count: NonZero<u16>,
    #[schemars(description = "Standbys that must have a commit on disk before the app hears that it succeeded, up to `count`. Defaults to 0, where no commit waits and the last ones can be \
        lost with the writer. From 1 on, losing the writer loses no such commit, but writes wait while fewer standbys answer. State fewer than `count`, so that one can fail without stopping them.")]
    pub synchronous: u16 = 0,
    #[schemars(description = "How a standby takes the place of a lost writer. Defaults to `lossless` with `synchronous`, and to `manual` without it.")]
    pub failover: Option<Failover> = None,
}

impl Standbys {
    #[must_use]
    pub fn servers(&self) -> NonZero<usize> { NonZero::<usize>::from(self.count).saturating_add(1) }

    #[must_use]
    pub fn failover(&self) -> Failover {
        self.failover.unwrap_or(match self.synchronous {
            0 => Failover::Manual,
            _ => Failover::Lossless,
        })
    }

    fn check(&self, at: &Site) -> impl Iterator<Item = Refusal> + use<> {
        let Self { count, synchronous, failover } = self;
        let is_unprovable = *synchronous == 0 && *failover == Some(Failover::Lossless);
        at.faults([
            (&["synchronous"], (*synchronous > count.get()).then(|| format!("a commit cannot wait for {synchronous} standbys where the `count` is {count}"))),
            (
                &["failover"],
                is_unprovable.then(|| "no commit waits for a standby here, so none can prove that it has them all. State `synchronous`, or the `maxLag` whose commits may be lost".to_owned()),
            ),
        ])
    }
}

#[record(Copy)]
#[schemars(description = "How a standby takes the place of a lost writer. None does before the former writer is certain to write no more.")]
pub enum Failover {
    #[schemars(description = "Wait for a person to choose. The database takes no writes until then.")]
    Manual,
    #[schemars(description = "Let the controller promote a standby that has every commit an app was told of. It takes `synchronous`. While too few standbys answer to prove that, a person chooses.")]
    Lossless,
    #[schemars(description = "Let the controller promote the standby that has the most, unless it lacks more of the write-ahead log (WAL) than this, such as `16 MB`. The commits it lacks are lost. \
        What the writer wrote after its last known position is lost too, and this size does not count it.")]
    MaxLag(Size),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceHost<'document> {
    Machines(Option<&'document Place>),
    Provider(&'document HostedService),
}

impl<'document> ServiceHost<'document> {
    #[must_use]
    pub const fn provider(self) -> Option<&'document HostedService> {
        match self {
            Self::Provider(offering) => Some(offering),
            Self::Machines(_) => None,
        }
    }
}

// --- [PLACEMENT]

#[record]
#[schemars(description = "Placement rule for a workload or service instance, including where it can run, its replica count and process size.", transform = builder(&["workload"]))]
pub struct Place {
    #[schemars(description = "App, process, container, daemon, volume, named instance, or resource category to place. The `on` of an app holds for each of its processes, tasks included, whose own \
        rule states none. Its other fields count and size its only process. A volume without a rule goes where the rules of the programs that mount it agree.")]
    pub workload: Workload,
    #[schemars(description = "Eligible machines and machine pools, or one cluster for a process or a volume. Omit to use every machine in the environment that is reserved for nothing else, and \
        its machine pools for a continuous process that keeps no data on a machine. An instance with `hosted` takes no machine. One with `standbys` takes one more than their `count`.")]
    #[schemars(with = "Option<Either<Either<MachineReference, Id<{ Kind::Cluster }>>, Vec<Either<MachineReference, Id<{ Kind::Cluster }>>>>>")]
    pub on: Option<ComputeTargets> = None,
    #[schemars(description = "Copies of a continuous process, as a count or as a range that follows its use. Defaults to 1. Other workloads support one copy, and a PostgreSQL \
        instance has `standbys`. Hosted services manage their own replicas.")]
    pub replicas: Replicas = Replicas::default(),
    #[schemars(description = "Memory requested and limited per replica of a process here. Omit to use what the process states for every environment.")]
    pub memory: Option<Size> = None,
    #[schemars(description = "CPUs requested and limited per replica of a process here. Omit to use what the process states for every environment.")]
    pub cpus: Option<Cpus> = None,
    #[schemars(description = "GPUs required per replica of a process here. Omit to use what the process states for every environment.")]
    pub gpus: Option<NonZero<u16>> = None,
    #[schemars(description = "Existing Kubernetes service in the namespace that leads to this process from now on. The engine changes nothing of it but the pods it selects, \
        and gives it back once the process or this field leaves.")]
    pub service: Option<Name> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::From, crate::Rewrite)]
#[serde(untagged)]
pub enum ComputeTargets {
    Machines(NEVec<MachineReference>),
    Cluster(Id<{ Kind::Cluster }>),
}

impl ComputeTargets {
    pub fn addresses(&self) -> impl Iterator<Item = Address> {
        let (machines, cluster) = match self {
            Self::Machines(machines) => (Some(machines), None),
            Self::Cluster(cluster) => (None, Some(cluster)),
        };
        machines.into_iter().flatten().map(Address::from).chain(cluster.map(Address::from))
    }
}

impl<'de> Deserialize<'de> for ComputeTargets {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let targets: NEVec<Address> = OneOrMore::deserialize_as(deserializer)?;
        let read = match targets.as_ref().as_slice() {
            [cluster] if cluster.kind() == Kind::Cluster => Id::try_from(cluster).map(Self::Cluster),
            _ if targets.iter().any(|target| target.kind() == Kind::Cluster) => Err(InvalidValue::withheld("a list of machines and machine pools, or one cluster")),
            _ => targets.nonempty_iter().map(MachineReference::try_from).collect::<Result<_, _>>().map(Self::Machines),
        };
        read.map_err(Error::custom)
    }
}

#[record(PartialOrd, Ord, derive_more::Display, derive_more::From)]
#[serde(untagged, expecting = "expected a declared app, process, container, daemon, volume or instance, or a service category")]
#[schemars(inline)]
pub enum Workload {
    #[from]
    #[display("`{_0}`")]
    Service(ResourceKind),
    #[display("`{_0}`")]
    Declared(#[schemars(transform = Annotation::Reference(vec!["app", "process", "container", "daemon", "instance", "volume"]))] Address),
}

impl Workload {
    #[must_use]
    pub const fn declared(&self) -> Option<&Address> {
        match self {
            Self::Declared(address) => Some(address),
            Self::Service(_) => None,
        }
    }
}

impl<T> From<T> for Workload
where Address: From<T>
{
    fn from(value: T) -> Self { Self::Declared(value.into()) }
}

// --- [REPLICAS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema, derive_more::From, crate::Rewrite)]
#[serde(rename_all = "camelCase")]
#[schemars(description = "Number of copies, `each` for one on every eligible machine, or a range that follows the use of the process.")]
pub enum Replicas {
    Each,
    #[schemars(transform = builder(&["min", "max", "targets"]))]
    Autoscale(Policy<Duration>),
    #[from]
    #[serde(untagged)]
    Count(NonZero<u16>),
}

const impl Default for Replicas {
    fn default() -> Self { Self::Count(NonZero::<u16>::MIN) }
}

impl<'de> Deserialize<'de> for Replicas {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        enum Declared {
            Each,
            Autoscale(Policy<Duration>),
        }

        impl From<Declared> for Replicas {
            fn from(value: Declared) -> Self {
                match value {
                    Declared::Each => Self::Each,
                    Declared::Autoscale(autoscale) => Self::Autoscale(autoscale),
                }
            }
        }

        UntaggedEnumVisitor::new()
            .expecting("a count above zero, `each`, or `autoscale` with a range and its targets")
            .u64(|count| NonZero::deserialize(count.into_deserializer()).map(Self::Count))
            .string(|word| Declared::deserialize(word.into_deserializer()).map(Self::from))
            .map(|range| range.deserialize::<Declared>().map(Self::from))
            .deserialize(deserializer)
    }
}
