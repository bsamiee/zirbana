use core::fmt;
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::BTreeSet;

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
use crate::errors::{By, Field, Refusal, Row, Subject};
use crate::names::{Name, VariableName};
use crate::project::{Index, Lookup, duplicates};
use crate::provider::{aws, azure, digitalocean, google};
use crate::reference::{Id, Kind, Owner, ProcessReference};
use crate::resource::queue::Named;
use crate::resource::{Request, shared};
use crate::schema::{Annotation, builder};

// --- [MODULES] -------------------------------------------------------------------------

pub mod self_hosted;

// --- [TYPES] ---------------------------------------------------------------------------

#[expect(clippy::module_name_repetitions, reason = "`Kind` alone names what an identity refers to")]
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema, derive_more::Display)]
#[schemars(description = "Part a request names by its builder's word, passed uncalled.\n\nAn instance runs one, and a place row places the \
    instance its requests derive. A queue is none, since its share sits on PostgreSQL.")]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Part {
    #[schemars(description = "PostgreSQL.")]
    Postgres,
    #[schemars(description = "Object storage.")]
    Bucket,
    #[schemars(description = "A cache.")]
    Cache,
    #[schemars(description = "Key-value data kept and never evicted.")]
    Kv,
    #[schemars(description = "A stream.")]
    Stream,
    #[schemars(description = "The environment's directory, which signs its users in.")]
    Identity,
}

impl ServiceKind {
    #[must_use]
    pub const fn server(self) -> Self {
        match self {
            Self::Queue | Self::Stream => Self::RelationalDatabase,
            Self::RelationalDatabase | Self::ObjectStorage | Self::Cache | Self::KeyValue | Self::Identity | Self::ReverseProxy | Self::Process => self,
        }
    }
}

impl From<Part> for ServiceKind {
    fn from(value: Part) -> Self {
        match value {
            Part::Postgres => Self::RelationalDatabase,
            Part::Bucket => Self::ObjectStorage,
            Part::Cache => Self::Cache,
            Part::Kv => Self::KeyValue,
            Part::Stream => Self::Stream,
            Part::Identity => Self::Identity,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display(rename_all = "kebab-case")]
pub enum Slot {
    SecretStore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Served {
    #[display("{_0}")]
    Kind(ServiceKind),
    #[display("{_0}")]
    Slot(Slot),
}

// --- [HOSTED]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[schemars(description = "A hosted service selected for an app resource or backend slot. Each regional service names the scope of its own provider.")]
pub enum Form {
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
    #[schemars(transform = builder(&[]))]
    AwsObjectStorage(aws::ObjectStorage),
    #[serde(rename = "digitalocean.spaces")]
    #[schemars(transform = builder(&[]))]
    DigitaloceanSpaces(digitalocean::Spaces),
    #[serde(rename = "cloudflare.r2")]
    #[schemars(description = "Cloudflare R2 for app object storage.", transform = builder(&[]))]
    CloudflareR2,
    #[serde(rename = "doppler.project")]
    #[schemars(description = "A Doppler project named for the backend with one config per environment.", transform = builder(&[]))]
    DopplerProject,
}

impl Form {
    #[must_use]
    pub const fn serves(&self) -> Served {
        match self {
            Self::AwsRds(_) | Self::AzurePostgres(_) | Self::GoogleCloudSql(_) | Self::DigitaloceanPostgres(_) => Served::Kind(ServiceKind::RelationalDatabase),
            Self::AwsObjectStorage(_) | Self::DigitaloceanSpaces(_) | Self::CloudflareR2 => Served::Kind(ServiceKind::ObjectStorage),
            Self::DopplerProject => Served::Slot(Slot::SecretStore),
        }
    }

    #[must_use]
    pub const fn credential_scope(&self) -> Option<&VariableName> {
        match self {
            Self::AwsRds(aws::Rds { credential, .. })
            | Self::AzurePostgres(azure::FlexibleServer { credential, .. })
            | Self::GoogleCloudSql(google::CloudSql { credential, .. })
            | Self::DigitaloceanPostgres(digitalocean::Postgres { credential, .. })
            | Self::AwsObjectStorage(aws::ObjectStorage { credential, .. })
            | Self::DigitaloceanSpaces(digitalocean::Spaces { credential, .. }) => credential.as_ref(),
            Self::CloudflareR2 | Self::DopplerProject => None,
        }
    }
}

impl fmt::Display for Form {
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
#[schemars(description = "An instance a writer names, for a part that needs its own values.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "instance", module: "zirbana", positional: vec!["part", "id"] })]
pub struct Instance {
    #[schemars(description = "Part it runs, by the word of its request's builder.")]
    #[schemars(transform = Annotation::Uncalled(&Request::schema_name()))]
    pub part: Part,
    #[schemars(description = "Identity of this instance: `instance:` and the name its writer chose, its part no part of it.")]
    #[schemars(transform = Annotation::Identity)]
    pub id: Id<{ Kind::Instance }>,
    #[schemars(description = "Major version it holds or raises, the one place a writer names a version, which a hosted form serves where its \
        vendor serves it.")]
    pub major: Option<NonZero<u16>> = None,
    #[schemars(description = "Apps and named queues whose shares sit on it, taken from the first instance of its member: every app unless stated.")]
    #[schemars(with = "Option<Vec<Serve>>", length(min = 1))]
    #[serde_as(deserialize_as = "Option<crate::decoding::Distinct>")]
    pub serves: Option<NEVec<Serve>> = None,
    #[schemars(description = "Method of the move a change of its machine or form takes, in place of the method the plan derives.")]
    pub r#move: Option<Move> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, JsonSchema)]
#[schemars(description = "What an instance serves: an app by its identity, or a named queue as `needs` prints it.\n\nIts schema sits inline in \
    `serves`, so that a builder takes an app where its identity is printed.")]
#[schemars(inline)]
pub enum Serve {
    #[schemars(description = "A queue the backend owns, as `needs` prints it.")]
    #[schemars(untagged)]
    Queue(#[schemars(with = "Named")] Name),
    #[schemars(description = "An app, by its identity.")]
    #[schemars(untagged)]
    App(Id<{ Kind::App }>),
}

impl<'de> Tagged<'de> for Serve {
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

impl<'de> Deserialize<'de> for Serve {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: Deserializer<'de> {
        ExternallyTagged::<Self>::deserialize_as(deserializer)
    }
}

impl Serialize for Serve {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::App(app) => app.serialize(serializer),
            Self::Queue(name) => Named::new(name.clone()).serialize(serializer),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema, derive_more::Display)]
#[schemars(description = "How a stateful instance moves to another machine or form, from the closed set a writer states one from.")]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Move {
    #[schemars(description = "A physical standby of the source, promoted.")]
    Physical,
    #[schemars(description = "Logical replication from the source.")]
    Logical,
    #[schemars(description = "A copy of the source taken while its writes are fenced.")]
    Copy,
    #[schemars(description = "The target vendor's import, which carries what its vendor carries and states each kind of record it loses.")]
    Import,
}

// --- [PLACEMENT]

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Where a thing of an environment runs, and how many copies run.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "place", module: "zirbana", positional: vec!["thing"] })]
pub struct Place {
    #[schemars(description = "What it places: a process of an app, a container, a daemon, an instance, or a part's builder passed uncalled for its \
        derived instance.")]
    #[serde_as(deserialize_as = "ExternallyTagged<Thing>")]
    pub thing: Thing,
    #[schemars(description = "Where it runs, a hard constraint: a machine of its environment, a list of them, or a hosted form of the thing's \
        category, every machine of its environment unless stated.")]
    #[serde_as(deserialize_as = "Option<ExternallyTagged<On>>")]
    #[serde(default)]
    pub on: Option<On> = None,
    #[schemars(description = "How many copies run in all, a stateful instance's primary and its standbys: one on each machine `on` counts unless \
        stated.")]
    pub replicas: Option<NonZero<u16>> = None,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, derive_more::Display)]
#[serde(untagged)]
pub enum Thing {
    #[display("{_0}")]
    Process(ProcessReference),
    #[display("`{_0}`")]
    Container(Id<{ Kind::Container }>),
    #[display("`{_0}`")]
    Daemon(Id<{ Kind::Daemon }>),
    #[display("`{_0}`")]
    Instance(Id<{ Kind::Instance }>),
    #[display("`{_0}`")]
    Part(Part),
}

impl JsonSchema for Thing {
    fn inline_schema() -> bool { true }

    fn schema_name() -> Cow<'static, str> { "Thing".into() }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let mut part = generator.subschema_for::<Part>();
        Annotation::Uncalled(&Request::schema_name()).transform(&mut part);
        let process = generator.subschema_for::<ProcessReference>();
        let (container, daemon, instance) =
            (generator.subschema_for::<Id<{ Kind::Container }>>(), generator.subschema_for::<Id<{ Kind::Daemon }>>(), generator.subschema_for::<Id<{ Kind::Instance }>>());
        json_schema!({ "anyOf": [process, container, daemon, instance, part] })
    }
}

impl<'de> Tagged<'de> for Thing {
    const EXPECTED: &'static str = "a process, one object of `app` and `process`, the identity of a container, a daemon, or an instance, or a part's word";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: Error {
        match word.split_once(':').map(|(kind, name)| (kind.parse::<Kind>(), name)) {
            Some((Ok(Kind::Container), name)) => Id::parse_name(name).map(Self::Container).map_err(E::custom),
            Some((Ok(Kind::Daemon), name)) => Id::parse_name(name).map(Self::Daemon).map_err(E::custom),
            Some((Ok(Kind::Instance), name)) => Id::parse_name(name).map(Self::Instance).map_err(E::custom),
            Some((Ok(Kind::App | Kind::Machine | Kind::Environment) | Err(_), _)) => Err(E::invalid_value(Unexpected::Str(word), &Self::EXPECTED)),
            None => Part::deserialize(word.into_deserializer()).map(Self::Part),
        }
    }

    fn entries<A>(map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        ProcessReference::deserialize(MapAccessDeserializer::new(map)).map(Self::Process)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum On {
    Machines(NEVec<Id<{ Kind::Machine }>>),
    Form(Form),
}

impl JsonSchema for On {
    fn inline_schema() -> bool { true }

    fn schema_name() -> Cow<'static, str> { "On".into() }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let (machine, form) = (generator.subschema_for::<Id<{ Kind::Machine }>>(), generator.subschema_for::<Form>());
        json_schema!({ "anyOf": [machine, { "type": "array", "items": machine, "minItems": 1 }, form] })
    }
}

impl<'de> Tagged<'de> for On {
    const EXPECTED: &'static str = "a machine's identity, a list of at least one, or a hosted form";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: Error {
        match word.parse::<Id<{ Kind::Machine }>>() {
            Ok(machine) => Ok(Self::Machines(NEVec::new(machine))),
            Err(refused) => match Form::deserialize(word.into_deserializer()) {
                Ok(form) => Ok(Self::Form(form)),
                Err(value::Error { .. }) => Err(E::custom(refused)),
            },
        }
    }

    fn entries<A>(map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        Form::deserialize(MapAccessDeserializer::new(map)).map(Self::Form)
    }

    fn items<A>(seq: A) -> Result<Self, A::Error>
    where A: SeqAccess<'de> {
        crate::decoding::Distinct::deserialize_as(SeqAccessDeserializer::new(seq)).map(Self::Machines)
    }
}

// --- [FINDINGS]

pub(crate) struct Findings {
    pub(crate) serving: Vec<Refusal>,
    pub(crate) placing: Vec<Refusal>,
    pub(crate) repeated: Vec<Refusal>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn check(environment: &Environment, apps: &[App], declared: &Index<'_, Id<{ Kind::App }>, App>) -> Findings {
    let within = Subject::from(&environment.id);
    let queues = |running: &dyn Fn(&App) -> bool| {
        let requests = apps.iter().filter(|app| running(app)).flat_map(|app| app.needs.values());
        requests.filter(|request| request.queue_role().is_some()).filter_map(shared).collect::<BTreeSet<_>>()
    };
    let (declared_queues, running_queues) = (queues(&|_| true), queues(&|app| environment.runs(&app.id)));
    let served = environment.instances.iter().flat_map(|instance| instance.serves.iter().flatten().collect::<BTreeSet<_>>().into_iter().map(move |serve| (instance, serve)));
    let serving = served.filter_map(|(instance, serve)| {
        let subject = Subject::from(&instance.id);
        match serve {
            Serve::App(app) => environment.app(declared, &subject, app).err(),
            Serve::Queue(name) => (!running_queues.contains(name)).then(|| {
                let scope = if declared_queues.contains(name) { within.clone() } else { Subject::Backend };
                Refusal::Unresolved { subject, names: Subject::Owner(Owner::Backend { name: name.clone() }), within: Box::new(scope) }
            }),
        }
    });
    let containers = Index::new(environment.containers.iter().map(|container| (&container.id, container)));
    let instances = Index::new(environment.instances.iter().map(|instance| (&instance.id, instance)));
    let daemons = environment.daemons.iter().map(|daemon| &daemon.id).collect::<BTreeSet<_>>();
    let machines = environment.machines.iter().map(|machine| &machine.id).collect::<BTreeSet<_>>();
    let placing = environment.place.iter().flat_map(|Place { thing, on, replicas: _ }| {
        let row = Subject::from(Row::Place { thing: thing.clone() });
        let lacked = |absent: Subject| Refusal::Unresolved { subject: row.clone(), names: absent, within: Box::new(within.clone()) };
        let (missing, kind) = match thing {
            Thing::Process(reference) => (environment.process(declared, row.clone(), reference).err(), None),
            Thing::Container(id) if matches!(containers.get(id), Lookup::Missing) => (Some(lacked(Subject::from(id))), None),
            Thing::Daemon(id) if !daemons.contains(id) => (Some(lacked(Subject::from(id))), None),
            Thing::Container(_) | Thing::Daemon(_) => (None, None),
            Thing::Instance(id) => match instances.get(id) {
                Lookup::Missing => (Some(lacked(Subject::from(id))), None),
                Lookup::Ambiguous => (None, None),
                Lookup::Found(instance) => (None, Some(ServiceKind::from(instance.part))),
            },
            Thing::Part(part) => (None, Some(ServiceKind::from(*part))),
        };
        let stated = match on {
            Some(On::Machines(stated)) => stated.iter().collect::<BTreeSet<_>>(),
            Some(On::Form(_)) | None => BTreeSet::new(),
        };
        let outside = stated.into_iter().filter(|&machine| !machines.contains(machine)).map(|machine| lacked(Subject::from(machine)));
        let service = kind.map(|kind| Served::Kind(kind.server()));
        let unheld = match (on, thing, service) {
            (Some(On::Form(_)), Thing::Instance(_), None) => None,
            (Some(On::Form(form)), _, placement) if placement != Some(form.serves()) => Some(form.clone()),
            (Some(On::Form(_) | On::Machines(_)) | None, _, _) => None,
        };
        let unheld = unheld.map(|form| Refusal::unhonored(row.clone(), Field::On, By::Form(Box::new(form)), &within));
        missing.into_iter().chain(outside).chain(unheld).collect::<Vec<_>>()
    });
    let (serving, placing) = (serving.collect(), placing.collect());
    let repeated = duplicates(environment.instances.iter().map(|instance| &instance.id), within.clone())
        .chain(duplicates(environment.place.iter().map(|row| Subject::from(Row::Place { thing: row.thing.clone() })), within.clone()))
        .collect();
    Findings { serving, placing, repeated }
}
