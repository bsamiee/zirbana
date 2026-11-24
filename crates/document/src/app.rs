//! An app as a document states it: its source, the shares of parts it needs, the settings it reads, its processes, and the rules across them.
//!
//! A value with forms is tagged by its builder's name: a bare word where the form takes no field, else one key holding its fields.

use core::marker::PhantomData;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use heck::AsShoutySnakeCase;
use nutype::nutype;
use schemars::JsonSchema;
use serde::Deserialize;
use serde::de::{self, Error as _, IntoDeserializer as _, MapAccess, Unexpected};
use serde_with::{DeserializeFromStr, MapPreventDuplicates, serde_as};
use zirbana_catalog::{Base, Category, Crate, Dotnet, Files, Package, Postgres, interface};
use zirbana_types::{By, ExternallyTagged, Field, Id, Keep, Key, Kind, Name, Object, Owner, Refusal, Rule, Subject, Tagged};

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
    pub needs: BTreeMap<Key, Request>,
    /// Each setting this app reads, under its key.
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, ExternallyTagged<Setting>>")]
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, Setting>")]
    pub settings: BTreeMap<Key, Setting>,
    /// Each process this app runs, by its name, each of which its builder returns with a reference that a place row and a route print (decision 375).
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, Object<Process>>")]
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, Process>", extend("x-zirbana" = { "attach": "ProcessReference" }))]
    pub processes: BTreeMap<Name, Process>,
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
#[schemars(rename_all = "lowercase")]
pub enum Request {
    /// A PostgreSQL database.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "postgres", "module": "zirbana", "positional": [] } }))]
    Postgres(Postgres),
    /// A bucket of object storage.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "bucket", "module": "zirbana", "positional": [] } }))]
    Bucket,
    /// A cache.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "cache", "module": "zirbana", "positional": [] } }))]
    Cache,
    /// A stream.
    #[schemars(extend("x-zirbana" = { "builder": { "name": "stream", "module": "zirbana", "positional": [] } }))]
    Stream,
    /// A queue private to its app.
    Queue,
    /// A queue the backend owns, shared under its name.
    #[schemars(rename = "queue", extend("x-zirbana" = { "builder": { "name": "queue", "module": "zirbana", "positional": ["name"] } }))]
    Shared(Queue),
}

/// A queue the backend owns, which every app that passes it shares.
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Queue {
    /// Name of the queue.
    #[schemars(with = "String")]
    pub name: Name,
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

/// A process of an app, as its writer departs from one copy with no port.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Process {
    /// File of app code inside the built app that it runs.
    pub entry: Option<String>,
    /// Port it listens on, which a route reaches.
    pub port: Option<NonZero<u16>>,
    /// How many copies run.
    pub replicas: Option<NonZero<u16>>,
    /// How it is kept running.
    #[serde_as(deserialize_as = "Object<Keep>")]
    #[serde(default)]
    pub keep: Keep,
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
    Stream,
    Queue,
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
    const EXPECTED: &'static str = "a request: `bucket`, `cache`, `stream`, or `queue`, or one key of `postgres` or `queue` holding its fields";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: de::Error {
        match RequestTag::deserialize(word.into_deserializer())? {
            RequestTag::Bucket => Ok(Self::Bucket),
            RequestTag::Cache => Ok(Self::Cache),
            RequestTag::Stream => Ok(Self::Stream),
            RequestTag::Queue => Ok(Self::Queue),
            RequestTag::Postgres => Err(E::invalid_type(Unexpected::Str(word), &Self::EXPECTED)),
        }
    }

    fn entries<A>(mut map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        let part = map.next_key::<String>()?.ok_or_else(|| A::Error::invalid_length(0, &Self::EXPECTED))?;
        match RequestTag::deserialize(part.into_deserializer())? {
            RequestTag::Postgres => map.next_value_seed(Object(PhantomData)).map(Self::Postgres),
            RequestTag::Queue => map.next_value_seed(Object(PhantomData)).map(Self::Shared),
            RequestTag::Bucket | RequestTag::Cache | RequestTag::Stream => Err(A::Error::invalid_type(Unexpected::Map, &Self::EXPECTED)),
        }
    }
}

/// The category of the part a request shares, whose interface states the variables the request yields and the instance its share sits on.
impl From<&Request> for Category {
    fn from(value: &Request) -> Self {
        match value {
            Request::Postgres(_) => Self::RelationalDatabase,
            Request::Bucket => Self::ObjectStorage,
            Request::Cache => Self::Cache,
            Request::Stream => Self::Stream,
            Request::Queue | Request::Shared(_) => Self::Queue,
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

/// Each rule across the fields of `apps` it breaks: an identity declared twice, keys of one app that yield one variable, a key under both `needs`
/// and `settings`, keys of one app equal but for case, and a variable of a build that names no setting of its app or names a secret.
pub(crate) fn broken(apps: &[App]) -> impl Iterator<Item = Refusal> {
    let refused = apps.iter().flat_map(|app| {
        let thing = move || Subject::Thing { kind: Kind::App, name: app.id.name.clone() };
        let owner = move |key: &Key| Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() });
        let variable = move |name| Subject::Variable { app: app.id.clone(), name };
        let named = |key: &Key| format!("ZIRBANA_{}", AsShoutySnakeCase(key.as_ref()));
        let needs = app.needs.iter().flat_map(|(key, request)| {
            let need = named(key);
            interface(Category::from(request)).properties.iter().map(move |property| (format!("{need}_{property}"), key))
        });
        let yielded = needs.chain(app.settings.keys().map(|key| (named(key), key)));
        let variables = yielded.fold(BTreeMap::<_, BTreeSet<_>>::new(), |mut variables, (name, key)| {
            variables.entry(name).or_default().insert(key);
            variables
        });
        let shared = variables.into_iter().filter(|(_, keys)| keys.len() > 1);
        let shared = shared.map(move |(name, keys)| Refusal::Duplicate { subject: variable(name), by: keys.into_iter().map(owner).collect() });
        let both = app.needs.keys().filter(|key| app.settings.contains_key(*key)).map(move |key| Refusal::Duplicate { subject: owner(key), by: BTreeSet::from([thing()]) });
        // Keys equal but for case, whose shares take one spelling in lower case (decisions [271] and [272]), each named by the first of them.
        let cased = app.needs.keys().chain(app.settings.keys()).fold(BTreeMap::<_, BTreeSet<_>>::new(), |mut cased, key| {
            cased.entry(key.as_ref().to_ascii_lowercase()).or_default().insert(key);
            cased
        });
        let cased = cased.into_values().filter(|keys| keys.len() > 1).filter_map(move |keys| {
            let by = keys.iter().copied().map(owner).collect();
            keys.first().map(|first| Refusal::Duplicate { subject: owner(first), by })
        });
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
        shared.chain(both).chain(cased).chain(unbuilt)
    });
    duplicates(apps.iter().map(|app| &app.id), Subject::Backend).chain(refused)
}
