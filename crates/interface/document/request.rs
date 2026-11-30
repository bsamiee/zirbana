use core::num::NonZero;
use std::borrow::Cow;

use nutype::nutype;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::{self, Error as _, IntoDeserializer as _, MapAccess, Unexpected};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Value, json};
use serde_with::{DeserializeFromStr, SerializeDisplay, serde_as};
use strum::VariantArray as _;
use url::{Host, Url};

use crate::decode::{described, unhonored};
use crate::postgres::Postgres;
use crate::tagged::ExternallyTagged;
use crate::{By, Category, Days, Duration, Field, Form, HttpPath, Key, Name, Owner, Refusal, Role, Rule, Subject, Tagged};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BucketOption {
    Public,
    Expire,
    Lock,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const RETENTION: Duration = Duration::from_secs(NonZero::new(7 * 86_400).unwrap());

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, JsonSchema, strum::EnumDiscriminants)]
#[schemars(description = "A share of a part an app requests: unnamed, it is private to its app, and a named bucket or queue belongs to the \
    backend.")]
#[schemars(rename_all = "lowercase", transform = worded)]
#[strum_discriminants(name(RequestTag), vis(pub(crate)), derive(Deserialize, strum::IntoStaticStr))]
#[strum_discriminants(serde(rename_all = "lowercase", variant_identifier), strum(serialize_all = "lowercase"))]
pub enum Request {
    #[schemars(description = "A PostgreSQL database.")]
    #[schemars(transform = Role::Builder { name: "postgres", module: "zirbana", positional: vec![] })]
    Postgres(Postgres),
    #[schemars(description = "A bucket of object storage, with how its objects are served and kept, which the backend owns where it states a name \
        and every app that passes it shares, and its app alone holds otherwise.")]
    #[schemars(transform = Role::Builder { name: "bucket", module: "zirbana", positional: vec!["name"] })]
    Bucket(Objects),
    #[schemars(description = "Key prefix on the server every app's cache shares, its keys evicted at any time, and pub/sub on its channels.")]
    #[schemars(transform = Role::Builder { name: "cache", module: "zirbana", positional: vec![] })]
    Cache,
    #[schemars(description = "Key-value data kept until its time passes or a client deletes it, never evicted, sessions and locks among it.")]
    #[schemars(transform = Role::Builder { name: "kv", module: "zirbana", positional: vec![] })]
    Kv,
    #[schemars(description = "A stream, with how long it keeps an entry no group read.")]
    #[schemars(transform = Role::Builder { name: "stream", module: "zirbana", positional: vec![] })]
    Stream(Stream),
    #[schemars(description = "A queue, which the backend owns where it states a name and every app that passes it sends to, and its app alone \
        holds and receives otherwise.")]
    #[schemars(transform = Role::Builder { name: "queue", module: "zirbana", positional: vec!["name"] })]
    Queue(Queue),
    #[schemars(description = "A queue the backend owns, which this app alone receives and works, every other app naming it sending to it.")]
    #[schemars(transform = Role::Builder { name: "receive", module: "zirbana", positional: vec!["queue"] })]
    Receive(Receive),
    #[schemars(description = "The environment's directory, in the protocol roles this app holds: a resource server whose tokens it checks, and a \
        sign-in client where it states one.")]
    #[schemars(transform = Role::Builder { name: "identity", module: "zirbana", positional: vec![] })]
    Identity(Identity),
}

impl<'de> Tagged<'de> for Request {
    const EXPECTED: &'static str = "a request: `cache`, `kv`, or `queue`, or one key of `postgres`, `bucket`, `stream`, `queue`, `receive`, or `identity` holding its fields";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: de::Error {
        match RequestTag::deserialize(word.into_deserializer())? {
            RequestTag::Cache => Ok(Self::Cache),
            RequestTag::Kv => Ok(Self::Kv),
            RequestTag::Queue => Ok(Self::Queue(Queue::default())),
            RequestTag::Postgres | RequestTag::Bucket | RequestTag::Stream | RequestTag::Receive | RequestTag::Identity => Err(E::invalid_type(Unexpected::Str(word), &Self::EXPECTED)),
        }
    }

    fn entries<A>(mut map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        match map.next_key::<RequestTag>()?.ok_or_else(|| A::Error::invalid_length(0, &Self::EXPECTED))? {
            RequestTag::Postgres => map.next_value().map(Self::Postgres),
            RequestTag::Queue => map.next_value().map(Self::Queue),
            RequestTag::Bucket => map.next_value().map(Self::Bucket),
            RequestTag::Stream => map.next_value().map(Self::Stream),
            RequestTag::Receive => map.next_value().map(Self::Receive),
            RequestTag::Identity => map.next_value().map(Self::Identity),
            RequestTag::Cache | RequestTag::Kv => Err(A::Error::invalid_type(Unexpected::Map, &Self::EXPECTED)),
        }
    }
}

impl Serialize for Request {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        let tag: &'static str = RequestTag::from(self).into();
        match self {
            Self::Cache | Self::Kv => tag.serialize(serializer),
            Self::Queue(queue) if *queue == Queue::default() => tag.serialize(serializer),
            Self::Queue(fields) => serializer.collect_map([(tag, fields)]),
            Self::Postgres(fields) => serializer.collect_map([(tag, fields)]),
            Self::Bucket(fields) => serializer.collect_map([(tag, fields)]),
            Self::Stream(fields) => serializer.collect_map([(tag, fields)]),
            Self::Receive(fields) => serializer.collect_map([(tag, fields)]),
            Self::Identity(fields) => serializer.collect_map([(tag, fields)]),
        }
    }
}

impl From<&Request> for Category {
    fn from(value: &Request) -> Self {
        match value {
            Request::Postgres(_) => Self::RelationalDatabase,
            Request::Bucket(_) => Self::ObjectStorage,
            Request::Cache => Self::Cache,
            Request::Kv => Self::KeyValue,
            Request::Stream(_) => Self::Stream,
            Request::Queue(_) | Request::Receive(_) => Self::Queue,
            Request::Identity(_) => Self::Identity,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "A bucket an app requests by its name, or by how its objects are served and kept, each option set with the engine's admin \
    key and held by every form of object storage.")]
#[serde(default, deny_unknown_fields)]
pub struct Objects {
    #[schemars(description = "Name of the bucket, under which the backend owns it.")]
    #[schemars(with = "Name")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<Name> = None,
    #[schemars(description = "Whether anyone reads each object without signing, a listing and every write staying signed: `false` unless stated.")]
    #[schemars(transform = holding(BucketOption::Public))]
    #[serde(skip_serializing_if = "core::ops::Not::not")]
    pub public: bool = false,
    #[schemars(description = "Time in whole days after which an object expires: never unless stated.")]
    #[schemars(transform = holding(BucketOption::Expire))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expire: Option<Days> = None,
    #[schemars(description = "Whether no app key deletes, hides, or replaces what a key shows, from its first write until `expire` removes it: \
        `false` unless stated.")]
    #[schemars(transform = holding(BucketOption::Lock))]
    #[serde(skip_serializing_if = "core::ops::Not::not")]
    pub lock: bool = false,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "How long a stream keeps an entry no group read, each send trimming by it.")]
#[serde(default, deny_unknown_fields)]
pub struct Stream {
    #[schemars(description = "How long an entry no group read is kept: 7 days unless stated.")]
    #[serde(skip_serializing_if = "retained")]
    pub retention: Duration = RETENTION,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, JsonSchema)]
#[schemars(description = "A queue an app requests by its name, its retention, its database, or more, each stated with a value: the backend's where \
    it states a name, and its app's alone otherwise.")]
#[schemars(default, deny_unknown_fields, extend("minProperties" = 1, "not" = { "required": ["name", "database"] }))]
pub struct Queue {
    #[schemars(description = "Name of the queue, under which the backend owns it.")]
    #[schemars(with = "Name")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<Name> = None,
    #[schemars(description = "How long finished and dead work is kept: 7 days unless stated.")]
    #[serde(skip_serializing_if = "retained")]
    pub retention: Duration = RETENTION,
    #[schemars(description = "The PostgreSQL request of its app its work commits in, where it holds several, which a builder takes as that \
        request's value and prints as its key: a private queue's alone, since a named queue's receiver states its own.")]
    #[schemars(with = "Key", transform = Role::Key("needs"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database: Option<Key> = None,
}

impl<'de> Deserialize<'de> for Queue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: Deserializer<'de> {
        let homed = |name| D::Error::custom(unhonored(Subject::Owner(Owner::Backend { name }), Field::Database, By::Homed, &Subject::Backend));
        match Stated::deserialize(deserializer)? {
            Stated { name: None, retention: None, database: None } => Err(D::Error::custom(Refusal::Value { rule: Rule::Queue, found: "{}".into() })),
            Stated { name: Some(name), retention: _, database: Some(_) } => Err(homed(name)),
            Stated { name, retention: Some(retention), database } => Ok(Self { name, retention, database }),
            Stated { name, retention: None, database } => Ok(Self { name, database, .. }),
        }
    }
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "A named queue an app receives, as the backend's queue value prints it, and the PostgreSQL request of its own its work \
    commits in.")]
#[serde(deny_unknown_fields)]
pub struct Receive {
    #[schemars(description = "The queue, as `needs` prints its value.")]
    #[serde_as(deserialize_as = "ExternallyTagged<Named>")]
    pub queue: Named,
    #[schemars(description = "The PostgreSQL request of this app its work commits in, where it holds several, which a builder takes as that \
        request's value and prints as its key.")]
    #[schemars(transform = Role::Key("needs"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database: Option<Key> = None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named {
    pub name: Name,
    pub retention: Duration,
}

impl JsonSchema for Named {
    fn inline_schema() -> bool { true }

    fn schema_name() -> Cow<'static, str> { "Named".into() }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let mut queue = generator.subschema_for::<Queue>();
        queue.insert("required".to_owned(), json!(["name"]));
        json_schema!({ "type": "object", "properties": { "queue": queue }, "required": ["queue"], "additionalProperties": false })
    }
}

impl<'de> Tagged<'de> for Named {
    const EXPECTED: &'static str = "a named queue, one key `queue` holding its `name`";

    fn entries<A>(map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        match Request::entries(map)? {
            Request::Queue(Queue { name: Some(name), retention, database: _ }) => Ok(Self { name, retention }),
            Request::Queue(Queue { name: None, retention: _, database: _ }) => Err(A::Error::missing_field("name")),
            Request::Postgres(_) | Request::Bucket(_) | Request::Cache | Request::Kv | Request::Stream(_) | Request::Receive(_) | Request::Identity(_) =>
                Err(A::Error::invalid_type(Unexpected::Map, &Self::EXPECTED)),
        }
    }
}

impl Serialize for Named {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        Request::Queue(Queue { name: Some(self.name.clone()), retention: self.retention, database: None }).serialize(serializer)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "The roles an app holds at its environment's directory beside a resource server's, each stated by its field.")]
#[serde(default, deny_unknown_fields)]
pub struct Identity {
    #[schemars(description = "Path of the app's sign-in callback, which makes it a sign-in client, confidential on an app with a process and \
        public with PKCE on a `files` app.")]
    #[schemars(with = "Option<String>")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub callback: Option<HttpPath> = None,
    #[schemars(description = "Redirects of a native client, given a client of its own where it lists one: none unless stated.")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub native: Vec<Redirect> = Vec::new(),
}

#[nutype(
    validate(with = redirected, error = Refusal),
    derive(Debug, Clone, PartialEq, Eq, AsRef, Display, FromStr),
    derive_unchecked(DeserializeFromStr, SerializeDisplay)
)]
pub struct Redirect(String);

described! {
    Redirect => "A redirect of a native client: an absolute URI of its own scheme or of `https`, or of `http` to `localhost` or a loopback address.",
}

// --- [CODECS] --------------------------------------------------------------------------

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Stated {
    #[serde(deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize")]
    name: Option<Name>,
    #[serde(deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize")]
    retention: Option<Duration>,
    #[serde(deserialize_with = "serde_with::rust::unwrap_or_skip::deserialize")]
    database: Option<Key>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub const fn holds(form: Form) -> &'static [BucketOption] {
    match form {
        Form::CloudflareR2 => &[BucketOption::Public, BucketOption::Expire, BucketOption::Lock],
        Form::DopplerProject => &[],
    }
}

#[must_use]
pub const fn shared(request: &Request) -> Option<&Name> {
    match request {
        Request::Queue(Queue { name: Some(name), retention: _, database: _ })
        | Request::Receive(Receive { queue: Named { name, retention: _ }, database: _ })
        | Request::Bucket(Objects { name: Some(name), public: _, expire: _, lock: _ }) => Some(name),
        Request::Queue(Queue { name: None, retention: _, database: _ })
        | Request::Bucket(Objects { name: None, public: _, expire: _, lock: _ })
        | Request::Postgres(_)
        | Request::Cache
        | Request::Kv
        | Request::Stream(_)
        | Request::Identity(_) => None,
    }
}

#[cfg_attr(dylint_lib = "rasm_lints", expect(untyped_json_access, reason = "A transform adds a form to the JSON Schema schemars derives, which no struct states"))]
fn worded(schema: &mut Schema) {
    if let Some(Value::Array(forms)) = schema.get_mut("oneOf") {
        forms.push(json!({ "description": "A queue its app alone holds, kept at its default retention.", "type": "string", "const": "queue" }));
    }
}

fn retained(retention: &Duration) -> bool { *retention == RETENTION }

fn holding(option: BucketOption) -> Role<'static> {
    let held = Form::VARIANTS.iter().copied().filter(|form| holds(*form).contains(&option));
    Role::Forms(held.collect())
}

fn redirected(uri: &str) -> Result<(), Refusal> {
    let refused = || Refusal::Value { rule: Rule::Redirect, found: uri.to_owned() };
    let parsed = Url::parse(uri).map_err(|_| refused())?;
    match (parsed.scheme(), parsed.host()) {
        ("http", Some(Host::Domain("localhost"))) => Ok(()),
        ("http", Some(Host::Ipv4(address))) if address.is_loopback() => Ok(()),
        ("http", Some(Host::Ipv6(address))) if address.is_loopback() => Ok(()),
        ("http", Some(Host::Domain(_) | Host::Ipv4(_) | Host::Ipv6(_)) | None) => Err(refused()),
        (_, _) => Ok(()),
    }
}
