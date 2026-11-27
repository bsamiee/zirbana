use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use itertools::Itertools as _;
use nonempty_collections::NEBTreeSet;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::identity::reserved;
use crate::{Domain, HttpPath, Id, Key, Kind, Name, Owner, Part, ProcessReference, Registry, Role, Supervisor, Thing, ZoneId};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display(rename_all = "kebab-case")]
pub enum Category {
    RelationalDatabase,
    ObjectStorage,
    Cache,
    KeyValue,
    Queue,
    Stream,
    Identity,
    Mail,
    ReverseProxy,
}

impl From<Part> for Category {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema, derive_more::Display)]
#[schemars(rename = "Form")]
#[schemars(description = "A vendor's form a category or a slot of the backend takes, its tag alone, since the engine names each bucket and the \
    Doppler project of a form after the backend.")]
pub enum Vendor {
    #[schemars(description = "Cloudflare R2, for object storage.")]
    #[serde(rename = "cloudflare.r2")]
    #[display("cloudflare.r2")]
    #[schemars(transform = Role::Builder { name: "r2", module: "zirbana/cloudflare", positional: vec![] })]
    Cloudflare,
    #[schemars(description = "A Doppler project named for the backend, for the secret store, whose config each environment's name names.")]
    #[serde(rename = "doppler.project")]
    #[display("doppler.project")]
    #[schemars(transform = Role::Builder { name: "project", module: "zirbana/doppler", positional: vec![] })]
    Doppler,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Rule {
    #[display("a name: a lowercase letter, then lowercase letters, digits, and inner hyphens, never two in a row, 63 characters at most")]
    Name,
    #[display("the schema of this engine, `{}`", env!("CARGO_PKG_VERSION"))]
    Schema,
    #[display("an identity written `{_0}:` and a name{}", reserved(*_0).into_iter().format_with("", |word, write| write(&format_args!(" other than `{word}`"))))]
    Identity(Kind),
    #[display("a unit of stored state: `account`, `machine/<machine>`, `environment/<name>`, or `app/<app>`")]
    Unit,
    #[display("where an HTTP probe asks: a path from `/`, with an optional `:<port>` before it")]
    Http,
    #[display("a path: `/`, then no whitespace and no control character")]
    Path,
    #[display("a size above zero: a count of bytes, or a number and an SI or IEC unit")]
    Size,
    #[display("a span of time above zero in whole microseconds, with no month or year")]
    Duration,
    #[display("a span of whole days above zero, with no month or year")]
    Days,
    #[display("an origin: `*`, or a scheme, `://`, and a host, with an optional `:<port>` after it")]
    Origin,
    #[display(
        "a key: an ASCII letter, then ASCII letters and digits, and no name an app file of any language reserves: `toJSON`, a keyword of Python or \
         Rust, `str`, `field`, or a member or record of C#'s `Resources`"
    )]
    Key,
    #[display("an image by digest: a name, then `@sha256:` and 64 lowercase hexadecimal digits")]
    Reference,
    #[display(
        "an image reference: an optional registry host, then a repository of lowercase components joined by `/`, then an optional `:<tag>` and an \
         optional `@<algorithm>:<digest>`"
    )]
    Image,
    #[display("a registry host: a domain, `localhost`, or an address, with an optional `:<port>`, keyed `https://index.docker.io/v1/` for Docker Hub")]
    Registry,
    #[display("a zone: `zone:` and labels joined by `.`, each a lowercase letter or digit, then lowercase letters, digits, and inner hyphens, 63 characters at most, 253 in all")]
    Zone,
    #[display("a domain: labels joined by `.`, each a lowercase letter or digit, then lowercase letters, digits, and inner hyphens, 63 characters at most, 253 in all")]
    Domain,
    #[display("a host: an IP address, or labels as a domain holds them")]
    Host,
    #[display(
        "a program: a name with no `/` that starts with none of `-`, `@`, `:`, `|`, `+`, and `!` and is none of `.`, `..`, and `;`, or a path from \
         `/` that ends in none of `/`, `/.`, and `/..`, holding no control character, quote, `\\`, `*`, `?`, or `[`, no name past 255 bytes, and \
         1023 bytes at most"
    )]
    Program,
    #[display(
        "a folder to run in: a path from `/` with no `..` name and no NUL character, ending in no whitespace, no name past 255 bytes, and 1023 bytes \
         at most"
    )]
    WorkingDirectory,
    #[display("a variable name: an ASCII letter or `_`, then ASCII letters, digits, and `_`")]
    VariableName,
    #[display(
        "a user name: not empty, with no control character, `:`, or `/`, no space at either end, neither `.` nor `..`, and neither digits alone nor \
         `-` and digits"
    )]
    UserName,
    #[display("text with no NUL character")]
    Text,
    #[display("a container's variable name: not empty, with no `=` and no NUL character")]
    ContainerVariable,
    #[display("a folder inside its app's folder: a relative path with no `..` component")]
    Folder,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Secret {
    #[display("secret `{_0}`")]
    Named(String),
    #[display("credential {}", _0.iter().format_with(", or ", |set, write_set| write_set(&set.iter().format_with(" with ", |name, write_name| write_name(&format_args!("`{name}`"))))))]
    Credential(&'static [&'static [&'static str]]),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Row {
    #[display(
        "the route to `{}{}{}`",
        subdomain.iter().format_with("", |subdomain, write| write(&format_args!("{subdomain}."))),
        zone.domain,
        path.iter().format_with("", |path, write| write(&format_args!("{}", path.as_ref())))
    )]
    Route { zone: ZoneId, subdomain: Option<Domain>, path: Option<HttpPath> },
    #[display("the place row of {thing}")]
    Place { thing: Thing },
    #[display("the set row of `{app}`")]
    Set { app: Id<{ Kind::App }> },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Subject {
    #[display("the backend")]
    Backend,
    #[display("`local`")]
    Local,
    #[display("`{kind}:{name}`")]
    Thing { kind: Kind, name: Name },
    #[display("`{_0}`")]
    Zone(ZoneId),
    #[display("`{_0}`")]
    Owner(Owner),
    #[display("`{name}` of `{app}`")]
    Variable { app: Id<{ Kind::App }>, name: String },
    #[display("{_0}")]
    Process(ProcessReference),
    #[display("port `{_0}`")]
    Port(NonZero<u16>),
    #[display("folder `{}`", _0.display())]
    Folder(PathBuf),
    #[display("program `{_0}`")]
    Program(String),
    #[display("image `{_0}`")]
    Image(String),
    #[display("registry `{_0}`")]
    Registry(Registry),
    #[display("{_0}")]
    Row(Box<Row>),
    #[display("{_0}")]
    Secret(Secret),
    #[display("the config `{config}` of Doppler's project `{project}`")]
    Config { project: String, config: Name },
}

impl From<Row> for Subject {
    fn from(value: Row) -> Self { Self::Row(Box::new(value)) }
}

impl<const KIND: Kind> From<&Id<KIND>> for Subject {
    fn from(value: &Id<KIND>) -> Self { Self::Thing { kind: KIND, name: value.name.clone() } }
}

impl From<&ZoneId> for Subject {
    fn from(value: &ZoneId) -> Self { Self::Zone(value.clone()) }
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Field {
    #[display("a `keep.start`")]
    Start,
    #[display("a `keep.restart`")]
    Restart,
    #[display("a `keep.attempts`")]
    Attempts,
    #[display("a `keep.ready`")]
    Ready,
    #[display("a `keep.ready.within`")]
    Within,
    #[display("a `keep.stop.signal`")]
    Signal,
    #[display("a `limits.memory`")]
    Memory,
    #[display("a `limits.cpus`")]
    Cpus,
    #[display("a `limits.files`")]
    Files,
    #[display("an `after`")]
    After,
    #[display("a `user`")]
    User,
    #[display("`{_0}` in `env`")]
    Env(Key),
    #[display("`{_0}` in `command`")]
    Program(String),
    #[display("a name")]
    Name,
    #[display("`forms`")]
    Forms,
    #[display("`machines`")]
    Machines,
    #[display("`routes`")]
    Routes,
    #[display("a `target`")]
    Target,
    #[display("`{_0}` in `values`")]
    Value(Key),
    #[display("an `on`")]
    On,
    #[display("`members`")]
    Members,
    #[display("a `scheduling`")]
    Scheduling,
    #[display("a `major`")]
    Major,
    #[display("`place` rows")]
    Place,
    #[display("a `serves`")]
    Serves,
    #[display("a `replicas`")]
    Replicas,
    #[display("a `database`")]
    Database,
    #[display("`{_0}`")]
    Option(&'static str),
    #[display("`{}` in `{}`", _0.1, _0.0)]
    Entry(Box<(&'static str, String)>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum By {
    #[display("which {_0} cannot honor")]
    Supervisor(Supervisor),
    #[display("which `{_0}` does not hold")]
    Member(&'static str),
    #[display("which its member refuses as a spelling")]
    Spelling,
    #[display("past {_0} characters, the limit of its member")]
    Limit(usize),
    #[display("where an ephemeral container restarts `never`")]
    Ephemeral,
    #[display("which `settings` holds as a secret, never written in code nor baked into a build")]
    Secret,
    #[display("with no object storage form in the backend's `forms` to hold its state")]
    NoStore,
    #[display("whose process or container states no `port`")]
    Port,
    #[display("other than `machine`, the one value this release runs")]
    Cluster,
    #[display("left out, where `machines` holds more than one")]
    Several,
    #[display("where its environment holds no machine")]
    NoMachine,
    #[display("with no `network` of the backend to join them")]
    NoNetwork,
    #[display("with no `zone` to answer under")]
    NoZone,
    #[display("two of which serve one category")]
    Twice,
    #[display("which `{_0}` does not hold")]
    Form(Vendor),
    #[display("which the catalog does not name")]
    Catalog,
    #[display("left out, where it is a second instance of its member")]
    Second,
    #[display("where `binary` uploads a file of another name")]
    Upload,
    #[display("past one copy, which this release runs of an app process alone")]
    Copies,
    #[display("over more than one machine, where this release chooses none by capacity")]
    Choice,
    #[display("which differs from the folder its database took, a change no command of this release makes")]
    Changed,
    #[display("inside a subfolder, which a folder's transaction never runs")]
    Nested,
    #[display("whose `.sql` is written in another case, which a folder's transaction never runs")]
    Cased,
    #[display("which no app receives")]
    Unreceived,
    #[display("left out, where its app holds more than one PostgreSQL request")]
    Databases,
    #[display("naming a queue, whose home is its receiving app's database")]
    Homed,
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("`{found}` is not {rule}")]
    Value { rule: Rule, found: String },
    #[error("{subject} is stated more than once, by {}", by.iter().format(", "))]
    Duplicate { subject: Subject, by: NEBTreeSet<Subject> },
    #[error("{subject} names {names}, which {within} does not hold")]
    Unresolved { subject: Subject, names: Subject, within: Box<Subject> },
    #[error("{subject} holds {field}, {by}")]
    Unhonored { subject: Subject, field: Field, by: By },
    #[error("`{daemon}` starts after itself, through `after`")]
    Cycle { daemon: Id<{ Kind::Daemon }> },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn grouped<K, V, C>(pairs: impl IntoIterator<Item = (K, V)>) -> BTreeMap<K, C>
where
    K: Ord,
    V: IntoIterator,
    C: Default + Extend<V::Item>,
{
    pairs.into_iter().fold(BTreeMap::new(), |mut groups, (key, values)| {
        groups.entry(key).or_default().extend(values);
        groups
    })
}

#[must_use]
pub fn repeated<K>(pairs: impl IntoIterator<Item = (K, Subject)>) -> BTreeMap<K, NEBTreeSet<Subject>>
where K: Ord {
    grouped::<_, _, BTreeSet<_>>(pairs.into_iter().map(|(key, by)| (key, [by])))
        .into_iter()
        .filter_map(|(key, by)| NEBTreeSet::try_from_set(by).filter(|by| by.len().get() > 1).map(|by| (key, by)))
        .collect()
}
