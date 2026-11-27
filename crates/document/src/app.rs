use core::iter;
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

use heck::AsShoutySnakeCase;
use nonempty_collections::{NEBTreeSet, NonEmptyIterator as _, nebts};
use oci_spec::distribution::Reference;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::{self, Error as _, IntoDeserializer as _, MapAccess, Unexpected};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use serde_with::{DeserializeAs, MapPreventDuplicates, serde_as};
use zirbana_catalog::{Base, Crate, Dotnet, Files, Package, Postgres, Property, SOURCE, SOURCE_DATE_EPOCH, Structure, interface};
use zirbana_types::{
    By, Category, Command, Days, Duration, ExternallyTagged, Field, HttpPath, Id, Key, Kind, Name, Origin, Owner, ProcessReference, Ready, Refusal, Role, Rule, Size, Stop, Subject, Tagged, Text,
    grouped, repeated, reserved,
};

use crate::duplicates;
use crate::local::referenced;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum SourceTag {
    Node,
    Python,
    Dotnet,
    Rust,
    Files,
    Image,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum RequestTag {
    Postgres,
    Bucket,
    Cache,
    Kv,
    Stream,
    Queue,
    Receive,
    Identity,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const ROOT_KEY: &str = "ZIRBANA_ROOT_KEY";

// --- [MODELS] --------------------------------------------------------------------------

// --- [APP]

#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "An app of a backend: its identity and source, the parts it needs, the settings it reads, and the processes it runs.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Role::Builder { name: "app", module: "zirbana", positional: vec!["id", "source"] })]
pub struct App {
    #[schemars(description = "Identity of this app: `app:` and the name its writer chose.")]
    #[schemars(transform = Role::Identity)]
    pub id: Id<{ Kind::App }>,
    #[schemars(description = "What the engine builds this app's image from.")]
    #[serde_as(deserialize_as = "ExternallyTagged<Source>")]
    pub source: Source,
    #[schemars(description = "Each share of a part this app requests, under the key its code reads it by.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, ExternallyTagged<Request>>")]
    #[serde(default)]
    pub needs: BTreeMap<Key, Request> = BTreeMap::new(),
    #[schemars(description = "Each setting this app reads, under its key.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    pub settings: BTreeMap<Key, Setting> = BTreeMap::new(),
    #[schemars(description = "Each process this app runs, by its name, each of which its builder returns with a reference that a place row and a \
        route print.")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    #[serde(default)]
    #[schemars(transform = Role::Attach(&ProcessReference::schema_name()))]
    pub processes: BTreeMap<Name, Process> = BTreeMap::new(),
}

// --- [SOURCES]

#[derive(Debug, PartialEq, Eq, JsonSchema)]
#[schemars(description = "What an app's image is built from: a project folder on a named base, a folder of files, or an image by digest.")]
#[schemars(rename_all = "lowercase")]
pub enum Source {
    #[schemars(description = "A folder served as it is.")]
    #[schemars(transform = Role::Builder { name: "files", module: "zirbana", positional: vec!["folder", "from"] })]
    Files(Files),
    #[schemars(description = "An image built by a consumer's own means.")]
    #[schemars(transform = Role::Builder { name: "image", module: "zirbana", positional: vec!["reference"] })]
    Image(Image),
    #[schemars(description = "A project folder the engine builds on its base.")]
    #[schemars(untagged)]
    Base(Base),
}

impl<'de> Tagged<'de> for Source {
    const EXPECTED: &'static str = "a source: one key of `node`, `python`, `dotnet`, `rust`, `files`, or `image`";

    fn entries<A>(mut map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        let form = map.next_key::<String>()?.ok_or_else(|| A::Error::invalid_length(0, &Self::EXPECTED))?;
        match SourceTag::deserialize(form.into_deserializer())? {
            SourceTag::Node => map.next_value().map(Base::Node).map(Self::Base),
            SourceTag::Python => map.next_value().map(Base::Python).map(Self::Base),
            SourceTag::Dotnet => map.next_value().map(Base::Dotnet).map(Self::Base),
            SourceTag::Rust => map.next_value().map(Base::Rust).map(Self::Base),
            SourceTag::Files => map.next_value().map(Self::Files),
            SourceTag::Image => map.next_value().map(Self::Image),
        }
    }
}

#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "An image a consumer builds by its own means, the one escape from the bases.")]
#[serde(deny_unknown_fields)]
pub struct Image {
    #[schemars(description = "The image, named by digest.")]
    #[schemars(with = "String")]
    #[serde_as(deserialize_as = "Pinned")]
    pub reference: Reference,
}

struct Pinned;

impl<'de> DeserializeAs<'de, Reference> for Pinned {
    fn deserialize_as<D>(deserializer: D) -> Result<Reference, D::Error>
    where D: Deserializer<'de> {
        let text = String::deserialize(deserializer)?;
        let reference = referenced(&text).map_err(D::Error::custom)?;
        let hexadecimal = reference.digest().and_then(|digest| digest.strip_prefix("sha256:"));
        let pinned = hexadecimal.is_some_and(|hexadecimal| hexadecimal.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')));
        if pinned { Ok(reference) } else { Err(D::Error::custom(Refusal::Value { rule: Rule::Reference, found: text })) }
    }
}

// --- [REQUESTS]

#[derive(Debug, PartialEq, Eq, JsonSchema)]
#[schemars(description = "A share of a part an app requests: unnamed, it is private to its app, and a named queue belongs to the backend.")]
#[schemars(rename_all = "lowercase", transform = worded)]
pub enum Request {
    #[schemars(description = "A PostgreSQL database.")]
    #[schemars(transform = Role::Builder { name: "postgres", module: "zirbana", positional: vec![] })]
    Postgres(Postgres),
    #[schemars(description = "A bucket of object storage, with how its objects are served and kept.")]
    #[schemars(transform = Role::Builder { name: "bucket", module: "zirbana", positional: vec![] })]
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

#[cfg_attr(dylint_lib = "rasm_lints", expect(untyped_json_access, reason = "A transform adds a form to the JSON Schema schemars derives, which no struct states"))]
fn worded(schema: &mut Schema) {
    if let Some(Value::Array(forms)) = schema.get_mut("oneOf") {
        forms.push(json!({ "description": "A queue its app alone holds, kept at its default retention.", "type": "string", "const": "queue" }));
    }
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
        let part = map.next_key::<String>()?.ok_or_else(|| A::Error::invalid_length(0, &Self::EXPECTED))?;
        match RequestTag::deserialize(part.into_deserializer())? {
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

#[derive(Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "How a bucket's objects are served and kept, each set with the engine's admin key and refused at planning by a form that \
    cannot honor it.")]
#[serde(default, deny_unknown_fields)]
pub struct Objects {
    #[schemars(description = "Whether anyone reads each object without signing, a listing and every write staying signed: `false` unless stated.")]
    pub public: bool = false,
    #[schemars(description = "Origins a browser reads and uploads from, each sent as one rule of `GET`, `HEAD`, `PUT`, and `POST`, where none \
        refuses every preflight: none unless stated.")]
    pub cors: Vec<Origin> = Vec::new(),
    #[schemars(description = "Time in whole days after which an object, and a noncurrent version, expires: never unless stated.")]
    pub expire: Option<Days> = None,
    #[schemars(description = "Whether the bucket keeps each version of an object, which once on stays on: `false` unless stated.")]
    pub versions: bool = false,
}

#[derive(Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "How long a stream keeps an entry no group read, each send trimming by it.")]
#[serde(default, deny_unknown_fields)]
pub struct Stream {
    #[schemars(description = "How long an entry no group read is kept: 7 days unless stated.")]
    pub retention: Duration = Duration::from_secs(const { NonZero::new(7 * 86_400).unwrap() }),
}

#[derive(Debug, Default, PartialEq, Eq, JsonSchema)]
#[schemars(description = "A queue an app requests by its name, its retention, its database, or more, each stated with a value: the backend's where \
    it states a name, and its app's alone otherwise.")]
#[schemars(default, deny_unknown_fields, extend("minProperties" = 1, "not" = { "required": ["name", "database"] }))]
pub struct Queue {
    #[schemars(description = "Name of the queue, under which the backend owns it.")]
    #[schemars(with = "Name")]
    pub name: Option<Name> = None,
    #[schemars(description = "How long finished and dead work is kept: 7 days unless stated.")]
    pub retention: Duration = Duration::from_secs(const { NonZero::new(7 * 86_400).unwrap() }),
    #[schemars(description = "The PostgreSQL request of its app its work commits in, where it holds several, which a builder takes as that \
        request's value and prints as its key: a private queue's alone, since a named queue's receiver states its own.")]
    #[schemars(with = "Key", transform = Role::Key("needs"))]
    pub database: Option<Key> = None,
}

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

impl<'de> Deserialize<'de> for Queue {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where D: Deserializer<'de> {
        match Stated::deserialize(deserializer)? {
            Stated { name: None, retention: None, database: None } => Err(D::Error::invalid_length(0, &"a queue's `name`, its `retention`, its `database`, or more")),
            Stated { name: Some(_), retention: _, database: Some(_) } => Err(D::Error::invalid_value(Unexpected::Other("a named queue's `database`"), &"`database` on its `receive`")),
            Stated { name, retention: Some(retention), database } => Ok(Self { name, retention, database }),
            Stated { name, retention: None, database } => Ok(Self { name, database, .. }),
        }
    }
}

#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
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
    pub database: Option<Key> = None,
}

#[derive(Debug, PartialEq, Eq)]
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

#[derive(Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "The roles an app holds at its environment's directory beside a resource server's, each stated by its field.")]
#[serde(default, deny_unknown_fields)]
pub struct Identity {
    #[schemars(description = "Path of the app's sign-in callback, which makes it a sign-in client, confidential on an app with a process and \
        public with PKCE on a `files` app.")]
    #[schemars(with = "Option<String>")]
    pub callback: Option<HttpPath> = None,
    #[schemars(description = "Redirects of a native client, given a client of its own where it lists one: none unless stated.")]
    pub native: Vec<String> = Vec::new(),
}

// --- [SETTINGS]

#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A setting an app reads: a plain value with its default, or a secret the secret store holds.")]
#[serde(rename_all = "lowercase")]
pub enum Setting {
    #[schemars(description = "A plain value, with its default.")]
    #[serde(rename = "setting")]
    #[schemars(transform = Role::Builder { name: "setting", module: "zirbana", positional: vec!["setting"] })]
    Plain(#[serde_as(deserialize_as = "Text")] String),
    #[schemars(description = "A value never written in code.")]
    #[schemars(transform = Role::Builder { name: "secret", module: "zirbana", positional: vec![] })]
    Secret,
}

// --- [PROCESSES]

#[serde_as]
#[derive(Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "A process of an app, as its writer departs from a run of its base's entry with no port, which restarts whenever it exits.")]
#[serde(default, deny_unknown_fields)]
pub struct Process {
    #[schemars(description = "Arguments it runs, the first a program or a file of app code inside the built app: its base's entry unless stated.")]
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    #[serde_as(deserialize_as = "Option<Text>")]
    pub entry: Option<Command> = None,
    #[schemars(description = "Port it listens on, which a route reaches: none unless stated, so no route reaches it.")]
    pub port: Option<NonZero<u16>> = None,
    #[schemars(description = "Memory one copy needs, and may hold: no limit unless stated.")]
    pub memory: Option<Size> = None,
    #[schemars(description = "Processors one copy needs, and may use: no limit unless stated.")]
    pub cpus: Option<NonZero<u16>> = None,
    #[schemars(description = "GPUs one copy needs: none unless stated.")]
    pub gpus: Option<NonZero<u16>> = None,
    #[schemars(description = "Whether it runs once per release, to completion, in place of running continuously: `false` unless stated.")]
    pub once: bool = false,
    #[schemars(description = "When a copy counts as ready, and how it stops: ready once started unless stated.")]
    pub keep: Steady = Steady { .. },
}

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[schemars(description = "How an app process is kept, as its writer departs from no probe and a stop's own defaults.\n\nIt states when a copy \
    counts as ready and how it stops, since a process restarts whenever it exits under every scheduling.")]
#[serde(default, deny_unknown_fields)]
pub struct Steady {
    #[schemars(description = "When a started copy counts as ready, where none makes it ready once started.")]
    #[serde_as(deserialize_as = "Option<ExternallyTagged<Ready>>")]
    pub ready: Option<Ready> = None,
    #[schemars(description = "How it is stopped.")]
    pub stop: Stop = Stop { .. },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub const fn shared(request: &Request) -> Option<&Name> {
    match request {
        Request::Queue(Queue { name: Some(name), retention: _, database: _ }) | Request::Receive(Receive { queue: Named { name, retention: _ }, database: _ }) => Some(name),
        Request::Queue(Queue { name: None, retention: _, database: _ }) | Request::Postgres(_) | Request::Bucket(_) | Request::Cache | Request::Kv | Request::Stream(_) | Request::Identity(_) => None,
    }
}

#[must_use]
pub fn variable(key: &Key) -> String { format!("ZIRBANA_{}", AsShoutySnakeCase(key.as_ref())) }

#[must_use]
pub fn machine_key(machine: &Id<{ Kind::Machine }>) -> String { format!("ZIRBANA_MACHINE_{}_KEY", AsShoutySnakeCase(machine.name.as_ref())) }

#[must_use]
pub fn folder(source: &Source) -> Option<&Path> {
    match source {
        Source::Base(base) | Source::Files(Files { folder: _, from: Some(base) }) => zirbana_catalog::folder(base),
        Source::Files(Files { folder, from: None }) => Some(Path::new(folder)),
        Source::Image(Image { reference: _ }) => None,
    }
}

pub fn processes(app: &App) -> impl Iterator<Item = (&Name, &Process)> {
    #[expect(clippy::expect_used, reason = "`web` is one label of lowercase letters, which `Name` admits")]
    static IMPLIED: LazyLock<(Name, Process)> = LazyLock::new(|| (Name::try_new("web").expect("a name"), Process { .. }));
    let (web, implied) = &*IMPLIED;
    iter::chain(app.processes.is_empty().then_some((web, implied)), &app.processes)
}

pub fn given(app: &App) -> impl Iterator<Item = (&Key, Category, zirbana_catalog::Member, Vec<(Property, String)>)> {
    app.needs.iter().map(|(key, request)| {
        let (category, need) = (Category::from(request), variable(key));
        let stated = interface(category);
        let client: &[Property] = match (request, &app.source) {
            (Request::Identity(Identity { callback: Some(_), native: _ }), Source::Files(_)) => &[Property::ClientId, Property::Callback],
            (Request::Identity(Identity { callback: Some(_), native: _ }), Source::Base(_) | Source::Image(_)) => &[Property::ClientId, Property::ClientSecret, Property::Callback, Property::Scopes],
            (
                Request::Identity(Identity { callback: None, native: _ })
                | Request::Postgres(_)
                | Request::Bucket(_)
                | Request::Cache
                | Request::Kv
                | Request::Stream(_)
                | Request::Queue(_)
                | Request::Receive(_),
                Source::Base(_) | Source::Files(_) | Source::Image(_),
            ) => &[],
        };
        (key, category, stated.instance.1, iter::chain(stated.properties, client).map(|property| (*property, format!("{need}_{property}"))).collect())
    })
}

#[must_use]
pub fn fixture(app: &App, key: &Key, form: Value) -> Value {
    let Some(Request::Postgres(Postgres { extensions, structure: Some(written) })) = app.needs.get(key) else { return form };
    let Structure { folder: stated, allow } = written;
    let joined = folder(&app.source).unwrap_or_else(|| Path::new("")).join(&**stated);
    let joined = joined.components().filter(|part| *part != Component::CurDir).collect::<PathBuf>();
    json!({ "postgres": { "extensions": extensions, "structure": { "folder": joined.display().to_string(), "allow": allow } } })
}

pub(crate) fn broken(apps: &[App]) -> impl Iterator<Item = Refusal> {
    let reserving = apps.iter().filter(|app| reserved(Kind::App).is_some_and(|word| app.id.name.as_ref() == word));
    let reserving = reserving.map(|app| Refusal::Value { rule: Rule::Identity(Kind::App), found: app.id.to_string() });
    let within = apps.iter().flat_map(|app| {
        let thing = move || Subject::Thing { kind: Kind::App, name: app.id.name.clone() };
        let owner = move |key: &Key| Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() });
        let variable_named = move |name| Subject::Variable { app: app.id.clone(), name };
        let needs = given(app).flat_map(|(key, _, _, variables)| variables.into_iter().map(move |(_, name)| (name, key)));
        let yielded = needs.chain(app.settings.keys().map(|key| (variable(key), key)));
        let shared = repeated(yielded.map(|(name, key)| (name, owner(key)))).into_iter().map(move |(name, by)| Refusal::Duplicate { subject: variable_named(name), by });
        let both = app.needs.keys().filter(|key| app.settings.contains_key(*key)).map(move |key| Refusal::Duplicate { subject: owner(key), by: NEBTreeSet::new(thing()) });
        let cased = repeated(app.needs.keys().chain(app.settings.keys()).map(|key| (key.as_ref().to_ascii_lowercase(), owner(key))));
        let cased = cased.into_values().map(|by| Refusal::Duplicate { subject: by.nonempty_iter().min().clone(), by });
        let built = match &app.source {
            Source::Base(base) | Source::Files(Files { folder: _, from: Some(base) }) => Some(base),
            Source::Files(Files { folder: _, from: None }) | Source::Image(_) => None,
        };
        let env = built.map(|base| match base {
            Base::Node(Package { folder: _, build: _, cache: _, env })
            | Base::Python(Package { folder: _, build: _, cache: _, env })
            | Base::Dotnet(Dotnet { project: _, build: _, cache: _, env })
            | Base::Rust(Crate { folder: _, bin: _, build: _, cache: _, env }) => env,
        });
        let argued = env.into_iter().flat_map(|stated| [SOURCE, SOURCE_DATE_EPOCH].into_iter().filter_map(move |name| stated.get_key_value(name)));
        let argued = argued.map(move |(name, setting)| Refusal::Duplicate { subject: variable_named(name.as_ref().to_owned()), by: nebts![Subject::Backend, owner(setting)] });
        let unbuilt = env.into_iter().flatten().filter_map(move |(name, setting)| match app.settings.get(setting) {
            None => Some(Refusal::Unresolved { subject: variable_named(name.as_ref().to_owned()), names: owner(setting), within: Box::new(thing()) }),
            Some(Setting::Secret) => Some(Refusal::Unhonored { subject: variable_named(name.as_ref().to_owned()), field: Field::Env(setting.clone()), by: By::Secret }),
            Some(Setting::Plain(_)) => None,
        });
        let databases = app.needs.iter().filter(|(_, request)| matches!(request, Request::Postgres(_))).map(|(key, _)| key).collect::<BTreeSet<_>>();
        let homed = app.needs.iter().filter_map(move |(key, request)| match request {
            Request::Queue(Queue { name: None, retention: _, database }) | Request::Receive(Receive { queue: _, database }) => match database {
                Some(stated) if !databases.contains(stated) => Some(Refusal::Unresolved { subject: owner(key), names: owner(stated), within: Box::new(thing()) }),
                None if databases.len() > 1 => Some(Refusal::Unhonored { subject: owner(key), field: Field::Database, by: By::Databases }),
                Some(_) | None => None,
            },
            Request::Queue(Queue { name: Some(_), retention: _, database: _ })
            | Request::Postgres(_)
            | Request::Bucket(_)
            | Request::Cache
            | Request::Kv
            | Request::Stream(_)
            | Request::Identity(_) => None,
        });
        shared.chain(both).chain(cased).chain(argued).chain(unbuilt).chain(homed)
    });
    let queues = apps.iter().flat_map(|app| {
        app.needs.iter().filter_map(move |(key, request)| {
            let owner = Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() });
            match request {
                Request::Queue(Queue { name: Some(name), retention, database: _ }) => Some((name, [(retention, owner, false)])),
                Request::Receive(Receive { queue: Named { name, retention }, database: _ }) => Some((name, [(retention, owner, true)])),
                Request::Queue(Queue { name: None, retention: _, database: _ })
                | Request::Postgres(_)
                | Request::Bucket(_)
                | Request::Cache
                | Request::Kv
                | Request::Stream(_)
                | Request::Identity(_) => None,
            }
        })
    });
    let named = grouped::<_, _, Vec<_>>(queues).into_iter().flat_map(|(name, entries)| {
        let queue = || Subject::Owner(Owner::Backend { name: name.clone() });
        let retained = entries.first().is_some_and(|(first, _, _)| entries.iter().any(|(retention, _, _)| retention != first));
        let retaining = NEBTreeSet::try_from_set(entries.iter().map(|(_, owner, _)| owner.clone()).collect()).filter(|_| retained);
        let receivers = NEBTreeSet::try_from_set(entries.iter().filter(|(_, _, receives)| *receives).map(|(_, owner, _)| owner.clone()).collect());
        let received = match receivers {
            None => Some(Refusal::Unhonored { subject: queue(), field: Field::Name, by: By::Unreceived }),
            Some(by) if by.len().get() > 1 => Some(Refusal::Duplicate { subject: queue(), by }),
            Some(_) => None,
        };
        iter::chain(retaining.map(|by| Refusal::Duplicate { subject: queue(), by }), received)
    });
    let written = apps.iter().filter_map(|app| match &app.source {
        Source::Base(base) => zirbana_catalog::folder(base).map(|place| (place, &app.id)),
        Source::Files(_) | Source::Image(_) => None,
    });
    let written = written.map(|(place, app)| (place.components().filter(|part| *part != Component::CurDir).collect::<PathBuf>(), Subject::from(app)));
    let shared = repeated(written).into_iter().map(|(place, by)| Refusal::Duplicate { subject: Subject::Folder(place), by });
    duplicates(apps.iter().map(|app| &app.id), Subject::Backend).chain(reserving).chain(within).chain(named).chain(shared)
}
