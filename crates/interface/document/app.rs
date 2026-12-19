use core::iter;
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, PathBuf};

use heck::AsShoutySnakeCase;
use nonempty_collections::{NEBTreeSet, NEVec, NonEmptyIterator, nebts};
use oci_spec::OciSpecError;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, DigestAlgorithm};
use schemars::JsonSchema;
use serde::de::{Error, MapAccess};
use serde::{Deserialize, Deserializer};
use serde_with::{DeserializeAs, MapPreventDuplicates, serde_as};

use crate::decode::{duplicates, unhonored};
use crate::local::referenced;
use crate::postgres::{Postgres, Structure};
use crate::tagged::ExternallyTagged;
use crate::{
    Base, By, Category, ClientType, Crate, Dotnet, Field, Files, Folder, Id, Identity, Key, Kind, Member, Name, Named, Objects, Owner, Package, ProcessReference, Property, Queue, Ready, Receive,
    Refusal, Request, Role, Rule, SOURCE, SOURCE_DATE_EPOCH, Size, Stop, Subject, Tagged, Text, VariableName, grouped, interface, literal, repeated,
};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "lowercase", variant_identifier)]
enum SourceTag {
    Node,
    Python,
    Dotnet,
    Rust,
    Files,
    Image,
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
        match map.next_key::<SourceTag>()?.ok_or_else(|| A::Error::invalid_length(0, &Self::EXPECTED))? {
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

// --- [NEEDS]

#[derive(Debug)]
pub struct Need<'app> {
    pub category: Category,
    pub member: Member,
    pub client_type: Option<ClientType>,
    pub variable: VariableName,
    pub variables: Vec<(Property, VariableName)>,
    pub request: Cow<'app, Request>,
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
    pub entry: Option<NEVec<String>> = None,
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

// --- [CODECS] --------------------------------------------------------------------------

struct Pinned;

impl<'de> DeserializeAs<'de, Reference> for Pinned {
    fn deserialize_as<D>(deserializer: D) -> Result<Reference, D::Error>
    where D: Deserializer<'de> {
        let text = String::deserialize(deserializer)?;
        let reference = referenced(&text).map_err(D::Error::custom)?;
        match reference.digest().map(str::parse::<Digest>) {
            Some(Ok(digest)) if *digest.algorithm() == DigestAlgorithm::Sha256 => Ok(reference),
            Some(Ok(_) | Err(OciSpecError::Other(_) | OciSpecError::Io(_) | OciSpecError::SerDe(_) | OciSpecError::Builder(_))) | None =>
                Err(D::Error::custom(Refusal::Value { rule: Rule::Reference, found: text })),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn app_secret(app: &Id<{ Kind::App }>, key: &Key) -> VariableName {
    let owner = AsShoutySnakeCase(app.name().as_ref());
    let setting = AsShoutySnakeCase(key.as_ref());
    named(format!("ZIRBANA_APP_{owner}__{setting}"))
}

#[must_use]
pub fn machine_key(machine: &Id<{ Kind::Machine }>) -> VariableName {
    let name = AsShoutySnakeCase(machine.name().as_ref());
    named(format!("ZIRBANA_MACHINE_{name}_KEY"))
}

#[must_use]
pub fn folder(source: &Source) -> Option<Folder> {
    match source {
        Source::Base(base) | Source::Files(Files { folder: _, from: Some(base) }) => Some(base.folder()),
        Source::Files(Files { folder, from: None }) => Some(folder.clone()),
        Source::Image(Image { reference: _ }) => None,
    }
}

pub fn processes(app: &App) -> impl Iterator<Item = (Cow<'_, Name>, &Process)> {
    let implied = app.processes.is_empty().then(|| (Cow::Owned(literal!(Name, "web")), const { &Process { .. } }));
    iter::chain(implied, app.processes.iter().map(|(name, process)| (Cow::Borrowed(name), process)))
}

pub fn given(app: &App) -> impl Iterator<Item = (&Key, Need<'_>)> {
    let root = folder(&app.source);
    app.needs.iter().map(move |(key, request)| {
        let (category, variable) = (Category::from(request), VariableName::from(key));
        let stated = interface(category);
        let client_type = match (request, &app.source) {
            (Request::Identity(Identity { callback: Some(_), native: _ }), Source::Files(_)) => Some(ClientType::PublicClient),
            (Request::Identity(Identity { callback: Some(_), native: _ }), Source::Base(_) | Source::Image(_)) => Some(ClientType::ConfidentialClient),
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
            ) => None,
        };
        let properties = iter::chain(stated.properties, client_type.map_or_default(ClientType::properties));
        let variables =
            properties.filter(|property| !matches!(app.source, Source::Files(_)) || !crate::secret(**property)).map(|property| (*property, named(format!("{variable}_{property}")))).collect();
        let request = match (request, &root) {
            (Request::Postgres(Postgres { extensions, settings, structure: Some(Structure { folder: written, allow }) }), Some(base)) => {
                let structure = Structure { folder: base.join(written), allow: allow.clone() };
                Cow::Owned(Request::Postgres(Postgres { extensions: extensions.clone(), settings: settings.clone(), structure: Some(structure) }))
            }
            (
                Request::Postgres(Postgres { structure: Some(_) | None, .. })
                | Request::Bucket(_)
                | Request::Cache
                | Request::Kv
                | Request::Stream(_)
                | Request::Queue(_)
                | Request::Receive(_)
                | Request::Identity(_),
                Some(_) | None,
            ) => Cow::Borrowed(request),
        };
        (key, Need { category, member: stated.instance.1, client_type, variable, variables, request })
    })
}

pub(crate) fn broken(apps: &[App]) -> impl Iterator<Item = Refusal> {
    let written = apps.iter().filter_map(|app| match &app.source {
        Source::Base(base) | Source::Files(Files { from: Some(base), .. }) => Some((base.folder().components().filter(|&part| part != Component::CurDir).collect::<PathBuf>(), Subject::from(&app.id))),
        Source::Files(Files { from: None, .. }) | Source::Image(_) => None,
    });
    let folders = repeated(written).into_iter().map(|(place, by)| Refusal::Duplicate { subject: Subject::Folder(place), by });
    let within = apps.iter().flat_map(|app| {
        let yielded = given(app).flat_map(|(key, need)| need.variables.into_iter().map(move |(_, name)| (name, owner(app, key))));
        let yielded = yielded.chain(app.settings.keys().map(|key| (VariableName::from(key), owner(app, key))));
        let variables = repeated(yielded).into_iter().map(move |(name, by)| Refusal::Duplicate { subject: Subject::Variable { app: app.id.clone(), name: name.to_string() }, by });
        let both = app.needs.keys().filter(move |&key| app.settings.contains_key(key));
        let both = both.map(move |key| Refusal::Duplicate { subject: owner(app, key), by: NEBTreeSet::new(Subject::from(&app.id)) });
        let cased = repeated(app.needs.keys().chain(app.settings.keys()).map(|key| (key.as_ref().to_ascii_lowercase(), owner(app, key))));
        let keys = both.chain(cased.into_values().map(|by| Refusal::Duplicate { subject: by.nonempty_iter().min().clone(), by }));
        let databases = app.needs.iter().filter(|(_, request)| matches!(request, Request::Postgres(_))).map(|(key, _)| key).collect::<BTreeSet<_>>();
        let queues = app.needs.iter().filter_map(|(key, request)| match request {
            Request::Queue(Queue { name: None, retention: _, database }) | Request::Receive(Receive { queue: _, database }) => Some((key, database.as_ref())),
            Request::Queue(Queue { name: Some(_), retention: _, database: _ })
            | Request::Postgres(_)
            | Request::Bucket(_)
            | Request::Cache
            | Request::Kv
            | Request::Stream(_)
            | Request::Identity(_) => None,
        });
        let homed = queues.filter_map(move |(key, database)| match database {
            Some(stated) if !databases.contains(stated) => Some(Refusal::Unresolved { subject: owner(app, key), names: owner(app, stated), within: Box::new(Subject::from(&app.id)) }),
            None if databases.len() > 1 => Some(unhonored(owner(app, key), Field::Database, By::Databases, &Subject::Backend)),
            Some(_) | None => None,
        });
        variables.chain(keys).chain(env(app)).chain(homed)
    });
    duplicates(apps.iter().map(|app| &app.id), Subject::Backend).chain(within).chain(sharing_refusals(apps, &Subject::Backend)).chain(folders)
}

#[must_use]
pub fn sharing_refusals<'app>(apps: impl IntoIterator<Item = &'app App>, within: &Subject) -> Vec<Refusal> {
    let stated = apps.into_iter().flat_map(|app| {
        app.needs.iter().filter_map(move |(key, request)| {
            let held = match request {
                Request::Queue(Queue { name: Some(name), retention, database: _ }) | Request::Receive(Receive { queue: Named { name, retention }, database: _ }) =>
                    Some((name, (Some(retention), None))),
                Request::Bucket(objects @ Objects { name: Some(name), public: _, expire: _, lock: _ }) => Some((name, (None, Some(objects)))),
                Request::Queue(Queue { name: None, retention: _, database: _ })
                | Request::Bucket(Objects { name: None, public: _, expire: _, lock: _ })
                | Request::Postgres(_)
                | Request::Cache
                | Request::Kv
                | Request::Stream(_)
                | Request::Identity(_) => None,
            };
            let receives = matches!(request, Request::Receive(_));
            held.map(|(name, held)| (name, [(held, owner(app, key), receives)]))
        })
    });
    grouped::<_, _, Vec<_>>(stated)
        .into_iter()
        .flat_map(|(name, entries)| {
            let backend = || Subject::Owner(Owner::Backend { name: name.clone() });
            let differing = entries.first().is_some_and(|(first, _, _)| entries.iter().any(|(held, _, _)| held != first));
            let differed = NEBTreeSet::try_from_set(entries.iter().map(|(_, owner, _)| owner.clone()).collect()).filter(|_| differing);
            let queued = entries.iter().any(|((retention, _), _, _)| retention.is_some());
            let receivers = NEBTreeSet::try_from_set(entries.iter().filter(|(_, _, receives)| *receives).map(|(_, owner, _)| owner.clone()).collect());
            let received = match (queued, receivers) {
                (true, None) => Some(unhonored(backend(), Field::Name, By::Unreceived, within)),
                (true, Some(by)) if by.len().get() > 1 => Some(Refusal::Duplicate { subject: backend(), by }),
                (true, Some(_)) | (false, _) => None,
            };
            iter::chain(differed.map(|by| Refusal::Duplicate { subject: backend(), by }), received)
        })
        .collect()
}

fn env(app: &App) -> impl Iterator<Item = Refusal> {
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
    let variable_named = move |name: &VariableName| Subject::Variable { app: app.id.clone(), name: name.to_string() };
    let argued = env.into_iter().flat_map(|stated| [SOURCE, SOURCE_DATE_EPOCH].into_iter().filter_map(move |name| stated.get_key_value(name)));
    let argued = argued.map(move |(name, setting)| (variable_named(name), nebts![Subject::Backend, owner(app, setting)]));
    let unbuilt = env.into_iter().flatten().filter_map(move |(name, setting)| match app.settings.get(setting) {
        None => Some(Refusal::Unresolved { subject: variable_named(name), names: owner(app, setting), within: Box::new(Subject::from(&app.id)) }),
        Some(Setting::Secret) => Some(unhonored(variable_named(name), Field::Env(setting.clone()), By::Secret, &Subject::Backend)),
        Some(Setting::Plain(_)) => None,
    });
    argued.map(|(subject, by)| Refusal::Duplicate { subject, by }).chain(unbuilt)
}

fn owner(app: &App, key: &Key) -> Subject { Subject::Owner(Owner::App { app: app.id.clone(), key: key.clone() }) }

#[expect(clippy::expect_used, reason = "`ZIRBANA_` and a machine's name or a variable and a property in upper snake case is a variable name")]
fn named(text: String) -> VariableName { VariableName::try_new(text).expect("a variable name") }
