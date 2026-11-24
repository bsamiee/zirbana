//! An app as a document states it: its source, the shares of parts it needs, the settings it reads, its processes, and the rules across them.
//!
//! A value with forms is tagged by its builder's name: a bare word where the form takes no field, else one key holding its fields.

use core::fmt;
use core::marker::PhantomData;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use heck::ToShoutySnakeCase as _;
use nutype::nutype;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::value::MapAccessDeserializer;
use serde::de::{self, Error as _, IntoDeserializer as _, MapAccess, Unexpected, Visitor};
use serde::{Deserialize, Deserializer};
use serde_with::{DeserializeAs, DisplayFromStr, MapPreventDuplicates, serde_as};

use crate::identity::repeated;
use crate::{Command, Id, Keep, Key, Kind, Name, Refusal, Rule, Unbaked};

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
    #[serde_as(deserialize_as = "Formed<Source>")]
    pub source: Source,
    /// Each share of a part this app requests, under the key its code reads it by.
    #[serde_as(deserialize_as = "MapPreventDuplicates<DisplayFromStr, Formed<Request>>")]
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, Request>")]
    pub needs: BTreeMap<Key, Request>,
    /// Each setting this app reads, under its key.
    #[serde_as(deserialize_as = "MapPreventDuplicates<DisplayFromStr, _>")]
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, Setting>")]
    pub settings: BTreeMap<Key, Setting>,
    /// Each process this app runs, by its name.
    #[serde_as(deserialize_as = "MapPreventDuplicates<DisplayFromStr, _>")]
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, Process>")]
    pub processes: BTreeMap<Name, Process>,
}

/// What an app's image is built from: a project folder on a named base, a folder of files, or an image by digest.
#[derive(Debug, PartialEq, Eq, JsonSchema)]
#[schemars(rename_all = "lowercase")]
pub enum Source {
    /// A folder served as it is.
    Files(Files),
    /// An image built by a consumer's own means.
    Image(Image),
    /// A project folder the engine builds on its base.
    #[schemars(untagged)]
    Base(Base),
}

/// A project folder on a named base, which the engine builds by its package manager's own recipe.
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Base {
    /// A package folder of a pnpm workspace.
    Node(Package),
    /// A project folder of a uv workspace.
    Python(Package),
    /// A .NET project file.
    Dotnet(Dotnet),
    /// A crate folder of a Cargo workspace.
    Rust(Crate),
}

/// A package or project folder of a Node or Python workspace, and how its build departs from its base's own.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Package {
    /// Folder, from the repository's root.
    pub folder: String,
    /// Argument list run after the install at the workspace root, in place of the base's own build.
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    pub build: Option<Command>,
    /// Folders kept between builds.
    #[serde(default)]
    pub cache: Vec<String>,
    /// Each variable the build reads, with the key of the setting whose value it holds.
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, DisplayFromStr>")]
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, String>")]
    pub env: BTreeMap<String, Key>,
}

/// A .NET project file, and how its build departs from `dotnet publish`.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Dotnet {
    /// Project file, from the repository's root.
    pub project: String,
    /// Argument list run after the restore, in place of `dotnet publish`.
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    pub build: Option<Command>,
    /// Folders kept between builds.
    #[serde(default)]
    pub cache: Vec<String>,
    /// Each variable the build reads, with the key of the setting whose value it holds.
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, DisplayFromStr>")]
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, String>")]
    pub env: BTreeMap<String, Key>,
}

/// A crate folder and the binary its image runs, and how its build departs from building that binary.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Crate {
    /// Crate folder, from the repository's root.
    pub folder: String,
    /// Binary the image runs.
    pub bin: Option<String>,
    /// Argument list run after the fetch, in place of building the binary.
    #[schemars(with = "Option<Vec<String>>", length(min = 1))]
    pub build: Option<Command>,
    /// Folders kept between builds.
    #[serde(default)]
    pub cache: Vec<String>,
    /// Each variable the build reads, with the key of the setting whose value it holds.
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, DisplayFromStr>")]
    #[serde(default)]
    #[schemars(with = "BTreeMap<String, String>")]
    pub env: BTreeMap<String, Key>,
}

/// A folder of files a file server serves: one that needs no build, or the output folder of a base's build.
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Files {
    /// Folder served, from the repository's root, or inside the output of `from`.
    pub folder: String,
    /// Base whose build writes the folder.
    pub from: Option<Base>,
}

/// An image a consumer builds by its own means, the one escape from the bases.
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Image {
    /// The image, named by digest.
    #[schemars(with = "String")]
    pub reference: Reference,
}

/// An image named by digest: a name, then `@sha256:` and 64 lowercase hexadecimal digits.
#[nutype(validate(with = pinned, error = Refusal), derive(Debug, PartialEq, Eq, AsRef, Deserialize))]
pub struct Reference(String);

fn pinned(reference: &str) -> Result<(), Refusal> {
    match reference.rsplit_once("@sha256:") {
        Some((name, digest)) if !name.is_empty() && digest.len() == 64 && digest.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')) => Ok(()),
        Some(_) | None => Err(Refusal::Value { rule: Rule::Reference, found: reference.to_owned() }),
    }
}

/// A share of a part an app requests: unnamed, it is private to its app, and a named queue belongs to the backend.
#[derive(Debug, PartialEq, Eq, JsonSchema)]
#[schemars(rename_all = "lowercase")]
pub enum Request {
    /// A PostgreSQL database.
    Postgres(Postgres),
    /// A bucket of object storage.
    Bucket,
    /// A cache.
    Cache,
    /// A stream.
    Stream,
    /// A queue private to its app.
    Queue,
    /// A queue the backend owns, shared under its name.
    #[schemars(rename = "queue")]
    Shared(Queue),
}

/// A request of a PostgreSQL database.
#[serde_as]
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Postgres {
    /// Extensions the database installs.
    #[serde(default)]
    pub extensions: Vec<String>,
    /// Wanted structure of the database, written as its folder alone or with the hazards a change may carry.
    #[serde_as(deserialize_as = "Option<Formed<Structure>>")]
    #[serde(default)]
    #[schemars(schema_with = "folder_or_structure")]
    pub structure: Option<Structure>,
}

/// Wanted structure of a database: a folder of SQL in its app's folder, and the hazards a change of it may carry.
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Structure {
    /// Folder of SQL.
    pub folder: String,
    /// Hazard kinds a change that loses data may carry, in the diff tool's own words.
    #[serde(default)]
    pub allow: Vec<String>,
}

/// The two forms a writer states a structure in, as the description shows them: its folder alone, or its fields.
fn folder_or_structure(generator: &mut SchemaGenerator) -> Schema { json_schema!({ "anyOf": [{ "type": "string" }, generator.subschema_for::<Structure>()] }) }

/// A queue the backend owns, which every app that passes it shares.
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Queue {
    /// Name of the queue.
    #[schemars(with = "String")]
    pub name: Name,
}

/// A setting an app reads: a plain value with its default, or a secret the secret store holds.
#[derive(Debug, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Setting {
    /// A plain value, with its default.
    #[serde(rename = "setting")]
    Plain(String),
    /// A value never written in code.
    Secret,
}

/// A process of an app, as its writer departs from one copy with no port.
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
    pub keep: Option<Keep>,
}

/// Word of each form of a source, the key of its one entry.
#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum SourceForm {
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
enum Part {
    Postgres,
    Bucket,
    Cache,
    Stream,
    Queue,
}

/// A value written as a bare word or as one key holding its fields, read with the path of each field kept.
pub(crate) trait Forms<'de>: Sized {
    /// What is expected, in words.
    const EXPECTED: &'static str;

    /// The value a bare word states, or the refusal of that word.
    fn word<E>(word: &str) -> Result<Self, E>
    where E: de::Error {
        Err(E::invalid_type(Unexpected::Str(word), &Self::EXPECTED))
    }

    /// The value the entries of `map` state.
    fn entries<A>(map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de>;
}

impl<'de> Forms<'de> for Source {
    const EXPECTED: &'static str = "a source: one key of `node`, `python`, `dotnet`, `rust`, `files`, or `image`";

    fn entries<A>(mut map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        let form = map.next_key::<String>()?.ok_or_else(|| A::Error::invalid_length(0, &Self::EXPECTED))?;
        match SourceForm::deserialize(form.into_deserializer())? {
            SourceForm::Node => map.next_value().map(Base::Node).map(Self::Base),
            SourceForm::Python => map.next_value().map(Base::Python).map(Self::Base),
            SourceForm::Dotnet => map.next_value().map(Base::Dotnet).map(Self::Base),
            SourceForm::Rust => map.next_value().map(Base::Rust).map(Self::Base),
            SourceForm::Files => map.next_value().map(Self::Files),
            SourceForm::Image => map.next_value().map(Self::Image),
        }
    }
}

impl<'de> Forms<'de> for Request {
    const EXPECTED: &'static str = "a request: `bucket`, `cache`, `stream`, or `queue`, or one key of `postgres` or `queue` holding its fields";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: de::Error {
        match Part::deserialize(word.into_deserializer())? {
            Part::Bucket => Ok(Self::Bucket),
            Part::Cache => Ok(Self::Cache),
            Part::Stream => Ok(Self::Stream),
            Part::Queue => Ok(Self::Queue),
            Part::Postgres => Err(E::invalid_type(Unexpected::Str(word), &Self::EXPECTED)),
        }
    }

    fn entries<A>(mut map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        let part = map.next_key::<String>()?.ok_or_else(|| A::Error::invalid_length(0, &Self::EXPECTED))?;
        match Part::deserialize(part.into_deserializer())? {
            Part::Postgres => map.next_value().map(Self::Postgres),
            Part::Queue => map.next_value().map(Self::Shared),
            Part::Bucket | Part::Cache | Part::Stream => Err(A::Error::invalid_type(Unexpected::Map, &Self::EXPECTED)),
        }
    }
}

impl<'de> Forms<'de> for Structure {
    const EXPECTED: &'static str = "a folder of SQL, or `{ folder, allow }`";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: de::Error {
        Ok(Self { folder: word.to_owned(), allow: Vec::new() })
    }

    fn entries<A>(map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        Self::deserialize(MapAccessDeserializer::new(map))
    }
}

/// Reads a value with forms, as the field conversion of each field that holds one.
pub(crate) struct Formed<T>(PhantomData<T>);

impl<'de, T> Visitor<'de> for Formed<T>
where T: Forms<'de>
{
    type Value = T;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result { formatter.write_str(T::EXPECTED) }

    fn visit_str<E>(self, v: &str) -> Result<T, E>
    where E: de::Error {
        T::word(v)
    }

    fn visit_map<A>(self, map: A) -> Result<T, A::Error>
    where A: MapAccess<'de> {
        T::entries(map)
    }
}

impl<'de, T> DeserializeAs<'de, T> for Formed<T>
where T: Forms<'de>
{
    fn deserialize_as<D>(deserializer: D) -> Result<T, D::Error>
    where D: Deserializer<'de> {
        deserializer.deserialize_any(Self(PhantomData))
    }
}

/// Each rule across the fields of `apps` it breaks: an identity declared twice, keys of one app that yield one variable,
/// a key under both `needs` and `settings`, and a variable of a build that names no plain setting of its app.
pub(crate) fn broken(apps: &[App]) -> impl Iterator<Item = Refusal> {
    let refused = apps.iter().flat_map(|app| {
        let named = |key: &Key| format!("ZIRBANA_{}", key.as_ref().to_shouty_snake_case());
        let needs = app.needs.iter().flat_map(|(key, request)| {
            // The property vocabulary of each category (DESIGN 05), stated here alone: this rule is its one reader, and `types` reads no `catalog`.
            let properties: &[&str] = match request {
                Request::Postgres(_) => &["HOST", "PORT", "USER", "PASSWORD", "DATABASE", "URL", "POOL_URL"],
                Request::Queue | Request::Shared(_) | Request::Stream => &["STORE", "URL", "NAME"],
                Request::Bucket => &["BUCKET"],
                Request::Cache => &[],
            };
            let need = named(key);
            properties.iter().map(move |property| (format!("{need}_{property}"), key))
        });
        let variables = needs.chain(app.settings.keys().map(|key| (named(key), key))).fold(BTreeMap::<_, BTreeSet<_>>::new(), |mut variables, (name, key)| {
            variables.entry(name).or_default().insert(key);
            variables
        });
        let shared = variables.into_iter().filter(|(_, keys)| keys.len() > 1).map(|(variable, keys)| Refusal::Variable { app: app.id.clone(), variable, keys: keys.into_iter().cloned().collect() });
        let both = app.needs.keys().filter(|key| app.settings.contains_key(*key)).map(|key| Refusal::Both { app: app.id.clone(), key: key.clone() });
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
        let unbuilt = env.filter_map(|(variable, setting)| {
            let reason = match app.settings.get(setting) {
                None => Some(Unbaked::Unset),
                Some(Setting::Secret) => Some(Unbaked::Secret),
                Some(Setting::Plain(_)) => None,
            };
            reason.map(|reason| Refusal::Env { app: app.id.clone(), variable: variable.clone(), setting: setting.clone(), reason })
        });
        shared.chain(both).chain(unbuilt)
    });
    repeated(apps.iter().map(|app| &app.id)).chain(refused)
}
