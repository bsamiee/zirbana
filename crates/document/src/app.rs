//! An app as a document states it: its source, the shares of parts it needs, the settings it reads, its processes, and the rules across them.
//!
//! A value with forms is tagged by its builder's name: a bare word where the form takes no field, else one key holding its fields.

use core::iter;
use core::marker::PhantomData;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use heck::AsShoutySnakeCase;
use nonempty_collections::{NEBTreeSet, NEVec, NonEmptyIterator as _};
use nutype::nutype;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::{self, Error as _, IntoDeserializer as _, MapAccess, Unexpected};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};
use serde_with::{DeserializeFromStr, MapPreventDuplicates, serde_as};
use zirbana_catalog::{Base, Category, Crate, Dotnet, Files, Package, Postgres, Property, interface};
use zirbana_types::{By, Command, Days, Duration, ExternallyTagged, Field, HttpPath, Id, Key, Kind, Name, Object, Origin, Owner, Ready, Refusal, Rule, Size, Stop, Subject, Tagged, grouped, repeated};

use crate::document::duplicates;

/// An app of a backend: its identity and source, the parts it needs, the settings it reads, and the processes it runs.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend("x-zirbana" = { "builder": { "name": "app", "module": "zirbana", "positional": ["id", "source"] } }))]
pub struct App {
    /// Identity of this app: `app:` and the name its writer chose.
    #[schemars(extend("x-zirbana" = "identity"))]
    pub id: Id<{ Kind::App }>,
    /// What the engine builds this app's image from.
    #[serde_as(deserialize_as = "ExternallyTagged<Source>")]
    pub source: Source,
    /// Each share of a part this app requests, under the key its code reads it by.
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, ExternallyTagged<Request>>")]
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, Request>")]
    pub needs: BTreeMap<Key, Request> = BTreeMap::new(),
    /// Each setting this app reads, under its key.
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, ExternallyTagged<Setting>>")]
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, Setting>")]
    pub settings: BTreeMap<Key, Setting> = BTreeMap::new(),
    /// Each process this app runs, by its name, each of which its builder returns with a reference that a place row and a route print.
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, Object<Process>>")]
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, Process>", extend("x-zirbana" = { "attach": "ProcessReference" }))]
    pub processes: BTreeMap<Name, Process> = BTreeMap::new(),
}

/// What an app's image is built from: a project folder on a named base, a folder of files, or an image by digest.
#[derive(Debug, PartialEq, Eq, JsonSchema)]
#[schemars(rename_all = "lowercase")]
pub enum Source {
    /// A folder served as it is.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "files", "module": "zirbana", "positional": ["folder", "from"] } }))]
    Files(Files),
    /// An image built by a consumer's own means.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "image", "module": "zirbana", "positional": ["reference"] } }))]
    Image(Image),
    /// A project folder the engine builds on its base.
    #[schemars(untagged)]
    Base(Base),
}

/// An image a consumer builds by its own means, the one escape from the bases.
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Image {
    /// The image, named by digest.
    #[schemars(with = "String")]
    pub reference: Reference,
}

/// An image named by digest: a name of printable ASCII holding no space and no `@`, then `@sha256:` and 64 lowercase hexadecimal digits.
///
/// A refused reference decodes to its refusal alone, through its `FromStr`, where nutype's own decode appends the type's name.
#[nutype(validate(with = pinned, error = Refusal), derive(Debug, PartialEq, Eq, AsRef, FromStr), derive_unchecked(DeserializeFromStr))]
pub struct Reference(String);

/// Whether `reference` names an image by digest: Docker's grammar narrows the name further, and a placeholder such as `<registry>` passes.
fn pinned(reference: &str) -> Result<(), Refusal> {
    let named = |name: &str| !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_graphic() && byte != b'@');
    let hexadecimal = |digest: &str| digest.len() == 64 && digest.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    match reference.split_once("@sha256:") {
        Some((name, digest)) if named(name) && hexadecimal(digest) => Ok(()),
        Some(_) | None => Err(Refusal::Value { rule: Rule::Reference, found: reference.to_owned() }),
    }
}

/// A share of a part an app requests: unnamed, it is private to its app, and a named queue belongs to the backend.
#[derive(Debug, PartialEq, Eq, JsonSchema)]
#[schemars(rename_all = "lowercase", transform = worded)]
pub enum Request {
    /// A PostgreSQL database.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "postgres", "module": "zirbana", "positional": [] } }))]
    Postgres(Postgres),
    /// A bucket of object storage, with how its objects are served and kept.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "bucket", "module": "zirbana", "positional": [] } }))]
    Bucket(Objects),
    /// A cache.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "cache", "module": "zirbana", "positional": [] } }))]
    Cache,
    /// Key-value data kept until its time passes or a client deletes it, never evicted, sessions and locks among it.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "kv", "module": "zirbana", "positional": [] } }))]
    Kv,
    /// A stream, with how long it keeps an entry no group read.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "stream", "module": "zirbana", "positional": [] } }))]
    Stream(Stream),
    /// A queue, which the backend owns where it states a name and every app that passes it sends to, and its app alone holds and receives otherwise.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "queue", "module": "zirbana", "positional": ["name"] } }))]
    Queue(Queue),
    /// A queue the backend owns, which this app alone receives and works, every other app naming it sending to it.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "receive", "module": "zirbana", "positional": ["queue"] } }))]
    Receive(Receive),
    /// The environment's directory, in the protocol roles this app holds: a resource server whose tokens it checks, and a sign-in client where it
    /// states one (decision 626).
    #[schemars(extend("x-zirbana" = { "builder": { "name": "identity", "module": "zirbana", "positional": [] } }))]
    Identity(Identity),
}

/// The word `queue` among the forms of a request, a queue its app alone holds at its default retention, which no variant of `Request` derives.
#[cfg_attr(dylint_lib = "rasm_lints", expect(untyped_json_access, reason = "A transform adds a form to the JSON Schema schemars derives, which no struct states"))]
fn worded(schema: &mut Schema) {
    if let Some(Value::Array(forms)) = schema.get_mut("oneOf") {
        forms.push(json!({ "description": "A queue its app alone holds, kept at its default retention.", "type": "string", "const": "queue" }));
    }
}

/// The roles an app holds at its environment's directory beside a resource server's, each stated by its field (decision 626).
#[derive(Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Identity {
    /// Path of the app's sign-in callback, which makes it a sign-in client, confidential on an app with a process and public with PKCE on a
    /// `files` app.
    #[schemars(with = "Option<String>")]
    pub callback: Option<HttpPath> = None,
    /// Redirects of a native client, given its own client.
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    pub native: Option<NEVec<String>> = None,
}

/// How a bucket's objects are served and kept, each set with the engine's admin key and refused at planning by a form that cannot honor it
/// (decision 464).
#[derive(Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Objects {
    /// Whether anyone reads each object without signing, a listing and every write staying signed: `false` unless stated (decision 465).
    pub public: bool = false,
    /// Origins a browser reads and uploads from, each sent as one rule of `GET`, `HEAD`, `PUT`, and `POST`: none unless stated (decision 466).
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    pub cors: Option<NEVec<Origin>> = None,
    /// Time in whole days after which an object, and a noncurrent version, expires: never unless stated (decision 467).
    pub expire: Option<Days> = None,
    /// Whether the bucket keeps each version of an object, which once on stays on: `false` unless stated (decision 468).
    pub versions: bool = false,
}

/// How long a stream keeps an entry no group read, each send trimming by it (decisions 470 and 541).
#[derive(Debug, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Stream {
    /// How long an entry no group read is kept: 7 days unless stated.
    pub retention: Duration = Duration::days(const { NonZero::new(7).unwrap() }),
}

/// A queue an app requests by its name, its retention, its database, or more: the backend's where it states a name, and its app's alone otherwise.
#[derive(Debug, Default, PartialEq, Eq, JsonSchema)]
#[schemars(default, deny_unknown_fields)]
pub struct Queue {
    /// Name of the queue, under which the backend owns it.
    #[schemars(with = "Option<String>")]
    pub name: Option<Name> = None,
    /// How long finished and dead work is kept: 7 days unless stated.
    pub retention: Duration = Duration::days(const { NonZero::new(7).unwrap() }),
    /// The PostgreSQL request of its app its work commits in, where it holds several, which a builder takes as that request's value and prints as
    /// its key (decision 559): a private queue's alone, since a named queue's receiver states its own.
    #[schemars(with = "Option<String>", extend("x-zirbana" = { "key": "needs" }))]
    pub database: Option<Key> = None,
}

/// Fields of a queue as a writer states them, at least one.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stated {
    name: Option<Name>,
    retention: Option<Duration>,
    database: Option<Key>,
}

/// A queue decodes from its stated fields, refused where it states none or where a named one states the `database` its receiver holds, its
/// retention its default where unstated.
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

/// A named queue an app receives, as the backend's queue value prints it, and the PostgreSQL request of its own its work commits in
/// (decision 559).
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Receive {
    /// The queue, as `needs` prints its value.
    #[serde_as(deserialize_as = "ExternallyTagged<Named>")]
    #[schemars(schema_with = "valued")]
    pub queue: Named,
    /// The PostgreSQL request of this app its work commits in, where it holds several, which a builder takes as that request's value and prints as
    /// its key (decision 559).
    #[schemars(with = "Option<String>", extend("x-zirbana" = { "key": "needs" }))]
    pub database: Option<Key> = None,
}

/// A queue the backend owns, by its name and its retention.
#[derive(Debug, PartialEq, Eq)]
pub struct Named {
    pub name: Name,
    pub retention: Duration,
}

/// The value of a named queue as a request prints it, one key `queue` holding its fields, which a builder takes from the `queue` builder.
fn valued(generator: &mut SchemaGenerator) -> Schema {
    json_schema!({ "type": "object", "properties": { "queue": generator.subschema_for::<Queue>() }, "required": ["queue"], "additionalProperties": false })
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

/// A setting an app reads: a plain value with its default, or a secret the secret store holds.
#[derive(Debug, PartialEq, Eq, JsonSchema)]
#[schemars(rename_all = "lowercase")]
pub enum Setting {
    /// A plain value, with its default.
    #[schemars(rename = "setting", extend("x-zirbana" = { "builder": { "name": "setting", "module": "zirbana", "positional": ["setting"] } }))]
    Plain(String),
    /// A value never written in code.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "secret", "module": "zirbana", "positional": [] } }))]
    Secret,
}

/// A process of an app, as its writer departs from a run of its base's entry with no port, which restarts whenever it exits (decision 629).
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Process {
    /// Arguments it runs, the first a program or a file of app code inside the built app.
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    pub entry: Option<Command> = None,
    /// Port it listens on, which a route reaches.
    pub port: Option<NonZero<u16>> = None,
    /// Whether it runs once per release, to completion, in place of running continuously: `false` unless stated.
    #[serde(default)]
    pub once: bool = false,
    /// GPUs one copy needs: none unless stated.
    pub gpus: Option<NonZero<u16>> = None,
    /// Memory one copy needs, and may hold: no limit unless stated.
    pub memory: Option<Size> = None,
    /// Processors one copy needs, and may use: no limit unless stated.
    pub cpus: Option<NonZero<u16>> = None,
    /// When a copy counts as ready, and how it stops.
    #[serde_as(deserialize_as = "Object<Steady>")]
    #[serde(default)]
    pub keep: Steady = Steady { .. },
}

/// How an app process is kept, as its writer departs from no probe and a stop's own defaults.
///
/// It states when a copy counts as ready and how it stops, since a process restarts whenever it exits under every scheduling (decision 629).
#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct Steady {
    /// When a started copy counts as ready, where none makes it ready once started.
    #[serde_as(deserialize_as = "Option<ExternallyTagged<Ready>>")]
    pub ready: Option<Ready> = None,
    /// How it is stopped.
    #[serde_as(deserialize_as = "Object<Stop>")]
    pub stop: Stop = Stop { .. },
}

/// Word of each form of a source, the key of its one entry.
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

/// Word of each part a request names, bare or as the key of its one entry.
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

/// Word of each form of a setting, bare or as the key of its one entry.
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum SettingTag {
    Setting,
    Secret,
}

impl<'de> Tagged<'de> for Source {
    const EXPECTED: &'static str = "a source: one key of `node`, `python`, `dotnet`, `rust`, `files`, or `image`";

    fn entries<A>(mut map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        let form = map.next_key::<String>()?.ok_or_else(|| A::Error::invalid_length(0, &Self::EXPECTED))?;
        match SourceTag::deserialize(form.into_deserializer())? {
            SourceTag::Node => map.next_value_seed(Object(PhantomData)).map(Base::Node).map(Self::Base),
            SourceTag::Python => map.next_value_seed(Object(PhantomData)).map(Base::Python).map(Self::Base),
            SourceTag::Dotnet => map.next_value_seed(Object(PhantomData)).map(Base::Dotnet).map(Self::Base),
            SourceTag::Rust => map.next_value_seed(Object(PhantomData)).map(Base::Rust).map(Self::Base),
            SourceTag::Files => map.next_value_seed(Object(PhantomData)).map(Self::Files),
            SourceTag::Image => map.next_value_seed(Object(PhantomData)).map(Self::Image),
        }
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
            RequestTag::Postgres => map.next_value_seed(Object(PhantomData)).map(Self::Postgres),
            RequestTag::Queue => map.next_value_seed(Object(PhantomData)).map(Self::Queue),
            RequestTag::Bucket => map.next_value_seed(Object(PhantomData)).map(Self::Bucket),
            RequestTag::Stream => map.next_value_seed(Object(PhantomData)).map(Self::Stream),
            RequestTag::Receive => map.next_value_seed(Object(PhantomData)).map(Self::Receive),
            RequestTag::Identity => map.next_value_seed(Object(PhantomData)).map(Self::Identity),
            RequestTag::Cache | RequestTag::Kv => Err(A::Error::invalid_type(Unexpected::Map, &Self::EXPECTED)),
        }
    }
}

/// The category of the part a request shares, whose interface states the variables the request yields and the instance its share sits on.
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

impl<'de> Tagged<'de> for Setting {
    const EXPECTED: &'static str = "a setting: `secret`, or one key of `setting` holding its default";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: de::Error {
        match SettingTag::deserialize(word.into_deserializer())? {
            SettingTag::Secret => Ok(Self::Secret),
            SettingTag::Setting => Err(E::invalid_type(Unexpected::Str(word), &Self::EXPECTED)),
        }
    }

    fn entries<A>(mut map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        let form = map.next_key::<String>()?.ok_or_else(|| A::Error::invalid_length(0, &Self::EXPECTED))?;
        match SettingTag::deserialize(form.into_deserializer())? {
            SettingTag::Setting => map.next_value().map(Self::Plain),
            SettingTag::Secret => Err(A::Error::invalid_type(Unexpected::Map, &Self::EXPECTED)),
        }
    }
}

/// The name of the queue the backend owns that a request sends to or receives, where it is one.
#[must_use]
pub const fn shared(request: &Request) -> Option<&Name> {
    match request {
        Request::Queue(Queue { name: Some(name), retention: _, database: _ }) | Request::Receive(Receive { queue: Named { name, retention: _ }, database: _ }) => Some(name),
        Request::Queue(Queue { name: None, retention: _, database: _ }) | Request::Postgres(_) | Request::Bucket(_) | Request::Cache | Request::Kv | Request::Stream(_) | Request::Identity(_) => None,
    }
}

/// The variable a key of an app's `needs` or `settings` gives its code (decision 351, `SHAPE.md` section 05.1).
///
/// It is `ZIRBANA_` and the key in upper case with an underscore at each word boundary, which each property of a need follows.
#[must_use]
pub fn variable(key: &Key) -> String { format!("ZIRBANA_{}", AsShoutySnakeCase(key.as_ref())) }

/// What each key of an app's `needs` gives its code, which the binary hands each language's writer of the app's file (decision 471).
///
/// Each key comes with the category its request asks of, the member its category's share sits on, and each property it gives with the variable
/// holding it: its category's, and a sign-in client's `CLIENT_ID` and `CALLBACK` where an identity request states a callback, with
/// `CLIENT_SECRET` beside them where its app is no `files` app, whose public client holds no secret (decision 626).
pub fn given(app: &App) -> impl Iterator<Item = (&Key, Category, zirbana_catalog::Member, Vec<(Property, String)>)> {
    app.needs.iter().map(|(key, request)| {
        let (category, need) = (Category::from(request), variable(key));
        let stated = interface(category);
        let client: &[Property] = match (request, &app.source) {
            (Request::Identity(Identity { callback: Some(_), native: _ }), Source::Files(_)) => &[Property::ClientId, Property::Callback],
            (Request::Identity(Identity { callback: Some(_), native: _ }), Source::Base(_) | Source::Image(_)) => &[Property::ClientId, Property::ClientSecret, Property::Callback],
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

/// Each rule across the fields of `apps` it breaks: an identity declared twice, keys of one app that yield one variable, a key under both `needs`
/// and `settings`, keys of one app equal but for case, a variable of a build that names no setting of its app or names a secret, a queue an app
/// receives whose `database` names no PostgreSQL request of it or is left out among several, a named queue stated with two retentions, by each
/// key that states it, and a named queue no app or two apps receive.
pub(crate) fn broken(apps: &[App]) -> impl Iterator<Item = Refusal> {
    let refused = apps.iter().flat_map(|app| {
        let thing = move || Subject::Thing { kind: Kind::App, name: app.id.name.clone() };
        let owner = move |key: &Key| Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() });
        let variable = move |name| Subject::Variable { app: app.id.clone(), name };
        let needs = given(app).flat_map(|(key, _, _, variables)| variables.into_iter().map(move |(_, name)| (name, key)));
        let yielded = needs.chain(app.settings.keys().map(|key| (self::variable(key), key)));
        let shared = repeated(yielded.map(|(name, key)| (name, owner(key)))).into_iter().map(move |(name, by)| Refusal::Duplicate { subject: variable(name), by });
        let both = app.needs.keys().filter(|key| app.settings.contains_key(*key)).map(move |key| Refusal::Duplicate { subject: owner(key), by: NEBTreeSet::new(thing()) });
        // Keys equal but for case, whose shares take one spelling in lower case (decisions 271 and 272), each named by the first of them.
        let cased = repeated(app.needs.keys().chain(app.settings.keys()).map(|key| (key.as_ref().to_ascii_lowercase(), owner(key))));
        let cased = cased.into_values().map(|by| Refusal::Duplicate { subject: by.nonempty_iter().min().clone(), by });
        let built = match &app.source {
            Source::Base(base) | Source::Files(Files { folder: _, from: Some(base) }) => Some(base),
            Source::Files(Files { folder: _, from: None }) | Source::Image(_) => None,
        };
        let env = built.into_iter().flat_map(|base| match base {
            Base::Node(Package { folder: _, build: _, cache: _, env })
            | Base::Python(Package { folder: _, build: _, cache: _, env })
            | Base::Dotnet(Dotnet { project: _, build: _, cache: _, env })
            | Base::Rust(Crate { folder: _, bin: _, build: _, cache: _, env }) => env,
        });
        let unbuilt = env.filter_map(move |(name, setting)| match app.settings.get(setting) {
            None => Some(Refusal::Unresolved { subject: variable(name.clone()), names: owner(setting), within: Box::new(thing()) }),
            Some(Setting::Secret) => Some(Refusal::Unhonored { subject: variable(name.clone()), field: Field::Env(setting.clone()), by: By::Secret }),
            Some(Setting::Plain(_)) => None,
        });
        // A queue the app receives, its own or a named one, commits in the PostgreSQL request `database` names, which must be one of the app's,
        // and which it must name where the app holds several (decision 559).
        let databases = app.needs.iter().filter(|(_, request)| matches!(request, Request::Postgres(_))).map(|(key, _)| key).collect::<BTreeSet<_>>();
        let homed = app.needs.iter().filter_map(move |(key, request)| match request {
            Request::Queue(Queue { name: None, retention: _, database }) | Request::Receive(Receive { queue: _, database }) => match database {
                Some(named) if !databases.contains(named) => Some(Refusal::Unresolved { subject: owner(key), names: owner(named), within: Box::new(thing()) }),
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
        shared.chain(both).chain(cased).chain(unbuilt).chain(homed)
    });
    // Each request of a named queue by the queue's name, with its retention, its owner, and whether it receives the queue.
    let named = apps.iter().flat_map(|app| {
        app.needs.iter().filter_map(move |(key, request)| {
            let owner = || Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() });
            match request {
                Request::Queue(Queue { name: Some(name), retention, database: _ }) => Some((name, [(retention, owner(), false)])),
                Request::Receive(Receive { queue: Named { name, retention }, database: _ }) => Some((name, [(retention, owner(), true)])),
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
    // A named queue stated with two retentions is refused by each request of it, and one no app or two apps receive by its receivers.
    let named = grouped::<_, _, Vec<_>>(named).into_iter().flat_map(|(name, stated)| {
        let queue = || Subject::Owner(Owner::Backend { name: name.clone() });
        let retained = stated.first().is_some_and(|(first, _, _)| stated.iter().any(|(retention, _, _)| retention != first));
        let retaining = NEBTreeSet::try_from_set(stated.iter().map(|(_, owner, _)| owner.clone()).collect()).filter(|_| retained);
        let receivers = stated.iter().filter(|(_, _, receives)| *receives).map(|(_, owner, _)| owner.clone()).collect();
        let received = match NEBTreeSet::try_from_set(receivers) {
            None => Some(Refusal::Unhonored { subject: queue(), field: Field::Name, by: By::Unreceived }),
            Some(by) if by.len().get() > 1 => Some(Refusal::Duplicate { subject: queue(), by }),
            Some(_) => None,
        };
        iter::chain(retaining.map(|by| Refusal::Duplicate { subject: queue(), by }), received)
    });
    duplicates(apps.iter().map(|app| &app.id), Subject::Backend).chain(refused).chain(named)
}
