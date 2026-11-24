//! An app as a document states it: its source, the shares of parts it needs, the settings it reads, its processes, and the rules across them.
//!
//! A value with forms is tagged by its builder's name: a bare word where the form takes no field, else one key holding its fields.

use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use heck::ToShoutySnakeCase as _;
use nutype::nutype;
use schemars::JsonSchema;
use serde::Deserialize;
use serde::de::{self, Error as _, IntoDeserializer as _, MapAccess, Unexpected};
use serde_with::{DisplayFromStr, MapPreventDuplicates, serde_as};
use zirbana_catalog::{Base, Category, Crate, Dotnet, Files, Package, Postgres, interface};
use zirbana_types::{Formed, Forms, Id, Keep, Key, Kind, Name, Refusal, Rule, Unbaked};

use crate::document::repeated;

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

/// Each rule across the fields of `apps` it breaks: an identity declared twice, keys of one app that yield one variable,
/// a key under both `needs` and `settings`, and a variable of a build that names no plain setting of its app.
pub(crate) fn broken(apps: &[App]) -> impl Iterator<Item = Refusal> {
    let refused = apps.iter().flat_map(|app| {
        let named = |key: &Key| format!("ZIRBANA_{}", key.as_ref().to_shouty_snake_case());
        let needs = app.needs.iter().flat_map(|(key, request)| {
            let category = match request {
                Request::Postgres(_) => Category::RelationalDatabase,
                Request::Bucket => Category::ObjectStorage,
                Request::Cache => Category::Cache,
                Request::Stream => Category::Stream,
                Request::Queue | Request::Shared(_) => Category::Queue,
            };
            let need = named(key);
            interface(category).properties.iter().map(move |property| (format!("{need}_{property}"), key))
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
