//! What a document breaks: one variant per relation, each naming its subjects as typed data.

use core::fmt;
use core::num::NonZero;

use nonempty_collections::NEBTreeSet;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::identity::reserved;
use crate::{Domain, HttpPath, Id, Key, Kind, Name, Owner, ProcessReference, Restart, Thing, ZoneId};

/// A relation a document breaks, with the subjects it names.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// Text that does not follow its rule, as written, at the path decode names.
    #[error("`{found}` is not {rule}")]
    Value { rule: Rule, found: String },
    /// One identity or derived name stated more than once, `by` its scope or by each subject that yields it.
    #[error("{subject} is stated more than once, by {}", fmt::from_fn(|formatter| {
        by.iter().enumerate().try_for_each(|(index, one)| write!(formatter, "{}{one}", if index == 0 { "" } else { ", " }))
    }))]
    Duplicate { subject: Subject, by: NEBTreeSet<Subject> },
    /// A subject that names another its scope does not hold, the scope boxed so that no variant outgrows the error a decode returns.
    #[error("{subject} names {names}, which {within} does not hold")]
    Unresolved { subject: Subject, names: Subject, within: Box<Subject> },
    /// A field, as stated or by default, that a supervisor, PostgreSQL, a member's limit, or another statement refuses.
    #[error("{subject} holds {field}, {by}")]
    Unhonored { subject: Subject, field: Field, by: By },
    /// A daemon that starts after itself through `after`, an order no supervisor can keep.
    #[error("`{daemon}` starts after itself, through `after`")]
    Cycle { daemon: Id<{ Kind::Daemon }> },
}

/// What a refusal names.
///
/// It names the backend, `local`, a thing a document declares, a zone, an app's key or the backend's queue, a variable an app
/// derives, a process of an app, a host port, a daemon's program, a row, a value of the secret store, or the config of Doppler that holds it.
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
    /// An unqualified program of a daemon's `command`, which its host finds along its supervisor's `PATH` (decisions 232 and 419).
    #[display("program `{_0}`")]
    Program(String),
    /// A row, boxed so that no variant outgrows the error a decode returns.
    #[display("{_0}")]
    Row(Box<Row>),
    #[display("{_0}")]
    Secret(Secret),
    /// The config of a Doppler project that the secret store of a named environment is, named for that environment (gap 04.2 04 of
    /// `research/phase-07-plan.md`).
    #[display("the config `{config}` of Doppler's project `{project}`")]
    Config { project: String, config: Name },
}

/// A value of the backend's secret store: one by its name, or a vendor's credential, which any one complete set of the variables its provider
/// reads serves (decision 192).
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

/// A row of an environment, which holds no identity, by the fields that make it (decision 146).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Row {
    /// A route, by the address it answers.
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

/// A field a refusal names by its path in the document, holding its value where the sentence names one.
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
    /// A file of a `structure` folder, by its path inside the folder.
    #[display("`{_0}` in `structure`")]
    Sql(String),
}

/// What refuses a field: the supervisor that keeps it, PostgreSQL, a member's limit, a vendor's form, or another statement of the document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum By {
    #[display("which {_0} cannot honor")]
    Supervisor(Supervisor),
    /// An extension outside the PostgreSQL member's image, which PGDG may build for its major all the same (decision 448).
    #[display("which the member's image does not hold")]
    Postgres,
    /// A spelling one member of its category refuses inside it, a bucket ending `-s3alias` (decisions 274 and 447).
    #[display("which its member refuses as a spelling")]
    Spelling,
    #[display("past {_0} characters, the limit of its member")]
    Limit(usize),
    #[display("where an ephemeral container restarts `never`")]
    Ephemeral,
    #[display("which `settings` holds as a secret, never written in code nor baked into a build")]
    Secret,
    /// A backend whose `forms` names no object storage form, which holds stored state and each first backup target (decision 620).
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
    /// A backend with machines whose `network` is left out, which every machine joins (decision 621).
    #[display("with no `network` of the backend to join them")]
    NoNetwork,
    /// Routes of an environment, stated or derived, where neither it nor a route names a zone to answer under (decision 627).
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
    /// A place row whose `on` or `replicas` makes more than one copy of a thing other than an app process, which this release runs on one machine.
    #[display("past one copy, which this release runs of an app process alone")]
    Copies,
    /// A folder over a database made from another, or holding what no folder made, which only a diff tool changes (decisions 337 and 462).
    #[display("which differs from the folder its database took, a change no command of this release makes")]
    Changed,
    #[display("inside a subfolder, which a folder's transaction never runs")]
    Nested,
    #[display("whose `.sql` is written in another case, which a folder's transaction never runs")]
    Cased,
    /// A named queue no app holds as `receive`, whose work then has no home (decision 559).
    #[display("which no app receives")]
    Unreceived,
    /// A queue an app receives among several PostgreSQL requests of its own, none of which `database` names as its home.
    #[display("left out, where its app holds more than one PostgreSQL request")]
    Databases,
    /// A `serves` naming a queue, whose home is the database of the app that receives it, never an instance's to choose (decisions 153 and 559).
    #[display("naming a queue, whose home is its receiving app's database")]
    Homed,
}

/// What a value written as text must be, in the words its refusal prints.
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

/// A vendor's form a category or a slot of the backend takes, its tag alone, since the engine names each bucket and the Doppler project of a form
/// after the backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema, derive_more::Display)]
pub enum Form {
    /// Backblaze B2, for object storage.
    #[serde(rename = "backblaze.b2")]
    #[display("backblaze.b2")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "b2", "module": "zirbana/backblaze", "positional": [] } }))]
    Backblaze,
    /// Cloudflare R2, for object storage.
    #[serde(rename = "cloudflare.r2")]
    #[display("cloudflare.r2")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "r2", "module": "zirbana/cloudflare", "positional": [] } }))]
    Cloudflare,
    /// A Doppler project named for the backend, for the secret store, whose config each environment's name names (decisions 191 and 622).
    #[serde(rename = "doppler.project")]
    #[display("doppler.project")]
    #[schemars(extend("x-zirbana" = { "builder": { "name": "project", "module": "zirbana/doppler", "positional": [] } }))]
    Doppler,
}

/// What keeps a container or a daemon running: Docker's daemon, or the supervisor of its host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum Supervisor {
    Docker,
    #[display("launchd")]
    Launchd,
    #[display("systemd")]
    Systemd,
}

/// Operating system of this computer, which decides the supervisor of its daemons.
#[derive(Debug, Clone, Copy)]
pub enum Os {
    Macos,
    Linux,
}
