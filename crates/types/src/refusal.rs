use core::fmt;
use core::num::NonZero;

use nonempty_collections::NEBTreeSet;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::identity::reserved;
use crate::{Domain, HttpPath, Id, Key, Kind, Name, Owner, ProcessReference, Restart, Thing, ZoneId};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("`{found}` is not {rule}")]
    Value { rule: Rule, found: String },
    #[error("{subject} is stated more than once, by {}", fmt::from_fn(|formatter| {
        by.iter().enumerate().try_for_each(|(index, one)| write!(formatter, "{}{one}", if index == 0 { "" } else { ", " }))
    }))]
    Duplicate { subject: Subject, by: NEBTreeSet<Subject> },
    #[error("{subject} names {names}, which {within} does not hold")]
    Unresolved { subject: Subject, names: Subject, within: Box<Subject> },
    #[error("{subject} holds {field}, {by}")]
    Unhonored { subject: Subject, field: Field, by: By },
    #[error("`{daemon}` starts after itself, through `after`")]
    Cycle { daemon: Id<{ Kind::Daemon }> },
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
    #[display("program `{_0}`")]
    Program(String),
    #[display("{_0}")]
    Row(Box<Row>),
    #[display("{_0}")]
    Secret(Secret),
    #[display("the config `{config}` of Doppler's project `{project}`")]
    Config { project: String, config: Name },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Secret {
    #[display("secret `{_0}`")]
    Named(String),
    #[display("credential {}", fmt::from_fn(|formatter| {
        _0.iter().enumerate().try_for_each(|(rank, set)| {
            formatter.write_str(if rank == 0 { "" } else { ", or " })?;
            set.iter().enumerate().try_for_each(|(place, name)| write!(formatter, "{}`{name}`", if place == 0 { "" } else { " with " }))
        })
    }))]
    Credential(&'static [&'static [&'static str]]),
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Row {
    #[display("the route to `{}`", fmt::from_fn(|formatter| {
        subdomain.iter().try_for_each(|subdomain| write!(formatter, "{subdomain}."))?;
        write!(formatter, "{}", zone.domain)?;
        path.iter().try_for_each(|path| write!(formatter, "{}", path.as_ref()))
    }))]
    Route { zone: ZoneId, subdomain: Option<Domain>, path: Option<HttpPath> },
    #[display("the place row of {thing}")]
    Place { thing: Thing },
    #[display("the set row of `{app}`")]
    Set { app: Id<{ Kind::App }> },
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
    #[display("`{_0}` in `keep.restart`")]
    Restart(Restart),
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
    #[display("an `after`")]
    After,
    #[display("a `user`")]
    User,
    #[display("`{_0}` in `env`")]
    Env(Key),
    #[display("`{_0}` in `extensions`")]
    Extension(String),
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
    #[display("a `keep`")]
    Keep,
    #[display("a `major`")]
    Major,
    #[display("`place` rows")]
    Place,
    #[display("a `serves`")]
    Serves,
    #[display("a `replicas`")]
    Replicas,
    #[display("a `structure`")]
    Structure,
    #[display("a `database`")]
    Database,
    #[display("`{_0}` in `structure`")]
    Sql(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum By {
    #[display("which {_0} cannot honor")]
    Supervisor(Supervisor),
    #[display("which the member's image does not hold")]
    Postgres,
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
    #[display("which no release before the cluster step runs")]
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
    Form(Form),
    #[display("which the catalog does not name")]
    Catalog,
    #[display("left out, where it is a second instance of its member")]
    Second,
    #[display("where `binary` uploads a file of another name")]
    Upload,
    #[display("past one copy, which this release runs of an app process alone")]
    Copies,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Rule {
    #[display("a name: a lowercase letter, then lowercase letters, digits, and inner hyphens, never two in a row, 63 characters at most")]
    Name,
    #[display("the schema of this engine, `{}`", env!("CARGO_PKG_VERSION"))]
    Schema,
    #[display("an identity written `{_0}:` and a name{}", fmt::from_fn(|formatter| reserved(*_0).map_or(Ok(()), |word| write!(formatter, " other than `{word}`"))))]
    Identity(Kind),
    #[display("where an HTTP probe asks: a path from `/`, with an optional `:<port>` before it")]
    Http,
    #[display("a path: `/`, then no whitespace and no control character")]
    Path,
    #[display("a size above zero: a count of bytes, or a number and an SI or IEC unit")]
    Size,
    #[display("a span of time above zero, with no month or year")]
    Duration,
    #[display("a span of whole days above zero, with no month or year")]
    Days,
    #[display("an origin: `*`, or a scheme, `://`, and a host, with an optional `:<port>` after it")]
    Origin,
    #[display("a key: a letter, then letters and digits, that every language's file of an app spells: no `toJSON`, no keyword of Python or Rust, and no member of C#'s `Resources`")]
    Key,
    #[display("an image by digest: a name, then `@sha256:` and 64 lowercase hexadecimal digits")]
    Reference,
    #[display("a zone: `zone:` and labels joined by `.`, each a lowercase letter or digit, then lowercase letters, digits, and inner hyphens, 63 characters at most, 253 in all")]
    Zone,
    #[display("a domain: labels joined by `.`, each a lowercase letter or digit, then lowercase letters, digits, and inner hyphens, 63 characters at most, 253 in all")]
    Domain,
    #[display("a host: an IP address, or labels as a domain holds them")]
    Host,
    #[display("a program: a name with no `/`, or a path from `/`")]
    Program,
    #[display("a folder inside its app's folder: a relative path with no `..` component")]
    Folder,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema, derive_more::Display)]
#[schemars(description = "A vendor's form a category or a slot of the backend takes, its tag alone, since the engine names each bucket and the \
    Doppler project of a form\nafter the backend.")]
pub enum Form {
    #[schemars(description = "Backblaze B2, for object storage.")]
    #[serde(rename = "backblaze.b2")]
    #[display("backblaze.b2")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "b2", "module": "zirbana/backblaze", "positional": [] } }))]
    Backblaze,
    #[schemars(description = "Cloudflare R2, for object storage.")]
    #[serde(rename = "cloudflare.r2")]
    #[display("cloudflare.r2")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "r2", "module": "zirbana/cloudflare", "positional": [] } }))]
    Cloudflare,
    #[schemars(description = "A Doppler project named for the backend, for the secret store, whose config each environment's name names (decisions \
        191 and 622).")]
    #[serde(rename = "doppler.project")]
    #[display("doppler.project")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "project", "module": "zirbana/doppler", "positional": [] } }))]
    Doppler,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Supervisor {
    Docker,
    #[display("launchd")]
    Launchd,
    #[display("systemd")]
    Systemd,
}

#[derive(Debug, Clone, Copy)]
pub enum Os {
    Macos,
    Linux,
}
